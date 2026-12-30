//! The sign-in a store goes on with by itself. As ashell/sibootx/apple/storelogin.py.
//!
//! A developer-portal token works only with the anisette identity it was
//! issued to, so an app that takes the token over has to be able to show that
//! identity too. The one siboot X signs in with isn't always one it can show:
//!
//! * made on this iPhone (Settings › Anisette server), it works in no other
//!   app;
//! * made with a server, SideStore 0.7.0 shows it as another one: it sends
//!   the 16 bytes of the identifier as hexadecimal digits (SideSign's
//!   RemoteAnisetteDataProvider) where siboot X, Madeira and every client
//!   before it send them in base64, and the server reads both as base64;
//! * it may come from a server that isn't on SideStore's list, or have been
//!   made for another Mac than the one SideStore says it is.
//!
//! Where the sign-in in use doesn't fit (`fits`), the store gets one of its
//! own: the same Apple ID, signed in once more through a server of
//! SideStore's list, with an identity made as that app shows it. It's kept
//! beside the other, so the password and the code are asked for once, and
//! renewed without them.

use plist::{Dictionary, Value};

use super::anisette::{self, Anisette, Claim, ClientInfo};
use super::gsa::{self, Account, GrandSlam, LoginError};
use crate::{logf, state};

/// Which app shows the identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    SideStore,
    Madeira,
}

/// The files the two keep theirs in (accounts.rs keeps them with their Apple
/// ID).
pub const FILES: [&str; 2] = ["store-sign-in-sidestore.plist", "store-sign-in-madeira.plist"];
/// SideStore's list, for when it doesn't answer: its macOS-library servers,
/// the ones Apple takes a sign-in from.
const SERVERS: [&str; 5] = ["https://new.ani.sidestore.io", "https://mac-ani.jkcoxson.com", "https://ani.sidestore.io",
                            "https://ani.sidestore.app", "https://ani.sidestore.zip"];
/// How many of them are asked before the rest of the list.
const FIRST: usize = 2;
/// A store can't renew its token: one with less left than this is renewed
/// before it's handed over.
#[cfg_attr(test, allow(dead_code))]
const LEFT_MS: u64 = 24 * 60 * 60 * 1000;

impl Kind {
    fn file(self) -> std::path::PathBuf {
        state::path(FILES[self as usize])
    }

    /// SideStore's: the identifier in hexadecimal digits.
    fn hex(self) -> bool {
        self == Kind::SideStore
    }

    /// A new identity for the app, with `server`; None when the server
    /// doesn't name a Mac.
    pub fn identity(self, server: &str, advertised: &ClientInfo) -> Option<Anisette> {
        anisette::mac_version(&advertised.client_info)?;
        Some(Anisette::for_store(server, Claim::CurrentMac.info(advertised), self.hex(), None))
    }
}

/// The macOS-library servers on SideStore's own list, the only ones it asks,
/// those that answer best first.
pub async fn servers() -> Vec<String> {
    in_order(gsa::live_servers(&[2]).await)
}

fn in_order(mut live: Vec<String>) -> Vec<String> {
    if live.is_empty() {
        live = SERVERS.iter().map(|s| s.to_string()).collect();
    }
    live.sort_by_key(|s| SERVERS[..FIRST].iter().position(|f| f == s).unwrap_or(FIRST));
    live
}

/// Whether the app can go on with siboot X's own sign-in: asked of its
/// server, as the app would ask it.
pub async fn fits(gs: &GrandSlam, kind: Kind) -> bool {
    let (server, client) = {
        let a = gs.anisette.lock().await;
        (a.server().to_string(), a.info.client_info.clone())
    };
    if server == anisette::ON_DEVICE {
        return false;
    }
    if kind == Kind::Madeira {
        return server.starts_with("https://");
    }
    if client != anisette::CURRENT_MAC_CLIENT_INFO || !servers().await.contains(&server) {
        return false;
    }
    match shows_the_same(gs).await {
        Ok(same) => same,
        Err(e) => {
            logf!("store sign-in: SideStore can't show this identity ({e})");
            false
        }
    }
}

/// Whether `gs`'s identity is the same Mac to Apple when SideStore shows it.
async fn shows_the_same(gs: &GrandSlam) -> Result<bool, String> {
    let ours = gs.headers().await?.machine_id;
    let (server, info, identity) = {
        let a = gs.anisette.lock().await;
        (a.server().to_string(), a.info.clone(), a.identity())
    };
    let mut shown = Anisette::for_store(&server, info, true, identity);
    Ok(!ours.is_empty() && ours == shown.headers(&gs.http, gs, None).await?.machine_id)
}

