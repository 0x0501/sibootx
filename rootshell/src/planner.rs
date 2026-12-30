//! Routes along streets for Tools › Location: SideInstaller's
//! (RoutePlanner.swift).
//!
//! They're planned on FOSSGIS's public Valhalla server, which routes over
//! OpenStreetMap and is free for fair use: about one request a second from
//! each user, so siboot X spaces its own, and says who it is.
//!
//! A drive takes a `route` request for the way, then a `trace_attributes`
//! request for each leg, for the speed limit of every road on it: the route
//! itself only has Valhalla's guesses of the time it takes, which in town are
//! around half the limit. Walking and cycling go at those guesses, Valhalla's
//! walking and cycling paces. (The OSRM servers over the same map give no
//! speed limits.)

use serde::Serialize;
use serde_json::{json, Value as Json};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crate::maps;
use crate::routes::{distance, pace_of, Point, Timeline, CYCLE, DRIVE, WALK};
use crate::rt;

const SERVER: &str = "https://valhalla1.openstreetmap.de/";
/// Between requests.
const SPACING: Duration = Duration::from_millis(1100);
/// When the server says it's too many.
const BUSY: Duration = Duration::from_secs(3);
/// Places in one trace_attributes request: 4,928, Milan to Rome, went through in one.
const CHUNK: usize = 4000;
/// m in one request that matches a way to the map; the server takes 200 km.
const MATCHED: f64 = 150000.0;
const ATTRIBUTES: [&str; 11] = ["edge.speed_limit", "edge.begin_shape_index", "edge.end_shape_index", "edge.road_class", "edge.use",
                                "edge.names", "edge.density", "edge.speed", "node.admin_index", "admin.country_code",
                                "matched.edge_index"];
/// km/h, advised where there's no limit.
const ADVISED: f64 = 130.0;
/// Countries whose signs are in mph.
const MILES: [&str; 26] = ["US", "PR", "GU", "VI", "AS", "MP", "GB", "IM", "JE", "GG", "LR", "BS", "BZ", "AG", "DM", "GD", "LC", "KN", "VC",
                           "KY", "TC", "VG", "AI", "MS", "FK", "SH"];

const NO_ROUTE: &str = "No route found between these stops. Move them onto roads or paths, or travel another way.";
const TOO_LONG: &str = "That route is too long for the route server. Make it shorter, or split it up.";

pub fn costing(mode: &str) -> Option<&'static str> {
    match mode { DRIVE => Some("auto"), CYCLE => Some("bicycle"), WALK => Some("pedestrian"), _ => None }
}

/// A limit: how it's known, the number on its sign, and whether that's in
/// mph.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Mapped in OpenStreetMap for the road, or for the rest of its street.
    Posted,
    /// The usual one for such a road.
    Estimated,
    /// None, as on parts of the Autobahn.
    Unlimited,
}

/// On the page a list of the three.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Limit(pub Kind, pub Option<u32>, pub bool);

/// A part of a route along one road, at one speed (m/s). `limit`: None on
/// foot, by bike, on a ferry, and where Valhalla couldn't say.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stretch {
    pub name: Option<String>,
    pub limit: Option<Limit>,
    pub speed: f64,
}

/// A request the server turned down (`status`), or what went wrong (0).
struct Refused {
    status: u16,
    why: String,
}

impl From<Refused> for String {
    fn from(r: Refused) -> String {
        r.why
    }
}

fn refused(status: u16, said: &Json) -> Refused {
    let why = match said["error_code"].as_u64() {
        Some(170 | 442) => NO_ROUTE.into(),
        Some(171) => "A stop is too far from any road or path. Move it closer and try again.".into(),
        Some(150) => "Too many stops for the route server. Take some out and try again.".into(),
        Some(154 | 155) => TOO_LONG.into(),
        _ if status == 429 => "The route server is busy. Try again in a minute.".into(),
        _ => format!("The route server couldn't plan this route ({}).", match said["error"].as_str().filter(|e| !e.is_empty()) {
            Some(e) => e.to_string(), None => format!("HTTP {status}") }),
    };
    Refused { status, why }
}

thread_local! {
    /// The earliest the next request may go out.
    static NEXT: Cell<Option<Instant>> = const { Cell::new(None) };
    #[cfg(test)]
    static FAKE: std::cell::RefCell<Option<(String, Duration)>> = const { std::cell::RefCell::new(None) };
}

