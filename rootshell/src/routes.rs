//! Routes for Tools › Location: the way in a file, how long it is, and where
//! along it the iPhone should be at any moment.
//!
//! SideInstaller's (LocationView.swift): a GPX, KML or GeoJSON file, other
//! JSON with latitudes and longitudes, or CSV or plain text with a
//! coordinate on each line, the formats StikDebug imports. What's in a file
//! decides how it's read, not its name. Its path wins (a GPX track, then its
//! route; a KML or GeoJSON line), then its single places, so that the points
//! of interest a track often carries don't end up in the way.

use regex_lite::Regex;
use serde_json::Value as Json;
use std::sync::OnceLock;

/// (latitude, longitude).
pub type Point = (f64, f64);

pub const WALK: &str = "walk";
pub const CYCLE: &str = "cycle";
pub const DRIVE: &str = "drive";
pub const RECORDED: &str = "recorded";
/// m/s: walking pace (5 km/h), a bicycle's (20), and StikDebug's for a route (48).
pub const PACES: [(&str, f64); 3] = [(WALK, 1.4), (CYCLE, 5.5), (DRIVE, 13.4)];
/// m, its mean radius.
const EARTH: f64 = 6371008.8;

pub fn pace_of(speed: &str) -> f64 {
    PACES.iter().find(|(name, _)| *name == speed).unwrap_or(&PACES[0]).1
}

pub fn valid(latitude: f64, longitude: f64) -> bool {
    (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude)
}

pub fn shown(p: Point) -> String {
    format!("{:.5}, {:.5}", p.0, p.1)
}

/// How long a way is, for a command's answer: "12.4 km, about 9 min".
pub fn in_words(meters: f64, seconds: f64) -> String {
    let minutes = ((seconds / 60.0).round() as u64).max(1);
    let far = if meters < 1000.0 { format!("{} m", meters as u64) }
        else if meters < 1e5 { format!("{:.1} km", meters / 1000.0) }
        else { format!("{} km", (meters / 1000.0) as u64) };
    let time = if minutes < 60 { format!("{minutes} min") }
        else if minutes % 60 != 0 { format!("{} h {:02} min", minutes / 60, minutes % 60) }
        else { format!("{} h", minutes / 60) };
    format!("{far}, about {time}")
}

/// Meters from `a` to `b`.
pub fn distance(a: Point, b: Point) -> f64 {
    let (la, lb) = (a.0.to_radians(), b.0.to_radians());
    let h = ((lb - la) / 2.0).sin().powi(2) + la.cos() * lb.cos() * ((b.1 - a.1).to_radians() / 2.0).sin().powi(2);
    2.0 * EARTH * h.sqrt().min(1.0).asin()
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a pattern of ours"))
}

/// The place typed or pasted as "45.4642, 9.19", or as Apple's Maps copies
/// it ("45.46420° N, 9.19000° E"), or None. With decimal commas too, as
/// Shortcuts writes a number in half of Europe: "45,4642 9,19".
pub fn coordinate(text: &str) -> Option<Point> {
    static COMMAS: OnceLock<Regex> = OnceLock::new();
    static TYPED: OnceLock<Regex> = OnceLock::new();
    let commas = regex(&COMMAS, r"^([-+]?\d{1,3}),(\d+)(?:\s*;\s*|,?\s+)([-+]?\d{1,3}),(\d+)$");
    let typed = regex(&TYPED, r"^(?i)\(?\s*([-+]?\d{1,3}(?:\.\d+)?)\s*°?\s*([NS]?)\s*[,;\s]\s*([-+]?\d{1,3}(?:\.\d+)?)\s*°?\s*([EW]?)\s*\)?$");
    let text = commas.replace(text.trim(), "$1.$2 $3.$4").into_owned();
    let m = typed.captures(&text)?;
    let sign = |i: usize, negative: &str| if m[i].eq_ignore_ascii_case(negative) { -1.0 } else { 1.0 };
    place(number(&m[1]) * sign(2, "S"), number(&m[3]) * sign(4, "W"))
}

// --------------------------------------------------------------------- files

fn place(latitude: f64, longitude: f64) -> Option<Point> {
    valid(latitude, longitude).then_some((latitude, longitude))
}

/// Latitude first, or the other way round when that isn't a place and the
/// other is.
fn either(first: f64, second: f64) -> Option<Point> {
    place(first, second).or_else(|| place(second, first))
}