async fn save(kind: Kind, gs: &GrandSlam, account: &Account) {
    let (server, identity, serial) = {
        let a = gs.anisette.lock().await;
        (a.server().to_string(), a.identity(), a.made_with().unwrap_or(anisette::SERIAL).to_string())
    };
    let Some((identifier, adi_pb)) = identity else { return };
    let mut d = account.fields();
    for (key, value) in [("server", Value::String(server)), ("serial", Value::String(serial)), ("client_info", Value::String(gs.info.client_info.clone())),
                         ("user_agent", Value::String(gs.info.user_agent.clone())),
                         ("identifier", Value::Data(identifier.to_vec())), ("adi_pb", Value::Data(adi_pb))] {
        d.insert(key.into(), value);
    }
    if let Err(e) = state::write_private(&kind.file(), &crate::pairing::record::plist_xml(&d)) {
        logf!("store sign-in: it couldn't be kept: {e}");
    }
}

#[cfg_attr(test, allow(dead_code))]
pub fn forget(kind: Kind) {
    let _ = std::fs::remove_file(kind.file());
}

/// The one kept for `email`: the identity, its server and its account.
fn kept(kind: Kind, email: &str) -> Option<(Anisette, Account)> {
    let d = plist::from_file::<_, Dictionary>(kind.file()).ok()?;
    let text = |k: &str| d.get(k).and_then(Value::as_string).filter(|t| !t.is_empty()).map(str::to_string);
    let account = Account::of(&d).filter(|a| a.email.eq_ignore_ascii_case(email) && !a.idms_token.is_empty())?;
    let identifier: [u8; 16] = d.get("identifier")?.as_data()?.try_into().ok()?;
    let adi_pb = d.get("adi_pb")?.as_data().filter(|b| !b.is_empty())?.to_vec();
    let info = ClientInfo { client_info: text("client_info")?, user_agent: text("user_agent")?, ..Default::default() };
    // The first ones didn't say: all had this one.
    let serial = d.get("serial").and_then(Value::as_string).unwrap_or(anisette::SERIAL);
    Some((Anisette::for_store(&text("server")?, info, kind.hex(), Some((identifier, adi_pb))).made_with_serial(serial), account))
}

