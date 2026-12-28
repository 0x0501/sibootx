//! Apple's developer tools service (DTX messages over
//! `com.apple.instruments.dtservicehub`), as far as simulating a location
//! needs it: what Xcode's Simulate Location uses, and SideInstaller's
//! Location page. It's there once the developer disk image is on the iPhone
//! (jit::ensure_ddi).
//!
//! iOS keeps a simulated location for as long as the connection that set it
//! is open, and drops one that isn't sent again now and then (location.rs
//! does).
//!
//! Protocol read from jkcoxson/idevice (MIT): services/dvt.

use plist::{Dictionary, Uid, Value};
use std::time::Duration;

use super::session::Session;
use super::tcp::TcpConn;
use crate::rt::time;

const SERVICE: &[&str] = &["com.apple.instruments.dtservicehub"];
const LOCATION: &str = "com.apple.instruments.server.services.LocationSimulation";

const MAGIC: u32 = 0x1F3D5B79;
/// A message's head: the magic, the head's own length, which fragment (u16)
/// of how many (u16), the length of what follows, the conversation's number,
/// how far into it, the channel, and whether an answer is wanted.
const HEAD: usize = 32;
/// A payload's: its kind, three bytes of flags, the length of the arguments,
/// that of arguments and object, more flags.
const PAYLOAD: usize = 16;
/// Kinds: a method call, and an answer that is an NSError.
const CALL: u8 = 2;
const FAILED: u8 = 4;
/// An argument's type; each comes after a null key.
const NULL: u32 = 10;
const BYTES: u32 = 2;
const NUMBER: u32 = 3;
/// A longer message isn't one.
const MOST: usize = 32 << 20;
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Why a call failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// The connection is over.
    Closed(String),
    /// The iPhone said no, or nothing in time.
    Refused(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Fault::Closed(why) | Fault::Refused(why)) = self;
        f.write_str(why)
    }
}

fn unreadable() -> Fault {
    Fault::Refused("the developer service sent something siboot X can't read".into())
}

/// A connection to the service.
pub enum Wire {
    Tunnel(TcpConn),
    #[cfg(test)]
    Test(tests::PhoneEnd),
}

impl Wire {
    async fn write_all(&mut self, data: &[u8]) -> Result<(), Fault> {
        match self {
            Wire::Tunnel(c) => time::timeout(TIMEOUT, c.write_all(data)).await
                .map_err(|_| Fault::Closed("the device stopped taking data".into()))?.map_err(|e| Fault::Closed(e.to_string())),
            #[cfg(test)]
            Wire::Test(c) => c.write_all(data),
        }
    }

    /// What's there of it is kept when it isn't all there in time.
    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, Fault> {
        match self {
            Wire::Tunnel(c) => c.read_exact(n).await.map_err(|e| Fault::Closed(e.to_string())),
            #[cfg(test)]
            Wire::Test(c) => c.read_exact(n).await,
        }
    }
}

/// A string or a number as NSKeyedArchiver writes it.
pub fn archive(value: Value) -> Vec<u8> {
    let mut top = Dictionary::new();
    top.insert("root".into(), Value::Uid(Uid::new(1)));
    let mut whole = Dictionary::new();
    whole.insert("$version".into(), Value::Integer(100000.into()));
    whole.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
    whole.insert("$top".into(), Value::Dictionary(top));
    whole.insert("$objects".into(), Value::Array(vec![Value::String("$null".into()), value]));
    let mut out = Vec::new();
    let _ = plist::to_writer_binary(&mut out, &Value::Dictionary(whole));
    out
}