/// Not a number (which no place has) when it isn't one.
fn number(text: &str) -> f64 {
    text.trim().parse().unwrap_or(f64::NAN)
}

/// Days from 1970 to a date of the Gregorian calendar (Howard Hinnant's).
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// A GPX or KML time in seconds, or None.
fn time(text: &str) -> Option<f64> {
    static TIME: OnceLock<Regex> = OnceLock::new();
    let m = regex(&TIME, r"^(\d{4})-(\d\d)-(\d\d)[Tt ](\d\d):(\d\d):(\d\d)(?:[.,](\d+))?\s*(?:[Zz]|([-+])(\d\d):?(\d\d))?$")
        .captures(text.trim())?;
    let n = |i: usize| m.get(i).and_then(|v| v.as_str().parse::<i64>().ok()).unwrap_or(0);
    if !(1..=12).contains(&n(2)) || !(1..=31).contains(&n(3)) {
        return None;
    }
    let mut at = days(n(1), n(2), n(3)) * 86400 + n(4) * 3600 + n(5) * 60 + n(6);
    if let Some(sign) = m.get(8) {
        let off = n(9) * 3600 + n(10) * 60;
        at += if sign.as_str() == "-" { off } else { -off };
    }
    let part = m.get(7).map_or(0.0, |p| number(&format!("0.{}", p.as_str())));
    Some(at as f64 + part)
}

/// A point, and when it was recorded.
type Found = Vec<(Point, Option<f64>)>;

/// A GPX or KML file's points, or None when it isn't well-formed.
///
/// GPX: `trkpt`, `rtept` and `wpt`, each with its `<time>`. KML: the
/// `coordinates` of a `LineString` or `LinearRing` (the path) and of a
/// `Point` (a place), and a `gx:Track`'s `gx:coord`s, timed by its `when`s,
/// which it lists separately in the same order.
fn from_xml(text: &str) -> Option<Found> {
    use quick_xml::events::Event;
    #[derive(Default)]
    struct Reading {
        /// Tracks, routes, places.
        found: [Found; 3],
        point: Option<(Point, Option<f64>)>,
        text: Option<String>,
        geometry: Option<String>,
        track: Option<(Vec<Option<f64>>, Vec<Point>)>,
    }
    fn kind(name: &str) -> Option<usize> {
        ["trkpt", "rtept", "wpt"].iter().position(|n| *n == name)
    }
    impl Reading {
        fn start(&mut self, name: &str, e: &quick_xml::events::BytesStart) -> Option<()> {
            if kind(name).is_some() {
                let (mut lat, mut lon) = (f64::NAN, f64::NAN);
                for a in e.attributes() {
                    let a = a.ok()?;
                    match a.key.as_ref() { "lat" => lat = number(&a.value), "lon" => lon = number(&a.value), _ => {} }
                }
                self.point = place(lat, lon).map(|p| (p, None));
            } else if name == "track" {
                self.track = Some(Default::default());
            } else if matches!(name, "point" | "linestring" | "linearring") {
                self.geometry = Some(name.into());
            } else if (name == "time" && self.point.is_some()) || (name == "coordinates" && self.geometry.is_some())
                || (matches!(name, "when" | "coord") && self.track.is_some()) {
                self.text = Some(String::new());
            }
            Some(())
        }

        fn end(&mut self, name: &str) {
            match name {
                "time" => if let (Some(t), Some(p)) = (self.text.take(), self.point.as_mut()) { p.1 = time(&t); },
                "coordinates" => if let (Some(t), Some(g)) = (self.text.take(), self.geometry.as_ref()) {
                    // `longitude,latitude[,altitude]`, a space between places.
                    let into = &mut self.found[if g == "point" { 2 } else { 0 }];
                    into.extend(t.split_whitespace().filter_map(|one| reversed(one.split(','))).map(|p| (p, None)));
                },
                "point" | "linestring" | "linearring" => self.geometry = None,
                "when" => if let Some(track) = self.track.as_mut() { track.0.push(time(&self.text.take().unwrap_or_default())); },
                "coord" => if let Some(track) = self.track.as_mut() {
                    track.1.extend(reversed(self.text.take().unwrap_or_default().split_whitespace()));
                },
                "track" => if let Some((times, places)) = self.track.take() {
                    let timed = times.len() == places.len();    // the times only fit when there's one for each
                    self.found[0].extend(places.into_iter().enumerate().map(|(i, p)| (p, if timed { times[i] } else { None })));
                },
                _ => if let (Some(i), Some(p)) = (kind(name), self.point.take()) { self.found[i].push(p); },
            }
        }
    }
    fn reversed<'a>(mut values: impl Iterator<Item = &'a str>) -> Option<Point> {
        let (longitude, latitude) = (number(values.next()?), number(values.next()?));
        place(latitude, longitude)
    }
    fn local(name: &str) -> String {
        name.rsplit(':').next().unwrap_or("").to_lowercase()
    }
    let mut reader = quick_xml::Reader::from_str(text);
    let (mut r, mut depth, mut any) = (Reading::default(), 0usize, false);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => { depth += 1; any = true; r.start(&local(e.name().as_ref()), &e)?; }
            Event::Empty(e) => { any = true; let name = local(e.name().as_ref()); r.start(&name, &e)?; r.end(&name); }
            Event::End(e) => { depth = depth.checked_sub(1)?; r.end(&local(e.name().as_ref())); }
            Event::Text(t) => if let Some(into) = r.text.as_mut() { into.push_str(t.as_ref()); },
            Event::CData(t) => if let Some(into) = r.text.as_mut() { into.push_str(t.as_ref()); },
            // A route needs no entities, and a file that nests them could take all of the iPhone's memory.
            Event::DocType(t) => if t.contains("<!ENTITY") { return None },
            Event::Eof => break,
            _ => {}
        }
    }
    (any && depth == 0).then(|| r.found.into_iter().find(|f| !f.is_empty()).unwrap_or_default())
}

