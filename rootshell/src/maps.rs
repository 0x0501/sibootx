//! The map of Tools › Location, and finding places on it.
//!
//! The map's pictures are OpenStreetMap's (tile.openstreetmap.org, whose
//! rules are at operations.osmfoundation.org/policies/tiles). siboot X
//! fetches them for the page, since they ask an app to say who it is, which a
//! page can't, and to keep each picture for as long as they say. The page
//! asks only for what it shows.
//!
//! Places are found with Photon (photon.komoot.io), over the same map: one
//! request when the user searches, never while they type, and one for the
//! name of a stop they add.
//!
//! Both are free as long as they're used fairly.

use serde::Serialize;
use serde_json::{json, Value as Json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::app::percent_encode;
use crate::{http, logf, state};

const TILES: &str = "https://tile.openstreetmap.org/";
const PLACES: &str = "https://photon.komoot.io/";
/// The closest the pictures go.
const DEEPEST: u32 = 19;
/// s a picture is kept when the server doesn't say.
const WEEK: f64 = 7.0 * 86400.0;
/// Bytes of pictures kept at most.
const KEPT: u64 = 40 << 20;
/// Without asking again after the server couldn't be reached.
const REST: Duration = Duration::from_secs(5);

type Turn = Rc<tokio::sync::Mutex<()>>;

thread_local! {
    /// A picture that's on its way, and what its other askers wait on.
    static ASKING: RefCell<HashMap<(u32, u32, u32), Turn>> = RefCell::default();
    static CLIENT: RefCell<Option<http::Client>> = const { RefCell::new(None) };
    /// When the server last couldn't be reached.
    static UNREACHABLE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Pictures kept since the folder was last looked through.
    static WRITTEN: Cell<u32> = const { Cell::new(0) };
    /// A test's stand-in for both servers, and how much is kept there.
    #[cfg(test)]
    static FAKE: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
}

fn server(real: &str) -> String {
    #[cfg(test)]
    if let Some((url, _)) = FAKE.with(|f| f.borrow().clone()) {
        return url;
    }
    real.to_string()
}

fn most_kept() -> u64 {
    #[cfg(test)]
    if let Some((_, most)) = FAKE.with(|f| f.borrow().clone()) {
        return most;
    }
    KEPT
}

/// A client that says it's siboot X, as these servers ask of an app.
pub fn client(timeout: Duration) -> http::Client {
    http::Client::builder().user_agent(concat!("sibootx/", env!("CARGO_PKG_VERSION"), " (+https://github.com/iamgasgass/sibootX)"))
        .timeout(timeout).build()
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

// ------------------------------------------------------------------ pictures

fn folder() -> PathBuf {
    state::path("map")
}

/// (until when it's good, the server's tag for it, the picture) of one
/// that's kept.
fn read(path: &Path) -> Option<(f64, String, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    let line = data.iter().position(|b| *b == b'\n')?;
    let head: Json = serde_json::from_slice(&data[..line]).ok()?;
    let picture = data[line + 1..].to_vec();
    (!picture.is_empty()).then_some((head["until"].as_f64()?, head["tag"].as_str()?.to_string(), picture))
}

/// For how many seconds the server says a picture is good.
fn good_for(headers: &http::HeaderMap) -> f64 {
    headers.get("Cache-Control").into_iter().flat_map(|v| v.split(',')).find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        let most: f64 = value.trim().parse().ok().filter(|_| name.eq_ignore_ascii_case("max-age"))?;
        Some((most - headers.get("Age").and_then(|a| a.trim().parse::<f64>().ok()).unwrap_or(0.0)).max(3600.0))
    }).unwrap_or(WEEK)
}

fn keep(path: &Path, until: f64, tag: &str, picture: &[u8]) {
    let mut data = json!({"until": until, "tag": tag}).to_string().into_bytes();
    data.push(b'\n');
    data.extend_from_slice(picture);
    if let Err(e) = state::write_private(path, &data) {
        return logf!("map: a picture wasn't kept: {e}");
    }
    let written = WRITTEN.with(|w| w.replace(w.get() + 1));
    if written % 100 != 0 {
        return;
    }
    // Now and then: the ones not asked for the longest go first.
    let mut listed: Vec<(SystemTime, u64, PathBuf)> = std::fs::read_dir(folder()).into_iter().flatten().flatten().filter_map(|e| {
        let m = e.metadata().ok()?;
        Some((m.modified().ok()?, m.len(), e.path()))
    }).collect();
    listed.sort();
    let mut over = listed.iter().map(|l| l.1).sum::<u64>().saturating_sub(most_kept());
    for (_, size, path) in listed {
        if over == 0 {
            break;
        }
        let _ = std::fs::remove_file(path);
        over = over.saturating_sub(size);
    }
}