/// What an NSKeyedArchiver archive holds: an NSError is a dictionary of its
/// fields, and "$null" is None.
pub fn unarchive(data: &[u8]) -> Result<Option<Value>, Fault> {
    fn value(v: &Value, objects: &[Value], depth: u8) -> Option<Value> {
        if depth > 32 {
            return None;
        }
        let v = match v {
            Value::Uid(u) if u.get() == 0 => return None,
            Value::Uid(u) => objects.get(u.get() as usize)?,
            v => v,
        };
        let Value::Dictionary(d) = v else { return Some(v.clone()) };
        let list = |k: &str| d.get(k).and_then(Value::as_array).into_iter().flatten().map(|o| value(o, objects, depth + 1));
        if d.contains_key("NS.keys") {
            return Some(Value::Dictionary(list("NS.keys").zip(list("NS.objects")).filter_map(|(k, v)| match k {
                Some(Value::String(k)) => Some((k, v?)),
                _ => None,
            }).collect()));
        }
        if d.contains_key("NS.objects") {
            return Some(Value::Array(list("NS.objects").flatten().collect()));
        }
        if let Some(s) = d.get("NS.string") {
            return value(s, objects, depth + 1);
        }
        Some(Value::Dictionary(d.iter().filter(|(k, _)| *k != "$class").filter_map(|(k, o)| Some((k.clone(), value(o, objects, depth + 1)?))).collect()))
    }
    let whole = plist::from_bytes::<Value>(data).map_err(|e| Fault::Refused(format!("an answer siboot X can't read ({e})")))?;
    let d = whole.as_dictionary();
    let root = d.and_then(|d| d.get("$top")).and_then(Value::as_dictionary).and_then(|t| t.get("root"));
    match (d.and_then(|d| d.get("$objects")).and_then(Value::as_array), root) {
        (Some(objects), Some(root)) => Ok(value(root, objects, 0)),
        _ => Err(Fault::Refused("an answer siboot X can't read (no root)".into())),
    }
}

pub enum Argument {
    Object(Vec<u8>),
    Number(u32),
}

/// A call's arguments, with their own head: a buffer size (Xcode's 496), 0,
/// their length, 0.
fn arguments(args: &[Argument]) -> Vec<u8> {
    if args.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for a in args {
        let (kind, n, bytes) = match a { Argument::Object(b) => (BYTES, b.len() as u32, b.as_slice()), Argument::Number(n) => (NUMBER, *n, &[][..]) };
        for v in [NULL, kind, n] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(bytes);
    }
    let mut whole: Vec<u8> = [496, 0, out.len() as u32, 0].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    whole.extend(out);
    whole
}

/// An NSError's words.
fn why(answer: Option<Value>) -> String {
    match answer {
        Some(Value::Dictionary(d)) => {
            let said = d.get("NSUserInfo").and_then(Value::as_dictionary).and_then(|i| i.get("NSLocalizedDescription")).and_then(Value::as_string);
            said.map(str::to_string).unwrap_or_else(|| {
                format!("{} {}", d.get("NSDomain").and_then(Value::as_string).unwrap_or("error"),
                        d.get("NSCode").and_then(Value::as_signed_integer).unwrap_or(0))
            })
        }
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => "no reason given".into(),
    }
}

#[derive(Clone, Copy)]
struct Head {
    fragment: u16,
    count: u16,
    size: usize,
    number: u32,
    index: u32,
    wire: i32,
    wants: bool,
}

/// One connection to the service. For one call at a time.
pub struct Hub {
    conn: Wire,
    calls: u32,
    channels: u32,
    /// Of a message that isn't all here yet.
    head: Option<Head>,
    body: Vec<u8>,
}

impl Hub {
    pub fn new(conn: Wire) -> Hub {
        Hub { conn, calls: 0, channels: 0, head: None, body: Vec::new() }
    }

    async fn send(&mut self, number: u32, index: u32, channel: i32, wants: bool, kind: u8, arguments: &[u8], what: &[u8]) -> Result<(), Fault> {
        let total = arguments.len() + what.len();
        let mut out = Vec::with_capacity(HEAD + PAYLOAD + total);
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&(HEAD as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0, 1, 0]);       // the only fragment
        for v in [(PAYLOAD + total) as u32, number, index, channel as u32, u32::from(wants), u32::from(kind), arguments.len() as u32, total as u32, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(arguments);
        out.extend_from_slice(what);
        self.conn.write_all(&out).await
    }

