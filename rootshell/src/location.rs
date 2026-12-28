//! Tools › Location: where this iPhone is told it is. SideInstaller's
//! Location page (LocationView.swift): a place set through Apple's developer
//! tools (device/dvt.rs), which needs the developer disk image, as JIT does;
//! saved places; and routes, from a file (routes.rs) or planned along
//! streets (planner.rs), that the iPhone then moves along.
//!
//! iOS gives an iPhone its own location back once the connection that set
//! another one ends, and when it isn't told again for a while. So a task of
//! its own holds that connection, on a tunnel no other task uses, and sends
//! the place every 4 s, or where a route has got to every half second.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

use crate::app::App;
use crate::device::dvt::{self, Fault, LocationSimulation};
use crate::device::session::Session;
use crate::planner::{self, Planned};
use crate::routes::{self, Point, Route, Timeline};
use crate::{logf, maps, rt, state};

pub const TITLE: &str = "Location spoofing";
/// Between sends of a place that's held (StikDebug's).
const RESEND: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 4000 });
/// Between sends along a route.
const TICK: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 500 });
/// How long a send waits for its answer.
const WAIT: Duration = if cfg!(test) { Duration::from_millis(150) } else { dvt::TIMEOUT };
/// Sends in a row: a connection that has died can still look open.
const FAILED: u32 = 3;
/// What a route does at its end.
const STAY: &str = "stay";
const AGAIN: &str = "again";
const RESET: &str = "reset";

pub const CLOSED: &str = "The connection that held the location closed, so this iPhone goes back to its own. Set the location \
                          again to go on.";

/// A route on its way.
struct Playing {
    timeline: Timeline,
    planned: Option<Arc<Planned>>,
    /// When it would have left, had it never paused.
    started: Instant,
    elapsed: f64,
    paused: bool,
    /// Which one it is.
    number: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: u64,
    pub name: String,
    pub at: [f64; 2],
}

/// The connection the location is held on.
struct Held {
    sim: LocationSimulation,
    _session: Option<Arc<Session>>,
    /// Ends the task that goes on sending.
    over: Arc<AtomicBool>,
    kept: bool,
}

struct State {
    /// Where the iPhone is told it is.
    at: Option<Point>,
    playing: Option<Playing>,
    /// Kept here for what's shown: `held` is locked while a message is out.
    holding: bool,
    places: Vec<Place>,
    stops: Vec<Place>,
    /// The last number given to a stop, a plan or a route.
    numbers: u64,
    mode: &'static str,
    from_here: bool,
    /// The way on the map: from a file or planned, one at a time.
    route: Option<Route>,
    planned: Option<Arc<Planned>>,
    /// The plan that's on its way.
    asked: u64,
    speed: &'static str,
    end: &'static str,
    /// Which way is on the map: the page asks for its points once it changes.
    way: u64,
    resend: Duration,
}

#[derive(Clone)]
pub struct Location {
    state: Arc<Mutex<State>>,
    /// One message at a time to the iPhone; taken before `state`, never after.
    held: Arc<AsyncMutex<Option<Held>>>,
}

#[cfg(test)]
thread_local! {
    /// A test's iPhone in place of the real one.
    #[allow(clippy::type_complexity)]
    pub static DIAL: std::cell::RefCell<Option<Box<dyn Fn() -> Result<dvt::Wire, String>>>> = const { std::cell::RefCell::new(None) };
}

fn one_of<'a>(value: &str, all: &[&'a str]) -> Option<&'a str> {
    all.iter().find(|a| **a == value).copied()
}

const MODES: [&str; 3] = [routes::WALK, routes::CYCLE, routes::DRIVE];

/// The (latitude, longitude) the page or a command sent.
pub fn point(at: &Json) -> Result<Point, String> {
    match at.as_array().map(Vec::as_slice) {
        Some([a, b]) => match (a.as_f64(), b.as_f64()) {
            (Some(a), Some(b)) if routes::valid(a, b) => return Ok((a, b)),
            _ => {}
        },
        _ => {}
    }
    Err("That isn't a valid coordinate.".into())
}

/// The saved places.
pub fn saved() -> Vec<Place> {
    let read = || serde_json::from_str::<Vec<Place>>(&std::fs::read_to_string(state::path("places.json")).ok()?).ok();
    read().filter(|l| l.iter().all(|p| routes::valid(p.at[0], p.at[1]))).unwrap_or_default()
}

fn save(places: &[Place]) -> Result<(), String> {
    state::write_private(&state::path("places.json"), json!(places).to_string().as_bytes()).map_err(|e| format!("Couldn't save the place: {e}"))
}

impl State {
    fn still(&self, what: &str) -> Result<(), String> {
        if self.playing.is_some() { Err(format!("A route is playing. Stop it to {what}.")) } else { Ok(()) }
    }

    fn stops_free(&self) -> Result<(), String> {
        if self.playing.as_ref().is_some_and(|p| p.planned.is_some()) {
            return Err("The route is playing. Stop it to change its stops.".into());
        }
        Ok(())
    }

    /// Forgets the planned route, and one that's on its way, once what it
    /// was made from changed. One that's playing goes on.
    fn drop_plan(&mut self) {
        if self.playing.as_ref().is_some_and(|p| p.planned.is_some()) {
            return;
        }
        self.asked = 0;
        if self.planned.take().is_some() {
            self.way += 1;
        }
    }

    /// Nothing is held any more: a route planned from there wouldn't start
    /// there.
    fn forget(&mut self) {
        self.playing = None;
        if self.at.take().is_some() && self.from_here {
            self.drop_plan();
        }
    }

    /// Ends the route `number` where it is. False when it isn't playing.
    fn halt(&mut self, number: u64) -> bool {
        let is = self.playing.as_ref().is_some_and(|p| p.number == number);
        if is {
            self.playing = None;
        }
        is
    }

    fn stop_at(&self, id: u64) -> Result<usize, String> {
        self.stops.iter().position(|s| s.id == id).ok_or_else(|| "That stop isn't there any more.".into())
    }
}