fn json_number(v: Option<&Json>) -> f64 {
    match v {
        Some(Json::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Json::String(s)) => number(s),
        _ => f64::NAN,
    }
}

/// GeoJSON, whose places are [longitude, latitude], or any other JSON whose
/// objects have latitude and longitude keys, or whose pairs are [latitude,
/// longitude]. GeoJSON's lines and outer rings are the path, its points the
/// places; anything else is the path, in the order it's listed.
fn from_json(whole: &Json) -> Found {
    fn rows(v: Option<&Json>) -> &[Json] {
        v.and_then(Json::as_array).map_or(&[], Vec::as_slice)
    }
    fn position(v: &Json) -> Option<Point> {
        let v = v.as_array().filter(|v| v.len() > 1)?;
        place(json_number(v.get(1)), json_number(v.first()))
    }
    fn positions(v: Option<&Json>) -> impl Iterator<Item = Point> + '_ {
        rows(v).iter().filter_map(position)
    }
    fn collect(o: &Json, path: &mut Vec<Point>, places: &mut Vec<Point>) {
        match o {
            Json::Object(map) => {
                let at = map.get("coordinates");
                match map.get("type").and_then(Json::as_str).unwrap_or("").to_lowercase().as_str() {
                    "featurecollection" => rows(map.get("features")).iter().for_each(|f| collect(f, path, places)),
                    "geometrycollection" => rows(map.get("geometries")).iter().for_each(|f| collect(f, path, places)),
                    "feature" => if let Some(g) = map.get("geometry") { collect(g, path, places) },
                    "point" => places.extend(at.and_then(position)),
                    "multipoint" => places.extend(positions(at)),
                    "linestring" => path.extend(positions(at)),
                    "multilinestring" => rows(at).iter().for_each(|line| path.extend(positions(Some(line)))),
                    "polygon" => path.extend(positions(rows(at).first())),
                    "multipolygon" => rows(at).iter().for_each(|p| path.extend(positions(rows(Some(p)).first()))),
                    _ => {
                        let keyed = |names: &[&str]| names.iter().map(|n| {
                            json_number(map.iter().find(|(k, _)| k.to_lowercase() == *n).map(|(_, v)| v))
                        }).find(|n| !n.is_nan());
                        match (keyed(&["latitude", "lat"]), keyed(&["longitude", "lon", "lng", "long"])) {
                            (Some(latitude), Some(longitude)) => path.extend(place(latitude, longitude)),
                            _ => map.values().for_each(|v| collect(v, path, places)),       // a wrapper
                        }
                    }
                }
            }
            Json::Array(list) => {
                let (a, b) = (json_number(list.first()), json_number(list.get(1)));
                if a.is_nan() || b.is_nan() {
                    list.iter().for_each(|one| collect(one, path, places));
                } else {
                    path.extend(either(a, b));
                }
            }
            _ => {}
        }
    }
    let (mut path, mut places) = (Vec::new(), Vec::new());
    collect(whole, &mut path, &mut places);
    (if path.is_empty() { places } else { path }).into_iter().map(|p| (p, None)).collect()
}