fn server() -> (String, Duration, Duration) {
    #[cfg(test)]
    if let Some((url, spacing)) = FAKE.with(|f| f.borrow().clone()) {
        return (url, spacing, Duration::from_millis(50));
    }
    (SERVER.into(), SPACING, BUSY)
}

fn unreadable() -> Refused {
    Refused { status: 0, why: "The route server's answer can't be read.".into() }
}

/// The server's answer, once it's this request's turn.
async fn ask(what: &str, body: &Json) -> Result<Json, Refused> {
    let client = maps::client(Duration::from_secs(30));
    let (url, spacing, busy) = server();
    let unreachable = |e| Refused { status: 0, why: format!("siboot X couldn't reach the route server ({e}).") };
    for attempt in [1, 2] {
        let now = Instant::now();
        let turn = NEXT.with(Cell::get).map_or(now, |t| t.max(now));
        NEXT.with(|n| n.set(Some(turn + spacing)));
        rt::time::sleep_until(turn).await;
        let r = client.post(format!("{url}{what}")).json(body).send().await.map_err(unreachable)?;
        let status = r.status().as_u16();
        if status == 429 && attempt == 1 {
            NEXT.with(|n| n.set(Some(Instant::now() + busy)));
            continue;
        }
        if (200..300).contains(&status) {
            return r.json::<Json>().await.map_err(unreachable).and_then(|a| if a.is_object() { Ok(a) } else { Err(unreadable()) });
        }
        return Err(refused(status, &r.json().await.unwrap_or(Json::Null)));
    }
    Err(refused(429, &Json::Null))
}

/// The places of Valhalla's shapes: Google's encoded polylines, with six
/// decimals rather than five.
fn decode(shape: &str) -> Vec<Point> {
    let (mut places, mut at, mut value, mut shift, mut first) = (Vec::new(), (0i64, 0i64), 0i64, 0u32, None);
    for c in shape.bytes() {
        let c = i64::from(c) - 63;
        value |= (c & 0x1F) << shift.min(58);
        shift += 5;
        if c >= 0x20 {
            continue;
        }
        let v = if value & 1 != 0 { !(value >> 1) } else { value >> 1 };
        (value, shift) = (0, 0);
        match first.take() {
            None => first = Some(v),
            Some(latitude) => {
                at = (at.0 + latitude, at.1 + v);
                places.push((at.0 as f64 / 1e6, at.1 as f64 / 1e6));
            }
        }
    }
    places
}

// -------------------------------------------------------------------- limits

/// A limit as signed in `country`: Valhalla gives them all in km/h. In mph
/// it's the number on the sign, and a guess goes to the nearest 5.
fn signed(kmh: f64, country: &str, kind: Kind) -> Limit {
    if !MILES.contains(&country) {
        return Limit(kind, Some((kmh + 0.5) as u32), false);
    }
    let mph = kmh / 1.609344;
    let number = if kind == Kind::Estimated { (((mph / 5.0 + 0.5) as u32) * 5).max(5) } else { (mph + 0.5) as u32 };
    Limit(kind, Some(number), true)
}

/// A limit in m/s.
fn pace(limit: Limit) -> f64 {
    match limit {
        Limit(Kind::Unlimited, ..) | Limit(_, None, _) => ADVISED / 3.6,
        Limit(_, Some(v), true) => f64::from(v) * 0.44704,
        Limit(_, Some(v), false) => f64::from(v) / 3.6,
    }
}

/// A cautious guess at a road's limit in km/h: the lower usual ones across
/// Europe and North America, in town (a road density of 9 or more) or out of
/// it.
fn usual(edge: &Json) -> f64 {
    let of_use = match edge["use"].as_str().unwrap_or("") {
        "ramp" => Some((40, 60)),
        "turn_channel" => Some((40, 40)),
        "track" => Some((30, 30)),
        "living_street" | "footway" | "pedestrian" | "path" | "sidewalk" | "steps" | "cycleway" | "bridleway" | "pedestrian_crossing"
            | "mountain_bike" => Some((10, 10)),
        "driveway" | "alley" | "parking_aisle" | "drive_through" | "culdesac" | "service_road" | "emergency_access" | "rest_area"
            | "service_area" => Some((20, 20)),
        _ => None,
    };
    let (town, country) = of_use.unwrap_or(match edge["road_class"].as_str().unwrap_or("") {
        "motorway" => (80, 110),
        "trunk" => (50, 90),
        "primary" => (50, 80),
        "secondary" => (50, 70),
        "tertiary" => (50, 60),
        "unclassified" => (50, 50),
        "residential" => (30, 30),
        _ => (20, 20),
    });
    f64::from(if edge["density"].as_f64().unwrap_or(0.0) >= 9.0 { town } else { country })
}