impl State {
    fn fresh() -> State {
        State {
            at: None, playing: None, holding: false, places: saved(), stops: Vec::new(), numbers: 0, mode: routes::DRIVE, from_here: true,
            route: None, planned: None, asked: 0, speed: routes::WALK, end: STAY, way: 0, resend: RESEND,
        }
    }
}

impl Default for Location {
    fn default() -> Location {
        Location {
            state: Arc::new(Mutex::new(State::fresh())),
            held: Arc::default(),
        }
    }
}

impl Location {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ the page

    /// Whether the iPhone is told where it is: siboot X stays open for it.
    pub fn holding(&self) -> bool {
        self.lock().holding
    }

    /// What the page shows of it.
    pub fn shown(&self) -> Json {
        let s = self.lock();
        json!({
            "at": s.at.map(|(a, b)| [a, b]), "places": s.places, "stops": s.stops, "mode": s.mode, "from_here": s.from_here,
            "speed": s.speed, "end": s.end, "way": s.way,
            "route": s.route.as_ref().map(|r| json!({
                "name": r.name, "distance": r.distance,
                "speeds": r.speeds().into_iter().map(|p| json!([p, r.duration(p)])).collect::<Vec<_>>()})),
            "planned": s.planned.as_ref().map(|p| json!({
                "mode": p.mode, "distance": p.distance, "mapped": p.mapped, "duration": p.timeline.duration,
                "start": p.start.map(|(a, b)| [a, b])})),
            "playing": s.playing.as_ref().map(|p| json!({
                "elapsed": p.elapsed, "duration": p.timeline.duration, "paused": p.paused, "planned": p.planned.is_some(),
                "road": p.planned.as_ref().map(|r| r.road(p.elapsed))})),
        })
    }

    /// The way on the map, as few points as it takes.
    pub fn drawn(&self) -> Json {
        let (points, number) = {
            let s = self.lock();
            let points = s.planned.as_ref().map(|p| p.timeline.points.clone()).or_else(|| s.route.as_ref().map(|r| r.points.clone()));
            (points.unwrap_or_default(), s.way)
        };
        let five = |v: f64| (v * 1e5).round() / 1e5;
        json!({"way": number, "points": routes::drawn(&points, 2000).iter().map(|(a, b)| [five(*a), five(*b)]).collect::<Vec<_>>()})
    }

    // ------------------------------------------------------------ holding a place

    /// The connection the location is held on.
    async fn open(&self, app: &App) -> Result<Held, String> {
        #[cfg(test)]
        if let Some(wire) = DIAL.with(|d| d.borrow().as_ref().map(|d| d())) {
            let sim = LocationSimulation::over(wire?).await.map_err(|e| e.to_string())?;
            return Ok(Held { sim, _session: None, over: Arc::default(), kept: false });
        }
        let session = app.developer_device(TITLE).await?;
        app.status("Opening the location service");
        let sim = LocationSimulation::open(&session).await?;
        app.hand_over(&session).await;
        Ok(Held { sim, _session: Some(session), over: Arc::default(), kept: false })
    }

    /// Lets go of the connection. `clear`: the iPhone's own location is
    /// asked for first; the connection's end gives it back too.
    async fn close(&self, clear: bool) {
        let mut held = self.held.lock().await;
        self.lock().holding = false;
        if let Some(mut h) = held.take() {
            h.over.store(true, Ordering::Relaxed);
            if clear {
                if let Err(e) = h.sim.clear(Duration::from_secs(5)).await {
                    logf!("location: not reset ({e}); its connection's end does it");
                }
            }
        }
    }

    async fn send(&self, to: Point) -> Result<(), Fault> {
        let mut held = self.held.lock().await;
        let Some(h) = held.as_mut() else { return Err(Fault::Closed("the connection closed".into())) };
        h.sim.set(to.0, to.1, WAIT).await?;
        self.lock().at = Some(to);
        Ok(())
    }

    /// Tells the iPhone it's at `to` and goes on telling it, in a task: the
    /// connection is opened first when there's none. One that closed without
    /// a word is opened again.
    async fn put(&self, app: &App, to: Point) -> Result<(), String> {
        loop {
            let kept = self.held.lock().await.is_some();
            let told = async {
                if !kept {
                    let h = self.open(app).await?;
                    *self.held.lock().await = Some(h);
                    self.lock().holding = true;
                }
                self.send(to).await.map_err(|e| e.to_string())
            };
            let Err(e) = told.await else { break };
            self.close(false).await;
            if !kept {
                self.lock().forget();
                return Err(e);
            }
            logf!("location: the connection had closed ({e}); opening it again");
        }
        if let Some(h) = self.held.lock().await.as_mut().filter(|h| !h.kept) {
            h.kept = true;
            let (me, app, over) = (self.clone(), app.clone(), h.over.clone());
            rt::spawn(async move { me.keep(&app, over).await });
        }
        Ok(())
    }