/// A picture of the map: (its PNG, for how many seconds it's good).
pub async fn tile(z: u32, x: u32, y: u32) -> Result<(Vec<u8>, u64), String> {
    if z > DEEPEST || x >= 1 << z || y >= 1 << z {
        return Err("there's no such picture".into());
    }
    let key = (z, x, y);
    let turn = ASKING.with(|a| a.borrow_mut().entry(key).or_default().clone());
    let answer = {
        let _mine = turn.lock().await;
        fetch(key).await
    };
    drop(turn);
    ASKING.with(|a| a.borrow_mut().retain(|_, t| Rc::strong_count(t) > 1));
    answer
}

async fn fetch((z, x, y): (u32, u32, u32)) -> Result<(Vec<u8>, u64), String> {
    let path = folder().join(format!("{z}-{x}-{y}"));
    let kept = read(&path);
    let now = now();
    if let Some((until, _, picture)) = kept.as_ref().filter(|k| now < k.0) {
        return Ok((picture.clone(), (until - now) as u64));
    }
    let old = |why: String| match &kept {
        Some((_, _, picture)) => Ok((picture.clone(), 60)),         // an old one is better than none
        None => Err(why),
    };
    if UNREACHABLE.with(Cell::get).is_some_and(|at| at.elapsed() < REST) {
        return old("the map's server couldn't be reached".into());
    }
    let client = CLIENT.with(|c| c.borrow_mut().get_or_insert_with(|| client(Duration::from_secs(20))).clone());
    let mut request = client.get(format!("{}{z}/{x}/{y}.png", server(TILES)));
    if let Some((_, tag, _)) = kept.as_ref().filter(|k| !k.1.is_empty()) {
        request = request.header("If-None-Match", tag.clone());
    }
    let answered = async {
        let r = request.send().await?;
        let (status, headers) = (r.status().as_u16(), r.headers().clone());
        Ok::<_, http::Error>((status, headers, r.bytes().await?))
    }.await;
    let (status, headers, mut body) = match answered {
        Ok(a) => a,
        Err(e) => {
            UNREACHABLE.with(|u| u.set(Some(Instant::now())));
            return old(e.to_string());
        }
    };
    if let (304, Some((_, _, picture))) = (status, &kept) {
        body = picture.clone();
    } else if !(200..300).contains(&status) || !body.starts_with(b"\x89PNG") {
        logf!("map: {z}-{x}-{y}: HTTP {status}");
        return old(format!("the map's server answered HTTP {status}"));
    }
    let good = good_for(&headers);
    let tag = headers.get("ETag").map(str::to_string).or(kept.map(|k| k.1)).unwrap_or_default();
    keep(&path, now + good, &tag, &body);
    Ok((body, good as u64))
}

// -------------------------------------------------------------------- places

/// A place on the map: what it's called, and where that is.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Place {
    pub at: [f64; 2],
    pub name: String,
    #[serde(rename = "where")]
    pub place: String,
}

async fn ask(what: &str, q: &[(&str, &str)]) -> Result<Vec<Place>, String> {
    let query: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", percent_encode(v))).collect();
    let r = client(Duration::from_secs(15)).get(format!("{}{what}?{}", server(PLACES), query.join("&"))).send().await;
    let unreachable = |e| format!("siboot X couldn't reach the search server ({e}).");
    let r = r.map_err(unreachable)?;
    match r.status().as_u16() {
        429 => return Err("The search server is busy. Try again in a minute.".into()),
        s if !(200..300).contains(&s) => return Err(format!("The search server couldn't look that up (HTTP {s}).")),
        _ => {}
    }
    let answer: Json = r.json().await.map_err(unreachable)?;
    Ok(answer["features"].as_array().into_iter().flatten().filter_map(|one| {
        let at = &one["geometry"]["coordinates"];
        let (name, place) = described(&one["properties"])?;
        Some(Place { at: [at[1].as_f64()?, at[0].as_f64()?], name, place })
    }).collect())
}