/// One place a line: from the columns a first line names, or else the first
/// two numbers of the line, latitude first, as maps copy them. Between
/// semicolons or tabs a number may have a decimal comma, as spreadsheets
/// write it in half of Europe.
fn from_text(text: &str) -> Found {
    static NUMBERS: OnceLock<Regex> = OnceLock::new();
    static COMMA: OnceLock<Regex> = OnceLock::new();
    let numbers = regex(&NUMBERS, r"[-+]?(?:\d+(?:\.\d*)?|\.\d+)");
    let comma = regex(&COMMA, r"^([-+]?\d+),(\d+)$");
    let mut columns: Option<(usize, usize)> = None;
    let mut found = Vec::new();
    for line in text.lines() {
        let between = [';', '\t'].into_iter().find(|c| line.contains(*c)).unwrap_or(',');
        let mut fields: Vec<String> = line.split(between).map(|f| f.trim().trim_matches(['"', '\'']).to_string()).collect();
        if between != ',' {
            fields = fields.iter().map(|f| comma.replace(f, "$1.$2").into_owned()).collect();
        }
        if columns.is_none() {
            let named = |names: &[&str]| fields.iter().position(|f| names.contains(&f.to_lowercase().as_str()));
            if let (Some(a), Some(b)) = (named(&["lat", "latitude"]), named(&["lon", "lng", "long", "longitude"])) {
                columns = Some((a, b));
                continue;
            }
        }
        let first = |i: usize| fields.get(i).and_then(|f| numbers.find(f)).map(|m| number(m.as_str()));
        if let Some((Some(a), Some(b))) = columns.map(|(a, b)| (first(a), first(b))) {
            found.extend(place(a, b).map(|p| (p, None)));
            continue;
        }
        let line = fields.join(" ");
        let values: Vec<f64> = numbers.find_iter(&line).take(2).map(|m| number(m.as_str())).collect();
        if let [a, b] = values[..] {
            found.extend(either(a, b).map(|p| (p, None)));
        }
    }
    found
}

/// What `data` says, whatever it's written in: UTF-16 by its mark, UTF-8, or
/// else Windows' Western letters (its letters above Latin-1's don't matter here).
fn text_of(data: &[u8]) -> String {
    let wide = |of: fn([u8; 2]) -> u16| String::from_utf16_lossy(&data[2..].chunks_exact(2).map(|c| of([c[0], c[1]])).collect::<Vec<_>>());
    match data {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        _ => match std::str::from_utf8(data) {
            Ok(t) => t.trim_start_matches('\u{feff}').to_string(),
            Err(_) => data.iter().map(|b| *b as char).collect(),
        },
    }
}

/// The Route in a file.
pub fn read(data: &[u8], file_name: &str) -> Result<Route, String> {
    let text = text_of(data);
    let unreadable = || format!("siboot X couldn't read {file_name} as a route. Import a GPX, KML or GeoJSON file, or one with a \
                                 latitude and longitude on each line.");
    let found = match text.trim_start().chars().next() {
        Some('<') => from_xml(text.trim_start()).ok_or_else(unreadable)?,
        Some('{' | '[') => from_json(&serde_json::from_str(&text).map_err(|_| unreadable())?),
        _ => from_text(&text),
    };
    if found.is_empty() {
        return Err(format!("{file_name} has no track, route or places in it."));
    }
    let name = match file_name.rsplit_once('.') { Some((stem, _)) if !stem.is_empty() => stem, _ => file_name };
    let times: Option<Vec<f64>> = found.iter().map(|f| f.1).collect();
    Ok(Route::new(name, found.into_iter().map(|f| f.0).collect(), times))
}

// -------------------------------------------------------------------- routes