    /// Goes on telling the iPhone where it is, until it's `over`.
    async fn keep(&self, app: &App, over: Arc<AtomicBool>) {
        let (mut failed, mut tried) = (0, Instant::now());
        loop {
            rt::time::sleep(TICK).await;
            let (error, route) = {
                let mut held = self.held.lock().await;
                let Some(h) = held.as_mut().filter(|_| !over.load(Ordering::Relaxed)) else { return };
                let now = Instant::now();
                let (to, route) = {
                    let s = self.lock();
                    match s.playing.as_ref().filter(|p| !p.paused) {
                        Some(p) => {
                            let elapsed = now.duration_since(p.started).as_secs_f64().min(p.timeline.duration);
                            (p.timeline.at(elapsed), Some((p.number, elapsed, elapsed >= p.timeline.duration)))
                        }
                        None if now.duration_since(tried) < s.resend => continue,
                        None => match s.at { Some(at) => (at, None), None => continue },
                    }
                };
                tried = now;
                let error = h.sim.set(to.0, to.1, WAIT).await.err();
                if error.is_none() {
                    failed = 0;
                    let mut s = self.lock();
                    s.at = Some(to);
                    if let (Some((number, elapsed, _)), Some(p)) = (route, s.playing.as_mut()) {
                        if p.number == number {
                            p.elapsed = elapsed;
                        }
                    }
                }
                (error, route)
            };
            let Some(error) = error else {
                if let Some((number, _, true)) = route {
                    self.arrived(app, number).await;
                }
                continue;
            };
            failed += 1;
            logf!("location: not sent ({error})");
            if matches!(error, Fault::Closed(_)) || failed >= FAILED {
                self.close(false).await;
                self.lock().forget();
                return app.note("location", TITLE, CLOSED, "");
            }
            if let Some((number, ..)) = route {
                // The iPhone stays where it got to, and is told so again above.
                self.lock().halt(number);
                app.note("location", TITLE, &format!("The route stopped: {}.", error.to_string().trim_end_matches('.')), "");
            }
        }
    }

    async fn arrived(&self, app: &App, number: u64) {
        let end = {
            let mut s = self.lock();
            if let (AGAIN, Some(p)) = (s.end, s.playing.as_mut().filter(|p| p.number == number && p.timeline.duration > 0.0)) {
                (p.started, p.elapsed) = (Instant::now(), 0.0);
                return logf!("location: the route's end, starting again");
            }
            if !s.halt(number) {
                return;
            }
            s.end
        };
        let said = if end == RESET {
            self.close(true).await;
            self.lock().forget();
            "Route finished. This iPhone is using its own location again."
        } else {
            "Route finished. This iPhone stays at its last point."
        };
        app.note("location", TITLE, "", said);
    }

    // ------------------------------------------------------------ what tasks do

    fn was_set(&self, to: Point, name: &str) -> String {
        let mut s = self.lock();
        if s.from_here {
            s.drop_plan();          // it started where the iPhone was
        }
        logf!("location: set to {}", routes::shown(to));
        format!("Location set to {}.", if name.is_empty() { routes::shown(to) } else { name.into() })
    }

    /// Tells the iPhone it's at `at`, called `name` where that's a saved
    /// place.
    pub async fn set(&self, app: &App, at: &Json, name: &str) -> Result<String, String> {
        let to = point(at)?;
        self.lock().playing = None;
        self.put(app, to).await?;
        Ok(self.was_set(to, name))
    }

    /// Puts the iPhone at the way's first point and moves it along.
    pub async fn play(&self, app: &App) -> Result<String, String> {
        let (timeline, planned) = {
            let s = self.lock();
            if s.playing.is_some() {
                return Err("A route is playing already.".into());
            }
            match (&s.planned, &s.route) {
                (Some(p), _) => (p.timeline.clone(), Some(p.clone())),
                (None, Some(r)) => (r.timeline(s.speed), None),
                (None, None) => return Err("Plan a route or import one first.".into()),
            }
        };
        self.put(app, timeline.points[0]).await?;
        logf!("location: playing {}, {:.0} s", if planned.is_some() { "a planned route" } else { "a route from a file" }, timeline.duration);
        let mut s = self.lock();
        s.numbers += 1;
        let number = s.numbers;
        s.playing = Some(Playing { timeline, planned, started: Instant::now(), elapsed: 0.0, paused: false, number });
        Ok(String::new())
    }

    /// Plans a route to a place and plays it, from `start` or else from
    /// where the iPhone is told it is: Shortcuts' Travel to Place in
    /// SideInstaller. The page shows it as if it had been planned there.
    async fn travel(&self, app: &App, r: &Json) -> Result<String, String> {
        let text = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let start = Some(&r["start"]).filter(|s| !s.is_null());
        {
            let mut s = self.lock();
            if start.is_none() && s.at.is_none() {
                return Err("Set a location first, or say where the route starts.".into());
            }
            s.playing = None;
            s.mode = one_of(&text("mode"), &MODES).unwrap_or(routes::WALK);
            (s.from_here, s.end) = (start.is_none(), STAY);
            s.stops.clear();
            s.drop_plan();
        }
        if let Some(at) = start {
            self.add_stop(at, &text("start_name"))?;
        }
        self.add_stop(&r["at"], &text("name"))?;
        let changed = self.find_route(app).await?;
        if !changed.is_empty() {
            return Err(changed);
        }
        self.play(app).await?;
        let s = self.lock();
        Ok(format!("Route started: {}.", s.planned.as_ref().map(|p| routes::in_words(p.distance, p.timeline.duration)).unwrap_or_default()))
    }

    /// Plays the way in a file, at a speed or else as it was recorded, or
    /// walking: SideInstaller's Play GPX Route.
    async fn play_file(&self, app: &App, r: &Json) -> Result<String, String> {
        let name = r["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Route");
        let data = base64::engine::general_purpose::STANDARD.decode(r["data"].as_str().unwrap_or("")).unwrap_or_default();
        self.lock().playing = None;
        let loaded = self.load(&data, name)?;
        if !loaded["place"].is_null() {
            return self.set(app, &loaded["place"], name.rsplit_once('.').map_or(name, |n| n.0)).await;
        }
        self.choose("", None, r["speed"].as_str().unwrap_or(""), STAY)?;
        self.play(app).await?;
        let s = self.lock();
        Ok(format!("Route started: {}.", s.route.as_ref().map(|r| routes::in_words(r.distance, r.duration(s.speed))).unwrap_or_default()))
    }

    /// What a command asks for, in a task: `r` as the page's requests are.
    pub async fn ask(&self, app: &App, r: &Json) -> Result<String, String> {
        match r["do"].as_str() {
            Some("travel") => self.travel(app, r).await,
            Some("file") => self.play_file(app, r).await,
            _ => self.set(app, &r["at"], r["name"].as_str().unwrap_or("")).await,
        }
    }