/// (name, where it is) of a place: an address is its street and number.
fn described(p: &Json) -> Option<(String, String)> {
    let word = |k: &str| match &p[k] {
        Json::String(s) if !s.is_empty() => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let street = ["street", "housenumber"].into_iter().filter_map(word).collect::<Vec<_>>().join(" ");
    let mut parts: Vec<String> = Vec::new();
    for part in [word("name"), Some(street).filter(|s| !s.is_empty()), word("city").or_else(|| word("district")).or_else(|| word("county")),
                 word("state"), word("country")].into_iter().flatten() {
        if !parts.contains(&part) {         // Berlin's city and state are both Berlin
            parts.push(part);
        }
    }
    (!parts.is_empty()).then(|| (parts[0].clone(), parts[1..].join(", ")))
}

/// Up to five places, the likeliest first.
pub async fn search(text: &str) -> Result<Vec<Place>, String> {
    let mut found: Vec<Place> = Vec::new();
    for one in ask("api/", &[("q", text), ("limit", "8"), ("lang", "en")]).await? {
        // A long street comes in pieces, each with the same words.
        if !found.iter().any(|f| f.name == one.name && f.place == one.place) {
            found.push(one);
        }
    }
    found.truncate(5);
    Ok(found)
}

/// A short name for what's there, a place or an address; "" when there's none.
pub async fn name_of(latitude: f64, longitude: f64) -> Result<String, String> {
    let (lat, lon) = (format!("{latitude:.6}"), format!("{longitude:.6}"));
    let found = ask("reverse", &[("lat", &lat), ("lon", &lon), ("limit", "1"), ("lang", "en")]).await?;
    Ok(found.into_iter().next().map(|p| p.name).unwrap_or_default())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::rt;
    use crate::testweb::{Asked, Web};
    use std::sync::{Arc, Mutex};

    /// Both servers are `url` from here on, on this thread ("" is the real ones).
    pub fn fake(url: &str, most: u64) {
        FAKE.with(|f| *f.borrow_mut() = (!url.is_empty()).then(|| (url.into(), most)));
        CLIENT.with(|c| *c.borrow_mut() = None);
        UNREACHABLE.with(|u| u.set(None));
        WRITTEN.with(|w| w.set(0));
    }

    fn png(path: &str) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\nmap", path.as_bytes()].concat()
    }

    fn servers(status: Arc<Mutex<u16>>, features: Arc<Mutex<Json>>) -> Web {
        Web::new(move |a: &Asked| {
            let status = *status.lock().unwrap();
            if a.path.ends_with(".png") {
                let headers = [("Cache-Control", "public, max-age=604800"), ("Age", "4800"), ("ETag", "\"t1\"")]
                    .map(|(k, v)| (k.to_string(), v.to_string())).to_vec();
                if status == 200 && a.header("if-none-match") == "\"t1\"" {
                    return (304, headers, Vec::new());
                }
                return (status, headers, png(&a.path));
            }
            (status, vec![], json!({"features": *features.lock().unwrap()}).to_string().into_bytes())
        })
    }

    /// The kept pictures, `seconds` later.
    fn age(seconds: f64) {
        for e in std::fs::read_dir(folder()).unwrap().flatten() {
            let (until, tag, picture) = read(&e.path()).unwrap();
            keep(&e.path(), until - seconds, &tag, &picture);
        }
    }

    #[test]
    fn a_picture_is_asked_for_once() {
        let _home = state::test_home();
        state::remove_tree(&folder());
        let web = servers(Arc::new(Mutex::new(200)), Arc::default());
        fake(&web.url, KEPT);
        rt::block_on(async {
            let (picture, good) = tile(3, 4, 5).await.unwrap();
            assert_eq!((picture.clone(), good), (png("/3/4/5.png"), 600000));
            assert_eq!(tile(3, 4, 5).await.unwrap().0, picture);
            assert_eq!(web.asked.lock().unwrap().len(), 1);
            assert!(web.asked.lock().unwrap()[0].header("user-agent").contains(" (+https://github.com/"));
            // Once it's old, only whether it changed.
            age(600001.0);
            assert_eq!(tile(3, 4, 5).await.unwrap(), (picture, 600000));
            assert_eq!(web.asked.lock().unwrap()[1].header("if-none-match"), "\"t1\"");
            tile(3, 4, 5).await.unwrap();
            assert_eq!(web.asked.lock().unwrap().len(), 2);
            // Several at once make one request.
            let all: Vec<_> = (0..6).map(|_| rt::spawn(tile(1, 0, 0))).collect();
            for t in all { t.await.unwrap().unwrap(); }
            assert_eq!(web.asked.lock().unwrap().len(), 3);
            assert!(ASKING.with(|a| a.borrow().is_empty()));
            for (z, x, y) in [(20, 0, 0), (1, 2, 0), (0, 0, 1)] {
                assert!(tile(z, x, y).await.is_err());
            }
            assert_eq!(web.asked.lock().unwrap().len(), 3);
        });
        fake("", 0);
    }

    #[test]
    fn an_old_one_is_better_than_none() {
        let _home = state::test_home();
        state::remove_tree(&folder());
        let status = Arc::new(Mutex::new(200));
        let web = servers(status.clone(), Arc::default());
        fake(&web.url, KEPT);
        rt::block_on(async {
            let picture = tile(1, 1, 1).await.unwrap().0;
            age(1e6);
            *status.lock().unwrap() = 503;
            assert_eq!(tile(1, 1, 1).await.unwrap(), (picture.clone(), 60));
            assert!(tile(1, 0, 1).await.unwrap_err().contains("HTTP 503"));
            web.close();
            assert_eq!(tile(1, 1, 1).await.unwrap(), (picture, 60));
            // Not asked again at once for each one the page shows.
            let started = Instant::now();
            for x in 0..8 {
                assert!(tile(5, x, 1).await.unwrap_err().contains("couldn't be reached"));
            }
            assert!(started.elapsed() < Duration::from_millis(500));
        });
        fake("", 0);
    }

    #[test]
    fn the_oldest_go_when_there_are_many() {
        let _home = state::test_home();
        state::remove_tree(&folder());
        let web = servers(Arc::new(Mutex::new(200)), Arc::default());
        fake(&web.url, 700);
        rt::block_on(async {
            for x in 0..12 {
                tile(4, x, 0).await.unwrap();
                let f = std::fs::File::options().append(true).open(folder().join(format!("4-{x}-0"))).unwrap();
                f.set_modified(UNIX_EPOCH + Duration::from_secs(x as u64)).unwrap();
            }
            WRITTEN.with(|w| w.set(100));
            tile(4, 12, 0).await.unwrap();
        });
        let mut left: Vec<u32> = std::fs::read_dir(folder()).unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().split('-').nth(1).unwrap().parse().unwrap()).collect();
        left.sort();
        assert!(!left.is_empty() && left.len() < 12, "{left:?}");
        assert_eq!(left, (13 - left.len() as u32..13).collect::<Vec<_>>());
        fake("", 0);
    }

    #[test]
    fn places() {
        let place = |at: [f64; 2], p: Json| json!({"geometry": {"coordinates": at}, "properties": p});
        let features = Arc::new(Mutex::new(json!([
            place([9.19, 45.46], json!({"name": "Duomo", "street": "Piazza del Duomo", "city": "Milan", "state": "Lombardy", "country": "Italy"})),
            place([1.0, 2.0], json!({"name": null, "street": "Via Roma", "housenumber": "1", "city": "Turin", "country": "Italy"})),
            place([1.1, 2.0], json!({"street": "Via Roma", "housenumber": "1", "city": "Turin", "country": "Italy"})),
            place([13.0, 52.0], json!({"name": "Berlin", "city": "Berlin", "state": "Berlin", "country": "Germany"})), {"geometry": null}])));
        let status = Arc::new(Mutex::new(200));
        let web = servers(status.clone(), features.clone());
        fake(&web.url, KEPT);
        rt::block_on(async {
            assert_eq!(json!(search("duomo & co").await.unwrap()), json!([
                {"at": [45.46, 9.19], "name": "Duomo", "where": "Piazza del Duomo, Milan, Lombardy, Italy"},
                {"at": [2.0, 1.0], "name": "Via Roma 1", "where": "Turin, Italy"}, {"at": [52.0, 13.0], "name": "Berlin", "where": "Germany"}]));
            assert!(web.asked.lock().unwrap()[0].path.starts_with("/api/?q=duomo%20%26%20co&"));
            assert_eq!(name_of(45.46, 9.19).await.unwrap(), "Duomo");
            assert!(web.asked.lock().unwrap()[1].path.contains("/reverse?lat=45.460000&lon=9.190000"));
            *features.lock().unwrap() = json!([]);
            assert_eq!((search("x").await.unwrap(), name_of(1.0, 1.0).await.unwrap()), (vec![], String::new()));
            *status.lock().unwrap() = 429;
            assert!(search("x").await.unwrap_err().contains("busy"));
        });
        fake("", 0);
    }
}