/// A road along a drive: Valhalla's edge, the parts of the shape it covers,
/// and its country.
#[derive(Clone, Default)]
struct Edge {
    is: Json,
    first: usize,
    end: usize,
    country: String,
}

impl Edge {
    fn names(&self) -> BTreeSet<&str> {
        self.is["names"].as_array().into_iter().flatten().filter_map(Json::as_str).collect()
    }
}

/// The limit to drive each road at; None on a ferry. A road with none mapped
/// takes the nearest one mapped on the same street: OpenStreetMap often has
/// a street in pieces, a few of them untagged. Failing that, the usual one
/// for such a road.
fn limits(edges: &[Edge]) -> Vec<Option<Limit>> {
    let mapped: Vec<Option<Limit>> = edges.iter().map(|e| match &e.is["speed_limit"] {
        Json::String(s) if s == "unlimited" => Some(Limit(Kind::Unlimited, None, false)),
        v => v.as_f64().filter(|v| *v > 0.0).map(|v| signed(v, &e.country, Kind::Posted)),
    }).collect();
    let names: Vec<BTreeSet<&str>> = edges.iter().map(Edge::names).collect();
    let same_street = |at: usize| -> Option<Limit> {
        let look = |others: &mut dyn Iterator<Item = usize>| {
            others.take_while(|o| !names[at].is_disjoint(&names[*o])).find_map(|o| mapped[o].map(|l| (o.abs_diff(at), l)))
        };
        [look(&mut (0..at).rev()), look(&mut (at + 1..edges.len()))].into_iter().flatten().min_by_key(|f| f.0).map(|f| f.1)
    };
    edges.iter().enumerate().map(|(i, e)| mapped[i].or_else(|| {
        if matches!(e.is["use"].as_str(), Some("ferry" | "rail-ferry")) {
            return None;
        }
        same_street(i).or_else(|| Some(signed(usual(&e.is), &e.country, Kind::Estimated)))
    })).collect()
}

/// The way from point `first` to `last` in pieces of at most `places` points
/// or about `meters`, each from the point the one before ended on.
fn pieces(points: &[Point], first: usize, last: usize, places: Option<usize>, meters: Option<f64>) -> Vec<(usize, usize)> {
    let (mut out, mut start, mut far) = (Vec::new(), first, 0.0);
    for i in first + 1..=last {
        if meters.is_some() {
            far += distance(points[i - 1], points[i]);
        }
        if i == last || places.is_some_and(|p| i - start + 1 >= p) || meters.is_some_and(|m| far >= m) {
            out.push((start, i));
            (start, far) = (i, 0.0);
        }
    }
    out
}

/// Valhalla's roads along a drive, in order, with their limits. A part it
/// can't follow is left out, for the route's own times to cover.
async fn roads(points: &[Point]) -> Result<Vec<Edge>, Refused> {
    let mut edges = Vec::new();
    for (first, last) in pieces(points, 0, points.len() - 1, Some(CHUNK), None) {
        match trace(points, first, last, true).await? {
            Some(found) => edges.extend(found),
            // It couldn't follow its own route road by road, as when that starts on a private one (London's New
            // Palace Yard). Matching it to the map copes.
            None => for (a, b) in pieces(points, first, last, None, Some(MATCHED)) {
                edges.extend(trace(points, a, b, false).await?.unwrap_or_default());
            },
        }
    }
    Ok(edges)
}