    /// Plans a route through the stops, from where the iPhone is told it is
    /// when that's how it's set.
    pub async fn find_route(&self, app: &App) -> Result<String, String> {
        let (start, stops, mode, asked) = {
            let mut s = self.lock();
            s.still("plan another")?;
            let start = s.at.filter(|_| s.from_here);
            let stops: Vec<Point> = start.into_iter().chain(s.stops.iter().map(|p| (p.at[0], p.at[1]))).collect();
            s.numbers += 1;
            s.asked = s.numbers;
            (start, stops, s.mode, s.asked)
        };
        if stops.len() < 2 {
            return Err(if stops.is_empty() { "Add two stops to plan a route." } else { "Add one more stop to plan a route." }.into());
        }
        app.needs_internet_for_route().await?;
        app.status("Finding the route");
        let mut planned = planner::plan(&stops, mode).await?;
        planned.start = start;
        let mut s = self.lock();
        if s.asked != asked {
            return Ok("The stops changed meanwhile. Find the route again.".into());
        }
        logf!("location: planned a {mode} route through {} places: {} points, {:.0} m, {:.0} s{}", stops.len(), planned.timeline.points.len(),
              planned.distance, planned.timeline.duration,
              planned.mapped.map(|m| format!(", {:.0}% of the limits mapped", (m * 100.0).floor())).unwrap_or_default());
        (s.route, s.planned, s.asked) = (None, Some(Arc::new(planned)), 0);
        s.way += 1;
        Ok(String::new())
    }

    // ------------------------------------------------------------ what's done at once

    /// `set` with no task, while the connection is open. None when it takes
    /// one.
    pub async fn set_now(&self, at: &Json, name: &str) -> Result<Option<String>, String> {
        if !self.holding() {
            return Ok(None);
        }
        let to = point(at)?;
        self.lock().playing = None;
        match self.send(to).await {
            Ok(()) => Ok(Some(self.was_set(to, name))),
            Err(e) => {
                logf!("location: not moved at once: {e}");
                Ok(None)
            }
        }
    }

    /// The iPhone's own location again.
    pub async fn reset(&self) -> String {
        self.close(true).await;
        self.lock().forget();
        logf!("location: reset");
        "Location reset. This iPhone is using its own again.".into()
    }

    pub fn pause(&self) {
        if let Some(p) = self.lock().playing.as_mut() {
            p.paused = true;
        }
    }

    pub fn resume(&self) {
        if let Some(p) = self.lock().playing.as_mut().filter(|p| p.paused) {
            p.started = Instant::now().checked_sub(Duration::from_secs_f64(p.elapsed)).unwrap_or_else(Instant::now);
            p.paused = false;
        }
    }

    /// Ends the route where it has got to, and keeps the iPhone there.
    pub fn stop(&self, app: &App) -> Result<(), String> {
        if self.lock().playing.take().is_none() {
            return Err("No route is playing.".into());
        }
        app.note("location", TITLE, "", "Route stopped. This iPhone stays where it got to.");
        Ok(())
    }

    /// How a route is travelled. Its end can change on the way.
    pub fn choose(&self, mode: &str, from_here: Option<bool>, speed: &str, end: &str) -> Result<(), String> {
        let mut s = self.lock();
        if let Some(mode) = one_of(mode, &MODES).filter(|m| *m != s.mode) {
            s.still("change it")?;
            s.mode = mode;
            s.drop_plan();
        }
        if let Some(from_here) = from_here.filter(|f| *f != s.from_here) {
            s.still("change it")?;
            s.from_here = from_here;
            s.drop_plan();
        }
        if let Some(speed) = s.route.as_ref().and_then(|r| one_of(speed, &r.speeds())) {
            s.still("change it")?;
            s.speed = speed;
        }
        if let Some(end) = one_of(end, &[STAY, AGAIN, RESET]) {
            s.end = end;
        }
        Ok(())
    }

    /// A route from a file: kept as the way on the map. A file with one spot
    /// in it only says where that is, and the page moves the map there:
    /// {"place": …}.
    pub fn load(&self, data: &[u8], file_name: &str) -> Result<Json, String> {
        self.keep_route(routes::read(data, file_name)?)
    }

    fn keep_route(&self, route: Route) -> Result<Json, String> {
        if route.single() {
            return Ok(json!({"place": [route.points[0].0, route.points[0].1]}));
        }
        let mut s = self.lock();
        s.still("import another")?;
        logf!("location: a route from a file: {} points, {:.0} m{}", route.points.len(), route.distance, if route.times.is_some() { ", timed" } else { "" });
        (s.asked, s.planned) = (0, None);
        s.speed = route.speeds()[0];
        s.route = Some(route);
        s.way += 1;
        Ok(json!({"way": s.way}))
    }

    /// Takes the way off the map.
    pub fn drop_way(&self) -> Result<(), String> {
        let mut s = self.lock();
        s.still("remove it")?;
        (s.route, s.planned, s.asked) = (None, None, 0);
        s.way += 1;
        Ok(())
    }

    // ------------------------------------------------------------ stops

    /// Adds a stop. One with no name is looked up, and named once the answer
    /// comes.
    pub fn add_stop(&self, at: &Json, name: &str) -> Result<(), String> {
        let (a, b) = point(at)?;
        let id = {
            let mut s = self.lock();
            s.stops_free()?;
            s.numbers += 1;
            let id = s.numbers;
            s.stops.push(Place { id, name: name.trim().into(), at: [a, b] });
            s.drop_plan();
            id
        };
        if name.trim().is_empty() {
            let me = self.clone();
            rt::spawn(async move {
                match maps::name_of(a, b).await {
                    Ok(found) => if let Some(s) = me.lock().stops.iter_mut().find(|s| s.id == id) { s.name = found },
                    Err(e) => logf!("location: a stop's name: {e}"),
                }
            });
        }
        Ok(())
    }