/// A way read from a file. `times`: when each point was recorded, in
/// seconds, if every one has a time and they never go backwards.
#[derive(Clone, Debug)]
pub struct Route {
    pub name: String,
    pub points: Vec<Point>,
    pub distance: f64,
    pub times: Option<Vec<f64>>,
}

impl Route {
    pub fn new(name: &str, points: Vec<Point>, times: Option<Vec<f64>>) -> Route {
        let times = times.filter(|t| t.last() > t.first() && t.windows(2).all(|w| w[0] <= w[1]));
        Route { name: name.into(), distance: points.windows(2).map(|w| distance(w[0], w[1])).sum(), points, times }
    }

    /// One spot rather than a way: the page moves the map there.
    pub fn single(&self) -> bool {
        self.distance == 0.0
    }

    pub fn speeds(&self) -> Vec<&'static str> {
        self.times.iter().map(|_| RECORDED).chain(PACES.iter().map(|p| p.0)).collect()
    }

    pub fn timeline(&self, speed: &str) -> Timeline {
        match &self.times {
            Some(t) if speed == RECORDED => Timeline::new(self.points.clone(), t.iter().map(|at| at - t[0]).collect()),
            _ => Timeline::paced(self.points.clone(), &vec![pace_of(speed); self.points.len().saturating_sub(1)]),
        }
    }

    /// How long it takes at `speed`, without a timeline.
    pub fn duration(&self, speed: &str) -> f64 {
        match &self.times {
            Some(t) if speed == RECORDED => t[t.len() - 1] - t[0],
            _ => self.distance / pace_of(speed),
        }
    }
}

/// When a way's points are reached, in seconds from its start. Each send
/// asks where the iPhone should be at the time that has really passed, so it
/// doesn't fall behind by what sending takes.
#[derive(Clone, Debug)]
pub struct Timeline {
    pub points: Vec<Point>,
    pub offsets: Vec<f64>,
    pub duration: f64,
}

impl Timeline {
    pub fn new(points: Vec<Point>, offsets: Vec<f64>) -> Timeline {
        let duration = offsets.last().copied().unwrap_or(0.0);
        Timeline { points, offsets, duration }
    }

    /// `speeds`: m/s from each point to the next.
    pub fn paced(points: Vec<Point>, speeds: &[f64]) -> Timeline {
        let (mut offsets, mut at) = (vec![0.0], 0.0);
        for (w, speed) in points.windows(2).zip(speeds) {
            at += distance(w[0], w[1]) / speed.max(0.1);
            offsets.push(at);
        }
        Timeline::new(points, offsets)
    }

    /// The first point reached after `elapsed`, at least the second.
    fn after(&self, elapsed: f64) -> usize {
        self.offsets.partition_point(|o| *o <= elapsed).min(self.offsets.len() - 1).max(1)
    }

    /// From which point to the next the way is on.
    pub fn segment(&self, elapsed: f64) -> usize {
        self.after(elapsed) - 1
    }

    pub fn at(&self, elapsed: f64) -> Point {
        if elapsed <= 0.0 || self.points.len() == 1 {
            return self.points[0];
        }
        if elapsed >= self.duration {
            return self.points[self.points.len() - 1];
        }
        let i = self.after(elapsed);
        let ((a, b), (c, d)) = (self.points[i - 1], self.points[i]);
        let span = self.offsets[i] - self.offsets[i - 1];
        let part = if span > 0.0 { (elapsed - self.offsets[i - 1]) / span } else { 1.0 };
        (a + (c - a) * part, b + (d - b) * part)
    }
}