/// The roads along `points[first..=last]`, or None when Valhalla can't match
/// them. `walk`: road by road, which says where each begins and ends;
/// matching says instead which road each point is on, and a part is taken to
/// be on its end point's (the same on 99.7 % of them in Milan).
async fn trace(points: &[Point], first: usize, last: usize, walk: bool) -> Result<Option<Vec<Edge>>, Refused> {
    let shape: Vec<Json> = points[first..=last].iter().map(|(a, b)| json!({"lat": a, "lon": b})).collect();
    let answer = match ask("trace_attributes", &json!({
        "shape": shape, "shape_match": if walk { "edge_walk" } else { "map_snap" }, "costing": "auto", "units": "kilometers",
        "filters": {"attributes": ATTRIBUTES, "action": "include"}})).await {
        Err(r) if r.status == 400 => return Ok(None),       // "edge_walk algorithm failed to find exact route match"
        other => other?,
    };
    let number = |v: &Json| v.as_u64().map(|n| n as usize);
    let mut spans: HashMap<usize, (usize, usize)> = HashMap::new();
    if !walk {
        let on: Vec<Option<usize>> = answer["matched_points"].as_array().into_iter().flatten().map(|p| number(&p["edge_index"])).collect();
        for part in 0..last - first {
            if let Some(at) = [part + 1, part].into_iter().find_map(|p| on.get(p).copied().flatten()) {
                spans.entry(at).or_insert((part, 0)).1 = part + 1;
            }
        }
    }
    let countries: Vec<&str> = answer["admins"].as_array().into_iter().flatten().map(|a| a["country_code"].as_str().unwrap_or("")).collect();
    Ok(Some(answer["edges"].as_array().into_iter().flatten().enumerate().map(|(i, e)| {
        let (begin, end) = if walk { (number(&e["begin_shape_index"]).unwrap_or(0), number(&e["end_shape_index"]).unwrap_or(0)) }
            else { spans.get(&i).copied().unwrap_or_default() };
        let country = number(&e["end_node"]["admin_index"]).and_then(|a| countries.get(a)).unwrap_or(&"").to_string();
        Edge { is: e.clone(), first: begin + first, end: end + first, country }
    }).collect()))
}

// -------------------------------------------------------------------- routes

/// Which stretch each part of a leg is on. The first to claim a part keeps
/// it, so limits go in before the times that fill the gaps.
struct Leg {
    stretches: Vec<Stretch>,
    on: Vec<Option<usize>>,
}

impl Leg {
    fn claim(&mut self, stretch: Stretch, first: usize, end: usize) {
        let end = end.min(self.on.len());
        let free: Vec<usize> = (first.min(end)..end).filter(|i| self.on[*i].is_none()).collect();
        if free.is_empty() {
            return;
        }
        if self.stretches.last() != Some(&stretch) {
            self.stretches.push(stretch);
        }
        for i in free {
            self.on[i] = Some(self.stretches.len() - 1);
        }
    }

    /// (stretches, each part's): a part nobody claimed is on the one before
    /// it, or after it at the start.
    fn whole(self, otherwise: Stretch) -> (Vec<Stretch>, Vec<usize>) {
        let Some(mut last) = self.on.iter().flatten().next().copied() else { return (vec![otherwise], vec![0; self.on.len()]) };
        let on = self.on.iter().map(|i| { last = i.unwrap_or(last); last }).collect();
        (self.stretches, on)
    }
}

/// A route, and how fast to go along each part of it. `start`: where the
/// iPhone was when it was planned from there; None from the first stop.
#[derive(Clone, Debug)]
pub struct Planned {
    pub mode: &'static str,
    pub stretches: Vec<Stretch>,
    pub on: Vec<usize>,
    pub start: Option<Point>,
    pub distance: f64,
    /// How much of a drive goes by a mapped limit.
    pub mapped: Option<f64>,
    pub timeline: Timeline,
}

impl Planned {
    pub fn new(mode: &'static str, points: Vec<Point>, stretches: Vec<Stretch>, on: Vec<usize>) -> Planned {
        let parts: Vec<f64> = points.windows(2).map(|w| distance(w[0], w[1])).collect();
        let sum = |which: &dyn Fn(&Limit) -> bool| parts.iter().zip(&on)
            .filter(|(_, i)| stretches[**i].limit.as_ref().is_some_and(which)).map(|(m, _)| m).sum::<f64>();
        let limited = sum(&|_| true);
        let mapped = (limited > 0.0).then(|| sum(&|l| l.0 != Kind::Estimated) / limited);
        let speeds: Vec<f64> = on.iter().map(|i| stretches[*i].speed).collect();
        Planned { mode, distance: parts.iter().sum(), mapped, timeline: Timeline::paced(points, &speeds), stretches, on, start: None }
    }