    pub fn move_stop(&self, id: u64, up: bool) -> Result<(), String> {
        let mut s = self.lock();
        s.stops_free()?;
        let at = s.stop_at(id)?;
        if let Some(to) = if up { at.checked_sub(1) } else { Some(at + 1).filter(|t| *t < s.stops.len()) } {
            s.stops.swap(at, to);
            s.drop_plan();
        }
        Ok(())
    }

    pub fn remove_stop(&self, id: u64) -> Result<(), String> {
        let mut s = self.lock();
        s.stops_free()?;
        let at = s.stop_at(id)?;
        s.stops.remove(at);
        s.drop_plan();
        Ok(())
    }

    pub fn clear_stops(&self) -> Result<(), String> {
        let mut s = self.lock();
        s.stops_free()?;
        s.stops.clear();
        s.drop_plan();
        Ok(())
    }

    // ------------------------------------------------------------ saved places

    fn change_places(&self, change: impl FnOnce(&mut Vec<Place>)) -> Result<(), String> {
        let mut s = self.lock();
        let mut places = saved();           // a command can have changed them meanwhile
        change(&mut places);
        save(&places)?;
        s.places = places;
        Ok(())
    }

    /// Saved under its coordinate when it isn't given a name.
    pub fn save_place(&self, name: &str, at: &Json) -> Result<(), String> {
        let to = point(at)?;
        self.change_places(|l| l.push(Place { id: l.iter().map(|p| p.id).max().unwrap_or(0) + 1, name: named(name, to), at: [to.0, to.1] }))
    }

    pub fn rename_place(&self, id: u64, name: &str) -> Result<(), String> {
        self.change_places(|l| if let Some(p) = l.iter_mut().find(|p| p.id == id) { p.name = named(name, (p.at[0], p.at[1])) })
    }

    pub fn delete_place(&self, id: u64) -> Result<(), String> {
        self.change_places(|l| l.retain(|p| p.id != id))
    }

    /// siboot X ends, or starts again into a new build.
    pub async fn shut(&self) {
        if self.holding() {
            logf!("location: given back as siboot X ends");
            self.close(true).await;
        }
    }

    /// A reset: the iPhone's own location again, and no place or route kept.
    pub async fn forget(&self) {
        self.shut().await;
        *self.lock() = State::fresh();
    }

    /// A tap on Tools › Location, or a command's request.
    pub async fn act(&self, app: &App, r: &Json) -> Json {
        let text = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let (what, name, id) = (text("do"), text("name"), r["id"].as_u64().unwrap_or(0));
        let task = |title: &str, job: fn(App, Json) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>>>>| {
            let r = r.clone();
            match app.spawn_task("location", title, move |app| job(app, r)) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "message": e}),
            }
        };
        let said = |r: Result<String, String>| match r {
            Ok(m) => json!({"ok": true, "message": m}),
            Err(e) => json!({"ok": false, "message": e}),
        };
        let done = |r: Result<(), String>| said(r.map(|_| String::new()));
        match what.as_str() {
            "set" => match self.set_now(&r["at"], &name).await {
                Ok(None) => task(TITLE, |app, r| Box::pin(async move { app.location.ask(&app, &r).await })),
                Ok(Some(m)) => said(Ok(m)),
                Err(e) => said(Err(e)),
            },
            "travel" | "file" => task(TITLE, |app, r| Box::pin(async move { app.location.ask(&app, &r).await })),
            "play" => task(TITLE, |app, _| Box::pin(async move { app.location.play(&app).await })),
            "find" => task("Plan a route", |app, _| Box::pin(async move { app.location.find_route(&app).await })),
            "way" => {
                let mut out = self.drawn();
                out["ok"] = json!(true);
                out
            }
            "search" => {
                let typed = text("text").trim().to_string();
                match routes::coordinate(&typed) {
                    Some((a, b)) => json!({"ok": true, "found": [{"at": [a, b], "name": "", "where": ""}]}),
                    None => match maps::search(&typed).await {
                        Ok(found) => json!({"ok": true, "found": found}),
                        Err(e) => said(Err(e)),
                    },
                }
            }
            "reset" => said(Ok(self.reset().await)),
            "pause" => done(Ok(self.pause())),
            "resume" => done(Ok(self.resume())),
            "stop" => done(self.stop(app)),
            "drop" => done(self.drop_way()),
            "choose" => done(self.choose(&text("mode"), r["from_here"].as_bool(), &text("speed"), &text("end"))),
            "stop_add" => done(self.add_stop(&r["at"], &name)),
            "stop_remove" => done(self.remove_stop(id)),
            "stop_move" => done(self.move_stop(id, r["up"] == json!(true))),
            "stops_clear" => done(self.clear_stops()),
            "place_save" => done(self.save_place(&name, &r["at"])),
            "place_rename" => done(self.rename_place(id, &name)),
            "place_delete" => done(self.delete_place(id)),
            _ => said(Err(format!("siboot X doesn't know “{what}”."))),
        }
    }
}