/// The sign-in kept for `email`, its token renewed when it's about to end;
/// None when there's none, or Apple ended it.
#[cfg_attr(test, allow(dead_code))]
pub async fn resume(email: &str, kind: Kind) -> Option<(GrandSlam, Account)> {
    let (identity, mut account) = kept(kind, email)?;
    let result = async {
        let gs = GrandSlam::connect_as(identity).await.map_err(LoginError::Other)?;
        let now = crate::install::now() * 1000;
        if account.xcode_token.is_empty() || account.xcode_expiry_ms < now + LEFT_MS {
            gsa::app_token(&gs, &mut account).await?;
            save(kind, &gs, &account).await;
        }
        Ok(gs)
    }.await;
    match result {
        Ok(gs) => Some((gs, account)),
        Err(LoginError::WrongPassword(why) | LoginError::IdentityRefused(why) | LoginError::TokenRefused(why)) => {
            logf!("store sign-in: Apple ended the one kept ({why})");
            forget(kind);
            None
        }
        Err(e) => {
            logf!("store sign-in: the one kept can't be used now ({e})");
            None
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
pub async fn login(email: &str, password: &str, ask: &gsa::CodeAsker, status: &dyn Fn(String), kind: Kind)
    -> Result<(GrandSlam, Account), LoginError>
{
    let (gs, account) = gsa::login_for(email, password, ask, status, Some(kind)).await?;
    save(kind, &gs, &account).await;
    logf!("store sign-in: made with {}, for {kind:?}", gs.anisette.lock().await.server());
    Ok((gs, account))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use std::io::{Read, Write};

    const ADV: &str = "<Mac14,2> <Mac OS X;15.1;24B83> <x>";

    fn advertised(client: &str) -> ClientInfo {
        ClientInfo { client_info: client.into(), user_agent: "akd".into(), ..Default::default() }
    }

    /// An anisette server that reads an identifier as the public ones do:
    /// base64, of which it takes the first 16 bytes. Its machine ID is them,
    /// and an adi.pb only opens with them.
    fn server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                let body = loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                        if body.len() >= length {
                            break body.to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let Ok(asked) = serde_json::from_str::<serde_json::Value>(&body) else { continue };
                let read = |k: &str| B64.decode(asked[k].as_str().unwrap()).unwrap();
                let who = read("identifier")[..16].to_vec();
                let reply = if read("adi_pb") == who {
                    serde_json::json!({"result": "Headers", "X-Apple-I-MD": "otp", "X-Apple-I-MD-M": B64.encode(&who)})
                } else {
                    serde_json::json!({"result": "GetHeadersError", "message": "ADI: -45061"})
                }.to_string();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                               reply.len());
            }
        });
        at
    }

    fn account(expires: u64) -> Account {
        Account { email: "a@b.c".into(), adsid: "adsid".into(), idms_token: "idms".into(), session_key: vec![1], c: vec![2],
                  first_name: "Ann".into(), last_name: "Bee".into(), xcode_token: "token".into(), xcode_expiry_ms: expires }
    }

    /// The identity made as SideStore shows it is one Mac to Apple; siboot
    /// X's own, shown by SideStore, is another, that its adi.pb doesn't open
    /// with.
    #[test]
    fn sidestore_can_show_the_identity_it_is_given() {
        let _home = crate::state::test_home();
        crate::rt::block_on(async {
            let at = server();
            let (id, info) = ([0xa7u8; 16], Claim::CurrentMac.info(&advertised(ADV)));
            let seen = |wire: &str| B64.decode(wire).unwrap()[..16].to_vec();
            let gs = GrandSlam::for_tests();
            let mut own = Anisette::for_store(&at, info.clone(), true, Some((id, seen(&hex::encode(id)))));
            assert_eq!(own.headers(&gs.http, &gs, None).await.unwrap().machine_id, B64.encode(seen(&hex::encode(id))));
            assert!(own.device_id().starts_with("A7A7A7A7-"), "as Swift writes it");
            // siboot X's: base64.
            let mut ours = Anisette::for_store(&at, info.clone(), false, Some((id, id.to_vec())));
            assert_eq!(ours.headers(&gs.http, &gs, None).await.unwrap().machine_id, B64.encode(id));
            *gs.anisette.lock().await = ours;
            assert!(shows_the_same(&gs).await.unwrap_err().contains("no longer knows"));
            // What it lost isn't replaced: the token wouldn't go with another.
            let mut lost = Anisette::for_store(&at, info, true, Some((id, vec![1])));
            assert!(lost.headers(&gs.http, &gs, None).await.is_err() && lost.identity() == Some((id, vec![1])));
            assert!(std::fs::read_dir(state::home()).unwrap().flatten()
                .all(|f| !f.file_name().to_string_lossy().starts_with("anisette-127")), "it has no file of its own");
        });
    }

    #[test]
    fn a_server_that_names_no_mac_makes_none() {
        assert!(Kind::SideStore.identity("https://a", &advertised("<PC> <Windows;6.2(0,0);9200> <x>")).is_none());
        let made = Kind::SideStore.identity("https://a", &advertised(ADV)).unwrap();
        assert_eq!(made.info.client_info, anisette::CURRENT_MAC_CLIENT_INFO);
        assert!(made.identity().is_none());
        let live = |l: &[&str]| in_order(l.iter().map(|s| s.to_string()).collect());
        assert_eq!(live(&["https://z", "https://mac-ani.jkcoxson.com", "https://b", "https://new.ani.sidestore.io"]),
                   ["https://new.ani.sidestore.io", "https://mac-ani.jkcoxson.com", "https://z", "https://b"]);
        assert_eq!(live(&[]), SERVERS);
    }

    #[test]
    fn kept_for_its_apple_id_alone() {
        let _home = crate::state::test_home();
        crate::rt::block_on(async {
            let gs = GrandSlam::for_tests();
            let info = Claim::CurrentMac.info(&advertised(ADV));
            *gs.anisette.lock().await = Anisette::for_store("https://new.ani.sidestore.io", info, true, Some(([3; 16], vec![4; 9])));
            save(Kind::SideStore, &gs, &account(77)).await;
            let (a, who) = kept(Kind::SideStore, "A@b.c").unwrap();
            assert_eq!((a.identity(), a.server()), (Some(([3; 16], vec![4; 9])), "https://new.ani.sidestore.io"));
            assert_eq!((who.xcode_token.as_str(), who.xcode_expiry_ms, who.c.clone()), ("token", 77, vec![2]));
            assert_eq!(a.made_with(), Some("C02000000000"));
            // With the number it was made with; one from before that was kept had the same one as all.
            for (serial, said) in [(Some(""), ""), (None, "C02000000000")] {
                let mut d: Dictionary = plist::from_file(Kind::SideStore.file()).unwrap();
                match serial {
                    Some(s) => d.insert("serial".into(), Value::String(s.into())),
                    None => d.remove("serial"),
                };
                state::write_private(&Kind::SideStore.file(), &crate::pairing::record::plist_xml(&d)).unwrap();
                assert_eq!(kept(Kind::SideStore, "a@b.c").unwrap().0.made_with(), Some(said));
            }
            assert!(kept(Kind::SideStore, "other@b.c").is_none() && kept(Kind::Madeira, "a@b.c").is_none());
            // It goes with its Apple ID's other files.
            super::super::accounts::forget_all();
            for f in super::super::accounts::SIGN_IN {
                let _ = std::fs::remove_file(state::path(f));
            }
            account(1).save().unwrap();
            super::super::accounts::change_to("other@b.c", true).unwrap();
            assert!(kept(Kind::SideStore, "a@b.c").is_none());
            super::super::accounts::change_to("a@b.c", true).unwrap();
            assert!(kept(Kind::SideStore, "a@b.c").is_some());
            super::super::accounts::forget("a@b.c").unwrap();
            assert!(kept(Kind::SideStore, "a@b.c").is_none());
            super::super::accounts::forget_all();
        });
    }
}