    /// The stretch the route is on.
    pub fn road(&self, elapsed: f64) -> &Stretch {
        &self.stretches[self.on[self.timeline.segment(elapsed).min(self.on.len() - 1)]]
    }
}

/// A route from the first of `stops` through the others in turn.
pub async fn plan(stops: &[Point], mode: &'static str) -> Result<Planned, String> {
    let six = |v: f64| (v * 1e6).round() / 1e6;
    let stops: Vec<Json> = stops.iter().map(|(a, b)| json!({"lat": six(*a), "lon": six(*b)})).collect();
    let answer = ask("route", &json!({"locations": stops, "costing": costing(mode), "directions_type": "maneuvers",
                                      "units": "kilometers"})).await?;
    let (mut points, mut stretches, mut on): (Vec<Point>, Vec<Stretch>, Vec<usize>) = Default::default();
    for leg in answer["trip"]["legs"].as_array().ok_or_else(unreadable)? {
        let shape = decode(leg["shape"].as_str().ok_or_else(unreadable)?);
        if shape.len() < 2 {
            continue;
        }
        let mut parts = Leg { stretches: Vec::new(), on: vec![None; shape.len() - 1] };
        if mode == DRIVE {
            let edges = roads(&shape).await?;
            for (e, limit) in edges.iter().zip(limits(&edges)) {
                let name = e.is["names"][0].as_str().map(str::to_string);
                let speed = match limit {
                    Some(l) => pace(l),
                    // A ferry, at its own speed.
                    None => match e.is["speed"].as_f64().filter(|s| *s > 0.0) { Some(s) => s / 3.6, None => continue },
                };
                parts.claim(Stretch { name, limit, speed }, e.first, e.end);
            }
        }
        // On foot and by bike, and where a drive got no limits: Valhalla's own pace for each maneuver.
        for m in leg["maneuvers"].as_array().into_iter().flatten() {
            let (Some(time), Some(length), Some(first), Some(end)) = (m["time"].as_f64(), m["length"].as_f64(),
                m["begin_shape_index"].as_u64(), m["end_shape_index"].as_u64()) else { return Err(unreadable().why) };
            if time > 0.0 && length > 0.0 {
                parts.claim(Stretch { name: m["street_names"][0].as_str().map(str::to_string), limit: None, speed: length * 1000.0 / time },
                            first as usize, end as usize);
            }
        }
        let (found, each) = parts.whole(Stretch { name: None, limit: None, speed: pace_of(mode) });
        points.extend(&shape[if points.is_empty() { 0 } else { 1 }..]);     // each leg starts where the one before ended
        on.extend(each.iter().map(|i| i + stretches.len()));
        stretches.extend(found);
    }
    if points.len() < 2 {
        return Err(NO_ROUTE.into());
    }
    Ok(Planned::new(mode, points, stretches, on))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::testweb::{Asked, Web};
    use std::sync::{Arc, Mutex};

    /// The route server is `url` from here on, on this thread.
    pub fn fake(url: &str, spacing: Duration) {
        FAKE.with(|f| *f.borrow_mut() = (!url.is_empty()).then(|| (url.into(), spacing)));
        NEXT.with(|n| n.set(None));
    }

    /// Valhalla's shape of `points`.
    pub fn encoded(points: &[Point]) -> String {
        let (mut out, mut before) = (String::new(), (0i64, 0i64));
        for p in points {
            let now = ((p.0 * 1e6).round() as i64, (p.1 * 1e6).round() as i64);
            for d in [now.0 - before.0, now.1 - before.1] {
                let mut v = if d < 0 { !(d << 1) } else { d << 1 };
                while v >= 0x20 {
                    out.push(((0x20 | (v & 0x1F)) + 63) as u8 as char);
                    v >>= 5;
                }
                out.push((v + 63) as u8 as char);
            }
            before = now;
        }
        out
    }

    fn street() -> Vec<Point> {
        (0..7).map(|i| (45.0, 9.0 + f64::from(i) / 1000.0)).collect()
    }

    #[derive(Default)]
    struct Server {
        edges: Json,
        /// What each request is refused with, by its path or its shape_match.
        refuse: Vec<(&'static str, u16, u64, &'static str)>,
        legs: Vec<Option<Vec<Point>>>,
    }

    fn valhalla() -> (Arc<Mutex<Server>>, Web) {
        let s = Arc::new(Mutex::new(Server { edges: json!([]), refuse: vec![], legs: vec![Some(street())] }));
        let its = s.clone();
        let web = Web::new(move |a: &Asked| {
            let mut s = its.lock().unwrap();
            let asked: Json = serde_json::from_slice(&a.body).unwrap();
            let key = asked["shape_match"].as_str().unwrap_or(&a.path).to_string();
            if let Some(at) = s.refuse.iter().position(|r| r.0 == key) {
                let (_, status, code, message) = s.refuse.remove(at);
                return (status, vec![], json!({"error_code": code, "error": message}).to_string().into_bytes());
            }
            let body = if a.path == "/route" {
                let legs: Vec<Json> = s.legs.iter().map(|l| l.as_ref().map_or(Json::Null, |shape| json!({
                    "shape": encoded(shape), "maneuvers": [{"time": 100, "length": 0.2, "begin_shape_index": 0,
                                                            "end_shape_index": shape.len() - 1, "street_names": ["Via Roma"]}]}))).collect();
                json!({"trip": {"legs": legs}})
            } else {
                let on = [0, 0, -1, 1, 1, 2, 2].map(|i| json!({"edge_index": if i < 0 { Json::Null } else { json!(i) }}));
                json!({"edges": s.edges, "admins": [{"country_code": "IT"}, {"country_code": "US"}],
                       "matched_points": on.to_vec()})
            };
            (200, vec![], body.to_string().into_bytes())
        });
        fake(&web.url, Duration::ZERO);
        (s, web)
    }

    fn planned(mode: &'static str) -> Result<Planned, String> {
        rt::block_on(plan(&[street()[0], street()[6]], mode))
    }

    #[test]
    fn a_drive_keeps_to_each_roads_limit() {
        let (s, web) = valhalla();
        let edge = |first: usize, admin: u32, more: Json| {
            let mut e = json!({"begin_shape_index": first, "end_shape_index": first + 1, "end_node": {"admin_index": admin},
                               "names": [format!("Via {first}")]});
            e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            e
        };
        s.lock().unwrap().edges = json!([edge(0, 0, json!({"speed_limit": 50})), edge(1, 1, json!({"speed_limit": 40})),
            edge(2, 0, json!({"speed_limit": "unlimited"})), edge(3, 0, json!({"road_class": "primary", "density": 10})),
            edge(4, 0, json!({"use": "ferry", "speed": 18}))]);
        let p = planned(DRIVE).unwrap();
        let got: Vec<_> = p.stretches.iter().map(|s| (s.name.as_deref().unwrap(), s.limit, (s.speed * 100.0).round() / 100.0)).collect();
        assert_eq!(got, [("Via 0", Some(Limit(Kind::Posted, Some(50), false)), 13.89), ("Via 1", Some(Limit(Kind::Posted, Some(25), true)), 11.18),
                         ("Via 2", Some(Limit(Kind::Unlimited, None, false)), 36.11), ("Via 3", Some(Limit(Kind::Estimated, Some(50), false)), 13.89),
                         ("Via 4", None, 5.0), ("Via Roma", None, 2.0)]);
        assert_eq!((p.on.clone(), p.timeline.points.len()), (vec![0, 1, 2, 3, 4, 5], 7));
        assert!((p.mapped.unwrap() - 0.75).abs() < 1e-3);
        assert_eq!((p.road(0.0).name.as_deref(), p.road(1e9).name.as_deref()), (Some("Via 0"), Some("Via Roma")));
        assert_eq!(json!(p.road(0.0)), json!({"name": "Via 0", "limit": ["posted", 50, false], "speed": 50.0 / 3.6}));
        // What it asked for, and as whom.
        let asked = web.asked.lock().unwrap();
        assert!(asked[0].path == "/route" && asked[0].header("user-agent").starts_with("sibootx/"));
        assert_eq!(serde_json::from_slice::<Json>(&asked[0].body).unwrap(), json!({"locations": [{"lat": 45.0, "lon": 9.0}, {"lat": 45.0, "lon": 9.006}],
            "costing": "auto", "directions_type": "maneuvers", "units": "kilometers"}));
        let trace: Json = serde_json::from_slice(&asked[1].body).unwrap();
        assert_eq!((trace["shape_match"].as_str(), trace["shape"].as_array().unwrap().len()), (Some("edge_walk"), 7));
        fake("", Duration::ZERO);
    }

    #[test]
    fn a_road_with_no_limit_takes_its_streets() {
        let edge = |country: &str, is: Json| Edge { is, country: country.into(), ..Default::default() };
        let roads = [edge("", json!({"names": ["A"], "speed_limit": 30})), edge("", json!({"names": ["A", "B"]})), edge("", json!({"names": ["B"]})),
                     edge("", json!({"names": ["B"], "speed_limit": 70})), edge("", json!({"names": ["C"], "use": "service_road"})),
                     edge("GB", json!({"road_class": "motorway"})), edge("", json!({"use": "ferry"})), edge("", json!({}))];
        let (posted, estimated) = (|v, m| Some(Limit(Kind::Posted, Some(v), m)), |v, m| Some(Limit(Kind::Estimated, Some(v), m)));
        assert_eq!(limits(&roads), [posted(30, false), posted(30, false), posted(70, false), posted(70, false), estimated(20, false),
                                    estimated(70, true), None, estimated(20, false)]);
    }

    #[test]
    fn a_route_it_cant_follow_is_matched_to_the_map() {
        let (s, _web) = valhalla();
        s.lock().unwrap().edges = json!([{"names": ["A"], "speed_limit": 30}, {"names": ["B"], "speed_limit": 50}, {"names": ["C"], "speed_limit": 70}]);
        s.lock().unwrap().refuse = vec![("edge_walk", 400, 443, "edge_walk algorithm failed")];
        let p = planned(DRIVE).unwrap();
        assert_eq!(p.on.iter().map(|i| p.stretches[*i].name.clone().unwrap()).collect::<String>(), "AABBCC");
        // Not matched either: the route's own pace.
        s.lock().unwrap().refuse = vec![("edge_walk", 400, 443, "no"), ("map_snap", 400, 444, "no")];
        let p = planned(DRIVE).unwrap();
        assert_eq!((p.stretches.iter().map(|s| s.speed).collect::<Vec<_>>(), p.mapped), (vec![2.0], None));
        fake("", Duration::ZERO);
    }

    #[test]
    fn walking_through_stops_and_turns() {
        let (s, web) = valhalla();
        s.lock().unwrap().legs = vec![Some(street()[..4].to_vec()), Some(street()[3..].to_vec())];
        let p = planned(WALK).unwrap();
        assert_eq!((p.timeline.points.clone(), web.asked.lock().unwrap().len(), p.on.len()), (street(), 1, 6));
        assert!(p.stretches.iter().all(|s| s.speed == 2.0));
        // Requests take turns.
        fake(&web.url, Duration::from_millis(200));
        planned(WALK).unwrap();
        let started = Instant::now();
        planned(WALK).unwrap();
        assert!(started.elapsed() > Duration::from_millis(150));
        fake("", Duration::ZERO);
    }

    #[test]
    fn what_it_says_when_there_is_none() {
        let (s, _web) = valhalla();
        for (status, code, message, said) in [(400, 442, "No path", "No route found"), (400, 171, "x", "too far from"), (400, 150, "x", "Too many stops"),
                                              (400, 154, "x", "too long"), (500, 0, "broken", "couldn't plan this route (broken)")] {
            s.lock().unwrap().refuse = vec![("/route", status, code, message)];
            assert!(planned(WALK).unwrap_err().contains(said), "{said}");
        }
        // Too many requests: once more, then it's said.
        s.lock().unwrap().refuse = vec![("/route", 429, 0, "")];
        planned(WALK).unwrap();
        s.lock().unwrap().refuse = vec![("/route", 429, 0, ""); 2];
        assert!(planned(WALK).unwrap_err().contains("busy"));
        s.lock().unwrap().legs = vec![];
        assert!(planned(WALK).unwrap_err().contains("No route found"));
        s.lock().unwrap().legs = vec![None];
        assert!(planned(WALK).unwrap_err().contains("can't be read"));
        fake("", Duration::ZERO);
    }
}