fn named(name: &str, at: Point) -> String {
    if name.trim().is_empty() { routes::shown(at) } else { name.trim().into() }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::device::dvt::tests::{Mode, Phone, PhoneEnd};
    use crate::testweb::Web;
    use std::cell::RefCell;
    use std::rc::Rc;

    const PARIS: Point = (48.8584, 2.2945);
    const LOUVRE: Point = (48.8606, 2.3376);
    const SYDNEY: Point = (-33.8568, 151.2153);
    /// 22 m.
    const FAST: [Point; 3] = [(0.0, 0.0), (0.0, 0.0001), (0.0, 0.0002)];

    /// A place held on a stand-in iPhone, with the clock run fast.
    struct Test {
        app: App,
        phones: Rc<RefCell<Vec<Arc<Mutex<Phone>>>>>,
    }

    /// Every connection from here on is to a stand-in iPhone.
    pub fn stand_in() {
        DIAL.with(|d| *d.borrow_mut() = Some(Box::new(|| Ok(dvt::Wire::Test(PhoneEnd(Phone::new()))))));
    }

    pub fn real_one() {
        DIAL.with(|d| *d.borrow_mut() = None);
    }

    impl Test {
        fn new() -> Test {
            let _ = std::fs::remove_file(state::path("places.json"));
            let phones: Rc<RefCell<Vec<_>>> = Rc::default();
            let made = phones.clone();
            DIAL.with(|d| *d.borrow_mut() = Some(Box::new(move || {
                let phone = Phone::new();
                made.borrow_mut().push(phone.clone());
                Ok(dvt::Wire::Test(PhoneEnd(phone)))
            })));
            Test { app: App::new(), phones }
        }

        async fn act(&self, what: &str, r: Json) -> Json {
            let mut r = r;
            r["do"] = json!(what);
            self.app.location.act(&self.app, &r).await
        }

        fn shown(&self) -> Json {
            self.app.location.shown()
        }

        fn at(&self) -> Option<Point> {
            self.app.location.lock().at
        }

        fn task(&self) -> Json {
            self.app.snapshot()["task"].clone()
        }

        async fn until(&self, what: &str, is: impl Fn() -> bool) {
            let started = Instant::now();
            while !is() {
                assert!(started.elapsed() < Duration::from_secs(8), "waited for {what}: {}", self.task());
                rt::time::sleep(Duration::from_millis(3)).await;
            }
        }

        async fn ended(&self) -> Json {
            self.until("the task's end", || self.task()["running"] == json!(false)).await;
            self.task()
        }

        fn phone(&self) -> Arc<Mutex<Phone>> {
            self.phones.borrow().last().unwrap().clone()
        }

        fn places(&self) -> Vec<Option<Point>> {
            self.phone().lock().unwrap().places()
        }

        fn mode(&self, m: Mode) {
            self.phone().lock().unwrap().mode = m;
        }

        async fn set(&self, at: Point) -> String {
            assert_eq!(self.act("set", json!({"at": [at.0, at.1]})).await, json!({"ok": true}));
            let t = self.ended().await;
            assert_eq!(t["error"], "");
            t["result"].as_str().unwrap().into()
        }

        /// A route recorded over `seconds`.
        fn load(&self, seconds: f64) -> Result<Json, String> {
            self.app.location.keep_route(Route::new("Run", FAST.to_vec(), Some(vec![0.0, seconds / 2.0, seconds])))
        }

        async fn play(&self) {
            assert_eq!(self.act("play", json!({})).await, json!({"ok": true}));
            assert_eq!(self.ended().await["error"], "");
        }
    }

    async fn pause(ms: u64) {
        rt::time::sleep(Duration::from_millis(ms)).await;
    }

    #[test]
    fn a_place_is_held_until_its_reset() {
        let _home = state::test_home();
        rt::block_on(async {
            let t = Test::new();
            assert_eq!(t.at(), None);
            assert_eq!(t.set(PARIS).await, "Location set to 48.85840, 2.29450.");
            assert!(t.at() == Some(PARIS) && t.app.location.holding());
            t.until("it being sent again", || t.places().len() > 3).await;
            assert!(t.places().iter().all(|p| *p == Some(PARIS)));
            // Moved at once, with no task, and called what the saved place is.
            assert_eq!(t.act("set", json!({"at": [SYDNEY.0, SYDNEY.1], "name": "Opera"})).await,
                       json!({"ok": true, "message": "Location set to Opera."}));
            assert_eq!((t.places().last().copied().unwrap(), t.at(), t.phones.borrow().len()), (Some(SYDNEY), Some(SYDNEY), 1));
            assert_eq!(t.act("reset", json!({})).await["message"], "Location reset. This iPhone is using its own again.");
            assert!(t.places().last().copied().unwrap().is_none() && t.phone().lock().unwrap().closed && t.at().is_none() && !t.app.location.holding());
            let told = t.places().len();
            pause(100).await;
            assert_eq!(t.places().len(), told);
            assert_eq!(t.act("reset", json!({})).await["ok"], true);        // nothing to reset
            t.set(LOUVRE).await;
            assert_eq!(t.phones.borrow().len(), 2);
            for at in [json!(null), json!([91, 0]), json!([0, 181]), json!([1]), json!(["1", "2"]), json!([true, 1])] {
                assert_eq!(t.act("set", json!({"at": at})).await["message"], "That isn't a valid coordinate.");
            }
            t.app.location.shut().await;
            assert!(t.phone().lock().unwrap().closed);
        });
    }

    #[test]
    fn a_connection_that_closes() {
        let _home = state::test_home();
        rt::block_on(async {
            let t = Test::new();
            t.set(PARIS).await;
            t.app.location.lock().resend = Duration::from_secs(60);         // nobody noticed yet
            pause(50).await;
            t.mode(Mode::Gone);
            assert_eq!(t.set(LOUVRE).await, "Location set to 48.86060, 2.33760.");
            assert!(t.phones.borrow().len() == 2 && t.phones.borrow()[0].lock().unwrap().closed && t.places()[0] == Some(LOUVRE));
            t.app.location.lock().resend = RESEND;
            // Meanwhile: it's said.
            t.mode(Mode::Gone);
            t.until("the closed connection", || t.at().is_none()).await;
            t.until("what's said", || t.task()["error"] == CLOSED).await;
            // One answer missed is let go, and three aren't.
            t.set(PARIS).await;
            t.mode(Mode::Refuse);
            pause(60).await;
            t.mode(Mode::Ok);
            pause(150).await;
            assert_eq!(t.at(), Some(PARIS));
            t.mode(Mode::Silent);
            t.until("it giving up", || t.at().is_none()).await;
            t.until("what's said", || t.task()["error"] == CLOSED).await;
            // A setup that fails is said and holds nothing.
            DIAL.with(|d| *d.borrow_mut() = Some(Box::new(|| Err("Location spoofing cancelled.".into()))));
            t.act("set", json!({"at": [1, 1]})).await;
            assert_eq!(t.ended().await["error"], "Location spoofing cancelled.");
            assert!(t.at().is_none() && !t.app.location.holding());
        });
    }

    #[test]
    fn saved_places() {
        let _home = state::test_home();
        rt::block_on(async {
            let mut t = Test::new();
            t.act("place_save", json!({"at": [PARIS.0, PARIS.1], "name": " Eiffel "})).await;
            t.act("place_save", json!({"at": [SYDNEY.0, SYDNEY.1], "name": "  "})).await;
            assert_eq!(t.shown()["places"], json!([{"id": 1, "name": "Eiffel", "at": [PARIS.0, PARIS.1]},
                                                   {"id": 2, "name": "-33.85680, 151.21530", "at": [SYDNEY.0, SYDNEY.1]}]));
            t.act("place_rename", json!({"id": 2, "name": "Opera"})).await;
            t.act("place_delete", json!({"id": 1})).await;
            t.act("place_save", json!({"at": [LOUVRE.0, LOUVRE.1], "name": "Louvre"})).await;
            t.app = App::new();             // the next start
            let names = |t: &Test| t.shown()["places"].as_array().unwrap().iter().map(|p| (p["id"].as_u64().unwrap(), p["name"].as_str().unwrap().to_string())).collect::<Vec<_>>();
            assert_eq!(names(&t), [(2, "Opera".to_string()), (3, "Louvre".to_string())]);
            t.act("place_rename", json!({"id": 3, "name": ""})).await;
            assert_eq!(names(&t)[1].1, "48.86060, 2.33760");
            state::write_private(&state::path("places.json"), b"[{\"id\": 1}]").unwrap();
            assert_eq!(saved(), []);
            let _ = std::fs::remove_file(state::path("places.json"));
        });
    }

    #[test]
    fn a_route_is_played_to_its_end_and_stays_there() {
        let _home = state::test_home();
        rt::block_on(async {
            let t = Test::new();
            assert_eq!(t.load(0.2).unwrap(), json!({"way": 1}));
            let s = t.shown();
            assert_eq!((s["route"]["name"].as_str(), s["speed"].as_str(), s["route"]["speeds"].as_array().unwrap().len()), (Some("Run"), Some("recorded"), 4));
            assert_eq!(t.act("way", json!({})).await, json!({"ok": true, "way": 1, "points": [[0.0, 0.0], [0.0, 0.0001], [0.0, 0.0002]]}));
            t.play().await;
            t.until("the end", || t.task()["result"] == "Route finished. This iPhone stays at its last point.").await;
            assert!(t.at() == Some(FAST[2]) && t.shown()["playing"].is_null());
            let east: Vec<f64> = t.places().iter().map(|p| p.unwrap().1).collect();
            assert!(east[0] == 0.0 && east.windows(2).all(|w| w[0] <= w[1]) && *east.last().unwrap() == 0.0002, "{east:?}");
            assert!(east.iter().filter(|e| **e > 0.0 && **e < 0.0002).count() > 3);
            t.until("it being held there", || t.places().len() > east.len() + 2).await;
            // Again, and then home.
            t.load(0.1).unwrap();
            t.act("choose", json!({"end": "again"})).await;
            t.play().await;
            let ends = |t: &Test| t.places().windows(2).filter(|w| w[0] == Some(FAST[2]) && w[1] != w[0]).count();
            t.until("the third time round", || ends(&t) > 2).await;
            t.act("choose", json!({"end": "reset"})).await;                 // on the way
            t.until("the end", || t.at().is_none()).await;
            t.until("what's said", || t.task()["result"].as_str().is_some_and(|r| r.contains("using its own location again"))).await;
            assert!(t.places().last().unwrap().is_none() && t.phone().lock().unwrap().closed);
        });
    }

    #[test]
    fn it_pauses_and_carries_on() {
        let _home = state::test_home();
        rt::block_on(async {
            let t = Test::new();
            t.load(0.6).unwrap();
            t.play().await;
            t.until("it moving", || t.shown()["playing"]["elapsed"].as_f64().unwrap() > 0.1).await;
            t.act("pause", json!({})).await;
            pause(50).await;
            let at = t.at().unwrap();
            pause(200).await;
            assert!(t.at() == Some(at) && t.shown()["playing"]["paused"] == true && t.places().last().unwrap() == &Some(at));
            t.act("resume", json!({})).await;
            t.until("it moving again", || t.at().unwrap().1 > at.1).await;
            assert!(t.at().unwrap().1 < 0.0002 && t.shown()["playing"]["paused"] == false);
            t.act("stop", json!({})).await;
            pause(30).await;
            let stopped = t.at();
            assert_eq!((t.shown()["playing"].clone(), t.task()["result"].as_str()), (Json::Null, Some("Route stopped. This iPhone stays where it got to.")));
            pause(100).await;
            assert_eq!(t.at(), stopped);
            assert_eq!(t.act("stop", json!({})).await, json!({"ok": false, "message": "No route is playing."}));
            // What's refused on the way.
            t.load(30.0).unwrap();
            t.play().await;
            for (what, r) in [("drop", json!({})), ("find", json!({})), ("play", json!({})), ("choose", json!({"speed": "walk"})), ("choose", json!({"mode": "walk"}))] {
                let answer = t.act(what, r).await;
                let said = if answer["ok"] == true { t.ended().await["error"].clone() } else { answer["message"].clone() };
                assert!(said.as_str().unwrap().contains("playing"), "{what}: {said}");
            }
            assert!(t.load(1.0).unwrap_err().contains("playing"));
            // A place set meanwhile ends it.
            t.act("set", json!({"at": [PARIS.0, PARIS.1]})).await;
            assert!(t.shown()["playing"].is_null() && t.at() == Some(PARIS));
            pause(50).await;
            assert_eq!(t.places().last().unwrap(), &Some(PARIS));
            // A send that fails ends the route and holds the place.
            t.play().await;
            t.mode(Mode::Refuse);
            t.until("the route's end", || t.shown()["playing"].is_null()).await;
            t.mode(Mode::Ok);
            t.until("what's said", || t.task()["error"].as_str().unwrap().contains("not permitted")).await;
            let told = t.places().len();
            t.until("the place being held", || t.places().len() > told + 2).await;
            assert!(t.at().is_some());
        });
    }

    #[test]
    fn a_file_with_one_place_only_says_where() {
        let _home = state::test_home();
        rt::block_on(async {
            let t = Test::new();
            assert_eq!(t.app.location.load(b"48.8584, 2.2945", "place.txt").unwrap(), json!({"place": [PARIS.0, PARIS.1]}));
            assert!(t.shown()["route"].is_null());
            assert_eq!(t.act("way", json!({})).await, json!({"ok": true, "way": 0, "points": []}));
            // Commands: a file, played or gone to.
            let file = |text: &str| json!({"name": "Home.csv", "data": base64::engine::general_purpose::STANDARD.encode(text)});
            t.act("file", file("48.8584, 2.2945")).await;
            assert_eq!(t.ended().await["result"], "Location set to Home.");
            t.act("file", file("0,0\n0,0.0001")).await;
            assert_eq!(t.ended().await["result"].as_str().map(|r| r.starts_with("Route started: ")), Some(true));
        });
    }

    #[test]
    #[cfg_attr(not(feature = "ish"), ignore = "rootshell's sockets wait for each other on this one thread")]
    fn a_planned_route() {
        let _home = state::test_home();
        let route = Web::new(|a| (200, vec![], if a.path == "/route" {
            json!({"trip": {"legs": [{"shape": planner::tests::encoded(&FAST), "maneuvers": [
                {"time": 1, "length": 0.0003, "begin_shape_index": 0, "end_shape_index": 2, "street_names": ["Via Roma"]}]}]}})
        } else { json!({"features": [{"geometry": {"coordinates": [2, 2]}, "properties": {"name": "Looked up"}}]}) }.to_string().into_bytes()));
        planner::tests::fake(&route.url, Duration::ZERO);
        maps::tests::fake(&route.url, 1 << 20);
        let asked = || route.asked.lock().unwrap().iter().filter(|a| a.path == "/route").map(|a| {
            let r: Json = serde_json::from_slice(&a.body).unwrap();
            (r["costing"].as_str().unwrap().to_string(), r["locations"].as_array().unwrap().iter().map(|l| l["lat"].as_f64().unwrap()).collect::<Vec<_>>())
        }).collect::<Vec<_>>();
        rt::block_on(async {
            let t = Test::new();
            t.load(1.0).unwrap();
            t.act("find", json!({})).await;
            assert_eq!(t.ended().await["error"], "Add two stops to plan a route.");
            t.act("stop_add", json!({"at": [1, 1], "name": "One"})).await;
            t.act("find", json!({})).await;
            assert_eq!(t.ended().await["error"], "Add one more stop to plan a route.");
            t.act("stop_add", json!({"at": [2, 2]})).await;
            t.until("the stop's name", || t.shown()["stops"][1]["name"] == "Looked up").await;
            t.act("stop_add", json!({"at": [3, 3], "name": "Three"})).await;
            let id = |n: usize| t.shown()["stops"][n]["id"].clone();
            t.act("stop_move", json!({"id": id(2), "up": true})).await;
            t.act("stop_move", json!({"id": id(0), "up": true})).await;     // it's the first
            t.act("stop_remove", json!({"id": id(2)})).await;
            assert_eq!(t.shown()["stops"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["One", "Three"]);
            t.act("choose", json!({"mode": "walk"})).await;
            t.act("find", json!({})).await;
            assert_eq!(t.ended().await["error"], "");
            assert_eq!(asked(), [("pedestrian".to_string(), vec![1.0, 3.0])]);
            let s = t.shown();
            assert!(s["route"].is_null() && s["planned"]["mode"] == "walk" && s["planned"]["start"].is_null() && s["planned"]["mapped"].is_null());
            // From where the iPhone is told it is.
            t.set(PARIS).await;
            assert!(t.shown()["planned"].is_null());
            t.act("find", json!({})).await;
            t.ended().await;
            assert_eq!((asked()[1].1.clone(), t.shown()["planned"]["start"].clone()), (vec![PARIS.0, 1.0, 3.0], json!([PARIS.0, PARIS.1])));
            t.act("choose", json!({"from_here": false})).await;
            assert!(t.shown()["planned"].is_null());
            t.act("find", json!({})).await;
            // The stops changed meanwhile.
            pause(1).await;
            t.act("stop_add", json!({"at": [4, 4], "name": "Four"})).await;
            assert!(t.ended().await["result"].as_str().unwrap().contains("stops changed"));
            t.act("find", json!({})).await;
            t.ended().await;
            t.play().await;
            let p = t.shown()["playing"].clone();
            assert_eq!((p["planned"].clone(), p["road"]["name"].as_str(), p["road"]["limit"].clone()), (json!(true), Some("Via Roma"), Json::Null));
            assert!(t.act("stops_clear", json!({})).await["message"].as_str().unwrap().contains("playing"));
            t.act("stop", json!({})).await;
            assert!(!t.shown()["planned"].is_null());
            t.act("stops_clear", json!({})).await;
            assert!(t.shown()["stops"] == json!([]) && t.shown()["planned"].is_null());
            // A command's: planned and played.
            t.act("travel", json!({"at": [3, 3], "name": "There", "mode": "cycle"})).await;
            let ended = t.ended().await;
            assert!(ended["result"].as_str().unwrap().starts_with("Route started: "), "{ended}");
            assert_eq!(asked().last().unwrap().0, "bicycle");
            assert!(!t.shown()["playing"].is_null());
            t.act("reset", json!({})).await;
            t.act("travel", json!({"at": [3, 3]})).await;
            assert!(t.ended().await["error"].as_str().unwrap().starts_with("Set a location first"));
        });
        planner::tests::fake("", Duration::ZERO);
        maps::tests::fake("", 0);
    }
}