/// The way with no more points than a map needs to show it (Douglas and
/// Peucker's way of picking them): those that stray the most from the
/// straight line between the ones kept.
pub fn drawn(points: &[Point], most: usize) -> Vec<Point> {
    if points.len() <= most {
        return points.to_vec();
    }
    // Flat enough for a drawing: a degree of longitude is as short as at the way's middle.
    let narrow = (points.iter().map(|p| p.0).sum::<f64>() / points.len() as f64).to_radians().cos();
    let step = (points.len() / 20000).max(1);       // a day recorded every second has 86,400
    let mut kept: Vec<Point> = points.iter().step_by(step).copied().collect();
    if (points.len() - 1) % step != 0 {
        kept.push(points[points.len() - 1]);
    }
    let flat: Vec<Point> = kept.iter().map(|p| (p.0, p.1 * narrow)).collect();
    let stray = |i: usize, first: usize, last: usize| {
        let ((ay, ax), (by, bx), (y, x)) = (flat[first], flat[last], flat[i]);
        let (dy, dx) = (by - ay, bx - ax);
        let long = dy * dy + dx * dx;
        let t = if long > 0.0 { (((y - ay) * dy + (x - ax) * dx) / long).clamp(0.0, 1.0) } else { 0.0 };
        (y - ay - t * dy).powi(2) + (x - ax - t * dx).powi(2)
    };
    // How far each point strays when it's the farthest between its neighbours: the farthest `most` stay.
    let end = flat.len() - 1;
    let mut weight = vec![0.0; flat.len()];
    weight[0] = f64::INFINITY;
    weight[end] = f64::INFINITY;
    let mut todo = vec![(0, end, f64::INFINITY)];
    while let Some((first, last, limit)) = todo.pop() {
        if last - first < 2 {
            continue;
        }
        crate::rt::check_in();
        let (mut far, mut at) = (-1.0, first + 1);
        for i in first + 1..last {
            let s = stray(i, first, last);
            if s >= far {
                (far, at) = (s, i);
            }
        }
        weight[at] = far.min(limit);        // never more than what it hangs on
        todo.push((first, at, weight[at]));
        todo.push((at, last, weight[at]));
    }
    let mut stays: Vec<usize> = (0..kept.len()).collect();
    stays.sort_by(|a, b| weight[*b].total_cmp(&weight[*a]));
    stays.truncate(most);
    stays.sort_unstable();
    stays.into_iter().filter(|i| weight[*i] > 1e-14).map(|i| kept[i]).collect()     // 1 cm off a straight line isn't seen
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const PARIS: Point = (48.8584, 2.2945);
    pub const LOUVRE: Point = (48.8606, 2.3376);
    pub const SYDNEY: Point = (-33.8568, 151.2153);

    fn read(text: impl AsRef<[u8]>) -> Route {
        super::read(text.as_ref(), "route").unwrap()
    }

    #[test]
    fn gpx() {
        let r = super::read(br#"<?xml version="1.0"?>
            <gpx version="1.1"><metadata><time>2026-01-01T00:00:00Z</time></metadata><wpt lat="1" lon="1"/>
              <trk><trkseg>
                <trkpt lat="48.85" lon="2.35"><time>2026-11-01T10:00:00Z</time></trkpt>
                <trkpt lat="98.85" lon="2.35"><time>2026-11-01T10:00:10Z</time></trkpt>
                <trkpt lat="48.86" lon="2.36"><time>2026-11-01T12:00:30.5+02:00</time></trkpt>
              </trkseg></trk>
            </gpx>"#, "Morning run.gpx").unwrap();
        assert_eq!((r.name.as_str(), r.points.as_slice()), ("Morning run", &[(48.85, 2.35), (48.86, 2.36)][..]));
        assert_eq!(r.speeds(), ["recorded", "walk", "cycle", "drive"]);
        assert_eq!((r.duration("recorded"), r.timeline("recorded").offsets), (30.5, vec![0.0, 30.5]));
        // Times that go backwards, or that one point lacks, aren't followed.
        for second in ["<time>2026-11-01T09:00:00Z</time>", "", "<time>soon</time>"] {
            let r = read(format!("<gpx><rte><rtept lat=\"1\" lon=\"1\"><time>2026-11-01T10:00:00Z</time></rtept>\
                                  <rtept lat=\"2\" lon=\"2\">{second}</rtept></rte></gpx>"));
            assert_eq!((r.points.clone(), r.speeds()), (vec![(1.0, 1.0), (2.0, 2.0)], vec!["walk", "cycle", "drive"]));
        }
    }

    #[test]
    fn kml() {
        let r = read(r#"<kml xmlns="http://www.opengis.net/kml/2.2"><Document>
              <Placemark><Point><coordinates>9.0,45.0,0</coordinates></Point></Placemark>
              <Placemark><LineString><coordinates>
                2.35,48.85,0 2.36,48.86,0
                2.37,48.87 nonsense
              </coordinates></LineString></Placemark>
            </Document></kml>"#);
        assert_eq!(r.points, [(48.85, 2.35), (48.86, 2.36), (48.87, 2.37)]);
        let r = read("<kml><Placemark><Point><coordinates>9.19,45.46,0</coordinates></Point></Placemark></kml>");
        assert_eq!((r.points.clone(), r.single()), (vec![(45.46, 9.19)], true));
        let r = read(r#"<kml xmlns:gx="http://www.google.com/kml/ext/2.2"><Placemark><gx:Track>
              <when>2026-11-01T10:00:00Z</when><when>2026-11-01T10:01:00Z</when>
              <gx:coord>2.35 48.85 0</gx:coord><gx:coord>2.36 48.86 0</gx:coord>
            </gx:Track></Placemark></kml>"#);
        assert_eq!((r.points.clone(), r.duration("recorded")), (vec![(48.85, 2.35), (48.86, 2.36)], 60.0));
    }

    #[test]
    fn json() {
        let r = read(r#"{"type": "FeatureCollection", "features": [
              {"type": "Feature", "geometry": {"type": "Point", "coordinates": [9.0, 45.0]}},
              {"type": "Feature", "geometry": {"type": "LineString",
                "coordinates": [[2.35, 48.85], [2.36, 48.86, 30]]}}
            ]}"#);
        assert_eq!(r.points, [(48.85, 2.35), (48.86, 2.36)]);
        assert_eq!(read(r#"{"type": "Point", "coordinates": [139.69, 35.68]}"#).points, [(35.68, 139.69)]);
        let r = read(r#"{"type": "MultiPolygon", "coordinates": [[[[1, 2], [3, 4]], [[9, 9], [8, 8]]], [[[5, 6]]]]}"#);
        assert_eq!(r.points, [(2.0, 1.0), (4.0, 3.0), (6.0, 5.0)]);
        let r = read(r#"[{"Lat": 48.85, "lng": "2.35"}, {"latitude": 48.86, "longitude": 2.36}, {"lat": true, "lon": 1}]"#);
        assert_eq!(r.points, [(48.85, 2.35), (48.86, 2.36)]);
        assert_eq!(read("[[48.85, 2.35], [139.69, 35.68]]").points, [(48.85, 2.35), (35.68, 139.69)]);
        assert_eq!(read(r#"{"data": {"way": [[1, 2], [3, 4]]}}"#).points, [(1.0, 2.0), (3.0, 4.0)]);
    }

    #[test]
    fn text() {
        assert_eq!(read("name,lon,lat\nTour Eiffel,2.2945,48.8584\nLouvre;2.3376;48.8606\n").points, [PARIS, LOUVRE]);
        assert_eq!(read("48.8584, 2.2945\n\n-33.8568 151.2153\nnot a coordinate\n").points, [PARIS, SYDNEY]);
        // An empty column, and a spreadsheet's decimal commas.
        assert_eq!(read("lat,name,lon\n48.8584,,2.2945\n48.8606,,2.3376").points, [PARIS, LOUVRE]);
        assert_eq!(read("lat;lon\n48,8584;2,2945\n48,8606;2,3376").points, [PARIS, LOUVRE]);
    }

    #[test]
    fn other_encodings() {
        let wide = |t: &str| [0xFF, 0xFE].into_iter().chain(t.encode_utf16().flat_map(u16::to_le_bytes)).collect::<Vec<u8>>();
        let latin = |t: &str| t.chars().map(|c| c as u8).collect::<Vec<u8>>();
        let text = "caffè,48.8584,2.2945\nmusée,48.8606,2.3376\n";
        for data in [format!("\u{feff}{text}").into_bytes(), wide(text), latin(text)] {
            assert_eq!(read(data).points, [PARIS, LOUVRE]);
        }
        let gpx = r#"<gpx><rte><rtept lat="1" lon="2"/><rtept lat="3" lon="4"/></rte></gpx>"#;
        for data in [format!("\u{feff}{gpx}").into_bytes(), wide(&format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{gpx}")),
                     latin(&format!("<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>{gpx}"))] {
            assert_eq!(read(data).points, [(1.0, 2.0), (3.0, 4.0)]);
        }
    }

    #[test]
    fn what_is_refused() {
        for text in ["<kml><Placemark>".to_string(), "{\"type\": ".into(), "[".repeat(100_000)] {
            assert!(super::read(text.as_bytes(), "bad.kml").unwrap_err().contains("couldn't read bad.kml as a route"));
        }
        for text in ["no numbers here", "<gpx/>", "{}", "", "[[1000, 2000]]"] {
            assert!(super::read(text.as_bytes(), "x").unwrap_err().contains("has no track"), "{text}");
        }
        // One that nests entities to fill the memory.
        let bomb = r#"<!DOCTYPE gpx [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;">]><gpx>&b;</gpx>"#;
        assert!(super::read(bomb.as_bytes(), "x").unwrap_err().contains("couldn't read"));
    }

    #[test]
    fn typed_coordinates() {
        for (text, place) in [("48.8584, 2.2945", Some(PARIS)), (" (48.8584,2.2945) ", Some(PARIS)), ("-33.8568 151.2153", Some(SYDNEY)),
                              ("48.85840° N, 2.29450° E", Some(PARIS)), ("33.8568° S, 151.2153° E", Some(SYDNEY)), ("0,0", Some((0.0, 0.0))),
                              ("48,8584 2,2945", Some(PARIS)), ("48,8584; 2,2945", Some(PARIS)),
                              ("Via Roma 1, 20", None), ("91, 2", None), ("48.8584", None), ("", None), ("10 20 30", None)] {
            assert_eq!(coordinate(text), place, "{text}");
        }
    }

    #[test]
    fn distances_and_words() {
        assert!((distance((0.0, 0.0), (0.0, 1.0)) - 111195.0).abs() < 1.0);
        assert!((distance(PARIS, SYDNEY) - 16960e3).abs() < 40e3);
        assert_eq!(distance(PARIS, PARIS), 0.0);
        for (m, s, words) in [(420.0, 10.0, "420 m, about 1 min"), (12400.0, 540.0, "12.4 km, about 9 min"),
                              (3e5, 7500.0, "300 km, about 2 h 05 min"), (3e5, 7200.0, "300 km, about 2 h")] {
            assert_eq!(in_words(m, s), words);
        }
    }

    #[test]
    fn where_a_route_is() {
        let t = Timeline::paced(vec![(0.0, 0.0), (0.0, 0.001), (0.0, 0.001), (0.0, 0.003)],
                                &[distance((0.0, 0.0), (0.0, 0.001)) / 10.0, 5.0, distance((0.0, 0.0), (0.0, 0.002)) / 20.0]);
        assert_eq!(t.offsets.iter().map(|o| o.round()).collect::<Vec<_>>(), [0.0, 10.0, 10.0, 30.0]);
        for (elapsed, east, segment) in [(-1.0, 0.0, 0), (0.0, 0.0, 0), (5.0, 0.0005, 0), (10.0001, 0.001, 2), (20.0, 0.002, 2),
                                         (30.0, 0.003, 2), (99.0, 0.003, 2)] {
            assert!((t.at(elapsed).1 - east).abs() < 1e-7, "{elapsed}");
            assert_eq!(t.segment(elapsed), segment, "{elapsed}");
        }
        let still = Timeline::new(vec![(1.0, 1.0), (1.0, 1.0)], vec![0.0, 0.0]);
        assert_eq!((still.at(0.0), still.at(5.0), still.duration), ((1.0, 1.0), (1.0, 1.0), 0.0));
    }

    #[test]
    fn a_long_way_is_drawn_with_few_points() {
        // A zigzag of 9 corners, recorded every few meters.
        let corners: Vec<Point> = (0..9).map(|i| (i as f64 * 0.01, (i % 2) as f64 * 0.01)).collect();
        let mut points = Vec::new();
        for w in corners.windows(2) {
            points.extend((0..500).map(|k| (w[0].0 + (w[1].0 - w[0].0) * k as f64 / 500.0, w[0].1 + (w[1].1 - w[0].1) * k as f64 / 500.0)));
        }
        points.push(corners[8]);
        let few = drawn(&points, 100);
        assert!(few.len() <= 100);
        assert!(corners.iter().all(|c| few.iter().any(|p| distance(*c, *p) < 1.0)));
        assert_eq!((few[0], few[few.len() - 1]), (points[0], points[points.len() - 1]));
        assert_eq!(drawn(&points[..80], 100), points[..80]);
        let wild: Vec<Point> = (0..86400u64).map(|i| (45.0 + (i * 7919 % 1000) as f64 / 1e4, 9.0 + (i * 104729 % 1000) as f64 / 1e4)).collect();
        assert_eq!(drawn(&wild, 1500).len(), 1500);
    }
}