    /// The next message whole: (its head, its kind, its object). One that
    /// doesn't arrive in time is carried on with the next time: reading it
    /// from its middle would lose every message after it.
    async fn next(&mut self) -> Result<(Head, u8, Vec<u8>), Fault> {
        loop {
            let head = match self.head {
                Some(h) => h,
                None => {
                    let b = self.conn.read_exact(HEAD).await?;
                    let n = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
                    let h = Head { fragment: n(8) as u16, count: (n(8) >> 16) as u16, size: n(12) as usize, number: n(16), index: n(20),
                                   wire: n(24) as i32, wants: n(28) != 0 };
                    if n(0) != MAGIC || n(4) as usize != HEAD || h.size > MOST {
                        return Err(unreadable());
                    }
                    *self.head.insert(h)
                }
            };
            if head.count > 1 && head.fragment == 0 {
                // The first of several is a head alone.
                self.head = None;
                self.body.clear();
                continue;
            }
            let piece = if head.size > 0 { self.conn.read_exact(head.size).await? } else { Vec::new() };
            self.head = None;
            self.body.extend_from_slice(&piece);
            if head.fragment + 1 < head.count {
                if self.body.len() > MOST {
                    return Err(unreadable());
                }
                continue;
            }
            let body = std::mem::take(&mut self.body);
            if body.len() < PAYLOAD {
                return Ok((head, 0, Vec::new()));
            }
            let n = |at: usize| u32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]]) as usize;
            let (from, to) = (PAYLOAD.saturating_add(n(4)).min(body.len()), PAYLOAD.saturating_add(n(8).max(n(4))).min(body.len()));
            return Ok((head, body[0], body[from..to].to_vec()));
        }
    }

    /// Calls a method and waits for its answer: the object in it, None when
    /// it's only acknowledged. What the iPhone asks meanwhile is
    /// acknowledged too, or it would wait for it.
    pub async fn call(&mut self, channel: i32, selector: &str, args: &[Argument], timeout: Duration) -> Result<Option<Value>, Fault> {
        self.calls += 1;
        let number = self.calls;
        let sent = async {
            self.send(number, 0, channel, true, CALL, &arguments(args), &archive(Value::String(selector.into()))).await?;
            loop {
                let (head, kind, what) = self.next().await?;
                if head.index != 0 && head.number == number {
                    let answer = if what.is_empty() { None } else { unarchive(&what)? };
                    return if kind == FAILED { Err(Fault::Refused(why(answer))) } else { Ok(answer) };
                }
                if head.wants {
                    self.send(head.number, head.index + 1, head.wire, false, 0, &[], &[]).await?;
                }
            }
        };
        time::timeout(timeout, sent).await.unwrap_or_else(|_| Err(Fault::Refused("the device did not answer in time".into())))
    }

    /// A channel to one of the services the hub has.
    pub async fn channel(&mut self, name: &str) -> Result<i32, Fault> {
        self.channels += 1;
        let code = self.channels;
        let args = [Argument::Number(code), Argument::Object(archive(Value::String(name.into())))];
        if self.call(0, "_requestChannelWithCode:identifier:", &args, TIMEOUT).await?.is_some() {
            return Err(Fault::Refused(format!("the developer service has no {}", name.rsplit('.').next().unwrap_or(name))));
        }
        Ok(code as i32)
    }
}

/// Where the iPhone is told it is.
pub struct LocationSimulation {
    hub: Hub,
    channel: i32,
}

impl LocationSimulation {
    pub async fn open(session: &Session) -> Result<LocationSimulation, String> {
        let conn = session.connect(SERVICE).await?;
        LocationSimulation::over(Wire::Tunnel(conn)).await.map_err(|e| e.to_string())
    }

    pub async fn over(wire: Wire) -> Result<LocationSimulation, Fault> {
        let mut hub = Hub::new(wire);
        let channel = hub.channel(LOCATION).await?;
        Ok(LocationSimulation { hub, channel })
    }

    pub async fn set(&mut self, latitude: f64, longitude: f64, timeout: Duration) -> Result<(), Fault> {
        let args = [latitude, longitude].map(|v| Argument::Object(archive(Value::Real(v))));
        self.hub.call(self.channel, "simulateLocationWithLatitude:longitude:", &args, timeout).await.map(|_| ())
    }

    /// The iPhone's own location again.
    pub async fn clear(&mut self, timeout: Duration) -> Result<(), Fault> {
        self.hub.call(self.channel, "stopLocationSimulation", &[], timeout).await.map(|_| ())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::rt;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Mode { Ok, Silent, Refuse, Gone }

    /// The iPhone's developer service: what it was told, and how it answers.
    pub struct Phone {
        pub mode: Mode,
        out: VecDeque<u8>,
        pub got: Vec<(i32, String, Vec<Value>)>,
        acks: Vec<(u32, u32, i32, u8)>,
        pub closed: bool,
    }

    /// The connection's end siboot X has.
    pub struct PhoneEnd(pub Arc<Mutex<Phone>>);

    impl Drop for PhoneEnd {
        fn drop(&mut self) {
            self.0.lock().unwrap().closed = true;
        }
    }

    fn text(s: &str) -> Vec<u8> {
        archive(Value::String(s.into()))
    }

    fn head(number: u32, index: u32, channel: u32, wants: u32, length: usize, fragment: u16, count: u16) -> Vec<u8> {
        let mut out: Vec<u8> = [MAGIC, 32].iter().flat_map(|v| v.to_le_bytes()).collect();
        out.extend([fragment, count].iter().flat_map(|v| v.to_le_bytes()));
        out.extend([length as u32, number, index, channel, wants].iter().flat_map(|v| v.to_le_bytes()));
        out
    }

    fn payload(kind: u8, what: &[u8], args: &[u8]) -> Vec<u8> {
        let mut out = vec![kind, 0, 0, 0];
        out.extend([args.len() as u32, (args.len() + what.len()) as u32, 0].iter().flat_map(|v| v.to_le_bytes()));
        [&out, args, what].concat()
    }

    /// A call's arguments, read by themselves: null keys, each before a
    /// number or an archived object.
    fn values(data: &[u8]) -> Vec<Value> {
        let n = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let (mut at, mut found) = (16, Vec::new());
        assert!(data.is_empty() || n(8) as usize == data.len() - 16);
        while at < data.len() {
            assert_eq!(n(at), 10);
            let (kind, v) = (n(at + 4), n(at + 8));
            at += 12;
            if kind == 3 {
                found.push(Value::Integer(v.into()));
            } else {
                assert_eq!(kind, 2);
                found.push(unarchive(&data[at..at + v as usize]).unwrap().unwrap());
                at += v as usize;
            }
        }
        found
    }

    impl Phone {
        pub fn new() -> Arc<Mutex<Phone>> {
            // What it has can come in pieces, the first a head alone.
            let said = payload(2, &text("_notifyOfPublishedCapabilities:"), &arguments(&[Argument::Object(text("none"))]));
            let mut out = VecDeque::new();
            out.extend(head(1, 0, 0, 0, said.len(), 0, 3));
            out.extend(head(1, 0, 0, 0, 20, 1, 3));
            out.extend(&said[..20]);
            out.extend(head(1, 0, 0, 0, said.len() - 20, 2, 3));
            out.extend(&said[20..]);
            Arc::new(Mutex::new(Phone { mode: Mode::Ok, out, got: vec![], acks: vec![], closed: false }))
        }

        /// Where it was told it is, None once it was given back its own.
        pub fn places(&self) -> Vec<Option<(f64, f64)>> {
            self.got.iter().filter(|g| !g.1.starts_with('_')).map(|g| g.1.starts_with("simulate").then(|| {
                (g.2[0].as_real().expect("a double"), g.2[1].as_real().expect("a double"))
            })).collect()
        }
    }

    impl PhoneEnd {
        pub fn write_all(&mut self, data: &[u8]) -> Result<(), Fault> {
            let mut p = self.0.lock().unwrap();
            if p.mode == Mode::Gone {
                return Err(Fault::Closed("the device closed the connection".into()));
            }
            let n = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            assert_eq!((n(0), n(4), n(8), n(12) as usize), (MAGIC, 32, 1 << 16, data.len() - 32));
            let (number, index, channel, wants, kind, args) = (n(16), n(20), n(24), n(28), data[32], n(36) as usize);
            assert_eq!(n(40) as usize, data.len() - 48);
            if index != 0 {
                p.acks.push((number, index, channel as i32, kind));
                return Ok(());
            }
            assert_eq!((kind, wants), (2, 1));
            let selector = unarchive(&data[48 + args..]).unwrap().unwrap().into_string().unwrap();
            p.got.push((channel as i32, selector, values(&data[48..48 + args])));
            if p.mode == Mode::Silent {
                return Ok(());
            }
            // It asks for a channel of its own meanwhile, and waits for the answer.
            let ask = payload(2, &text("_requestChannelWithCode:identifier:"),
                              &arguments(&[Argument::Number(number), Argument::Object(text("com.apple.example"))]));
            p.out.extend(head(900 + number, 0, 0, 1, ask.len(), 0, 1));
            p.out.extend(ask);
            let answer = if p.mode == Mode::Refuse { payload(4, &refusal(), &[]) } else { payload(0, &[], &[]) };
            p.out.extend(head(number, 1, channel, 0, answer.len(), 0, 1));
            p.out.extend(answer);
            Ok(())
        }

        pub async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, Fault> {
            loop {
                {
                    let mut p = self.0.lock().unwrap();
                    if p.mode == Mode::Gone {
                        return Err(Fault::Closed("the device closed the connection".into()));
                    }
                    if p.out.len() >= n {
                        return Ok(p.out.drain(..n).collect());
                    }
                }
                time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    /// An NSError as NSKeyedArchiver writes it.
    fn refusal() -> Vec<u8> {
        let uid = |n: u64| Value::Uid(Uid::new(n));
        let s = |v: &str| Value::String(v.into());
        let d = |pairs: Vec<(&str, Value)>| Value::Dictionary(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        let whole = d(vec![("$version", Value::Integer(100000.into())), ("$archiver", s("NSKeyedArchiver")), ("$top", d(vec![("root", uid(1))])),
            ("$objects", Value::Array(vec![s("$null"),
                d(vec![("$class", uid(6)), ("NSCode", Value::Integer(3.into())), ("NSDomain", uid(5)), ("NSUserInfo", uid(2))]),
                d(vec![("NS.keys", Value::Array(vec![uid(3)])), ("NS.objects", Value::Array(vec![uid(4)]))]),
                s("NSLocalizedDescription"), s("not permitted"), s("DTX"), d(vec![("$classname", s("NSError"))])]))]);
        let mut out = Vec::new();
        plist::to_writer_binary(&mut out, &whole).unwrap();
        out
    }

    const PARIS: (f64, f64) = (48.8584, 2.2945);
    const SHORT: Duration = Duration::from_millis(30);

    #[test]
    fn a_place_is_set_and_given_back() {
        rt::block_on(async {
            let phone = Phone::new();
            let mut sim = LocationSimulation::over(Wire::Test(PhoneEnd(phone.clone()))).await.unwrap();
            sim.set(PARIS.0, PARIS.1, TIMEOUT).await.unwrap();
            sim.set(-33.0, 151.0, TIMEOUT).await.unwrap();
            sim.clear(TIMEOUT).await.unwrap();
            let p = phone.lock().unwrap();
            assert_eq!(p.got[0], (0, "_requestChannelWithCode:identifier:".into(), vec![Value::Integer(1.into()), Value::String(LOCATION.into())]));
            assert_eq!(p.places(), [Some(PARIS), Some((-33.0, 151.0)), None]);
            assert!(p.got[1..].iter().all(|g| g.0 == 1));
            // What it asked in between was acknowledged, each once, in its own conversation.
            assert_eq!(p.acks, (1..5).map(|n| (900 + n, 1, 0, 0)).collect::<Vec<_>>());
        });
    }

    #[test]
    fn a_refusal_is_said() {
        rt::block_on(async {
            let phone = Phone::new();
            let mut sim = LocationSimulation::over(Wire::Test(PhoneEnd(phone.clone()))).await.unwrap();
            phone.lock().unwrap().mode = Mode::Refuse;
            assert_eq!(sim.set(1.0, 1.0, TIMEOUT).await, Err(Fault::Refused("not permitted".into())));
            phone.lock().unwrap().mode = Mode::Ok;
            sim.set(1.0, 1.0, TIMEOUT).await.unwrap();
        });
    }

    #[test]
    fn an_answer_that_comes_late_doesnt_mix_up_the_next() {
        rt::block_on(async {
            let phone = Phone::new();
            let mut sim = LocationSimulation::over(Wire::Test(PhoneEnd(phone.clone()))).await.unwrap();
            phone.lock().unwrap().mode = Mode::Silent;
            assert!(matches!(sim.set(1.0, 1.0, SHORT).await, Err(Fault::Refused(_))));
            // Its answer, but for the last bytes: the next call reads those first.
            let late = [head(sim.hub.calls, 1, 1, 0, 16, 0, 1), payload(0, &[], &[])].concat();
            phone.lock().unwrap().out.extend(&late[..40]);
            assert!(sim.set(1.0, 1.0, SHORT).await.is_err());
            {
                let mut p = phone.lock().unwrap();
                p.out.extend(&late[40..]);
                p.mode = Mode::Ok;
            }
            sim.set(2.0, 2.0, TIMEOUT).await.unwrap();
            assert_eq!(phone.lock().unwrap().places(), [Some((1.0, 1.0)), Some((1.0, 1.0)), Some((2.0, 2.0))]);
            assert!(phone.lock().unwrap().out.is_empty());
        });
    }

    #[test]
    fn what_isnt_a_message_ends_it() {
        rt::block_on(async {
            let phone = Phone::new();
            phone.lock().unwrap().out = b"HTTP/1.1 400 Bad Request\r\n\r\n    ".iter().copied().collect();
            assert!(LocationSimulation::over(Wire::Test(PhoneEnd(phone.clone()))).await.err().unwrap().to_string().contains("can't read"));
            assert!(phone.lock().unwrap().closed);
        });
    }
}
