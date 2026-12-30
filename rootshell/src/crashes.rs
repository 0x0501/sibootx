//! Settings › Crash logs: the crash reports iOS keeps (Settings › Privacy &
//! Security › Analytics Data) of the app siboot X runs in and of the apps it
//! installs, read through the tunnel. siboot reads them for its Report a
//! problem (report.py); siboot X shows what each one says in a few lines
//! (`brief`), which fit in a GitHub issue, and saves the whole one as a file.
//! Nothing is removed from the iPhone.

use serde_json::Value as Json;
use std::collections::{BTreeMap, HashSet};

/// The processes whose reports are read, and the app each belongs to:
/// LiveProcess is LiveContainer's multitasking extension, MadeiraJITHelper
/// Madeira's JIT extension.
const PROCESSES: [(&str, &str); 9] = [
    ("iLoaderX", "iLoader X"), ("SideInstaller", "SideInstaller"), ("SideStore", "SideStore"), ("AltStore", "AltStore"),
    ("LiveContainer", "LiveContainer"), ("LiveProcess", "LiveContainer"), ("Madeira", "Madeira"),
    ("MadeiraJITHelper", "Madeira"), ("iSH", "iSH")];
pub const DAYS: i64 = 30;
const PER_APP: usize = 3;
/// Of one report.
pub const MOST: usize = 4 << 20;
/// Of the thread that crashed.
const FRAMES: usize = 12;

/// A report as siboot X keeps it.
#[derive(Clone, Debug)]
#[cfg_attr(test, derive(Default))]
pub struct Report {
    pub name: String,
    pub app: String,
    pub date: i64,
    pub text: String,
    pub brief: String,
}

impl Report {
    pub fn why(&self) -> &str {
        self.brief.lines().next().unwrap_or("")
    }

    /// "2026-10-17 10:10", as its name has it.
    pub fn when(&self) -> String {
        parse_name(&self.name).map(|(_, t)| format!("{}-{}-{} {}:{}", &t[..4], &t[4..6], &t[6..8], &t[8..10], &t[10..12])).unwrap_or_default()
    }
}

/// `SideStore-2026-10-17-101010.ips`: (SideStore, 20261017101010).
fn parse_name(name: &str) -> Option<(&str, String)> {
    let base = name.strip_suffix(".synced").unwrap_or(name).strip_suffix(".ips")?;
    let base = match base.rsplit_once('.') {
        Some((b, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => base,
    };
    let at = base.len().checked_sub(18).filter(|at| *at > 0 && base.is_char_boundary(*at))?;
    let (process, when) = base.split_at(at);
    let ok = when.bytes().enumerate().all(|(i, c)| if [0, 5, 8, 11].contains(&i) { c == b'-' } else { c.is_ascii_digit() });
    ok.then(|| (process, when.chars().filter(char::is_ascii_digit).collect()))
}

/// The report's app, and when: its name has the iPhone's local time.
pub fn parse(name: &str, installed: &[String]) -> Option<(String, i64)> {
    let (process, when) = parse_name(name)?;
    let same = |a: &str| a.replace(' ', "").to_lowercase();
    let app = PROCESSES.iter().find(|(p, _)| *p == process).map(|(_, a)| a.to_string())
        .or_else(|| installed.iter().find(|n| same(n) == same(process)).cloned())?;
    let n = |r: std::ops::Range<usize>| when[r].parse::<u32>().ok();
    let (year, month, day) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (hour, minute, second) = (n(8..10)?, n(10..12)?, n(12..14)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Compared with each other and with now; iSH doesn't know the iPhone's time zone, and `when` shows it as it is.
    Some((app, crate::der::days_from_civil(year.into(), month, day) * 86400 + i64::from(hour * 3600 + minute * 60 + second)))
}

/// The paths of each app's newest reports, the newest first.
pub fn pick(paths: &[String], installed: &[String], now: i64) -> Vec<String> {
    let (mut found, mut seen) = (BTreeMap::<String, Vec<(i64, &String)>>::new(), HashSet::new());
    for path in paths {
        let name = path.rsplit('/').next().unwrap_or("");
        if let Some((app, at)) = parse(name, installed).filter(|(_, at)| *at >= now - DAYS * 86400) {
            if seen.insert(name) {
                found.entry(app).or_default().push((at, path));
            }
        }
    }
    let mut newest: Vec<(i64, &String)> = found.into_values().flat_map(|mut l| {
        l.sort_by(|a, b| b.cmp(a));
        l.truncate(PER_APP);
        l
    }).collect();
    newest.sort_by(|a, b| b.cmp(a));
    newest.into_iter().map(|(_, p)| p.clone()).collect()
}

/// Without the device's stable keys and what no log line shows, still the
/// JSON it was (it symbolicates).
pub fn kept(path: &str, data: &[u8], installed: &[String]) -> Option<Report> {
    let name = path.rsplit('/').next().unwrap_or("").to_string();
    let (app, date) = parse(&name, installed)?;
    static STABLE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let stable = STABLE.get_or_init(|| regex_lite::Regex::new(
        r#""(crashReporterKey|deviceIdentifierForVendor|sleepWakeUUID|bootSessionUUID)"\s*:\s*"[^"]*""#).unwrap());
    let text = String::from_utf8_lossy(data);
    let text = stable.replace_all(&text, r#""$1":"[hidden]""#);
    let text = text.split('\n').map(crate::log::scrub).collect::<Vec<_>>().join("\n");
    let brief = brief(&text);
    Some(Report { name, app, date, text, brief })
}

/// A value in words: nothing for what isn't there.
fn word(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn line(words: &[String], between: &str) -> String {
    words.iter().filter(|w| !w.is_empty()).map(String::as_str).collect::<Vec<_>>().join(between)
}

fn list(v: &Json) -> &[Json] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn frames(of: &Json, images: &[Json]) -> Vec<String> {
    list(of).iter().take(FRAMES).enumerate().map(|(n, f)| {
        let image = f["imageIndex"].as_u64().and_then(|i| images.get(i as usize)).map(|i| word(&i["name"])).filter(|i| !i.is_empty());
        let at = |k: &str, none: &str| if f[k].is_null() { none.to_string() } else { word(&f[k]) };
        let symbol = word(&f["symbol"]);
        let place = if symbol.is_empty() { format!("+ {}", at("imageOffset", "?")) } else { format!("{symbol} + {}", at("symbolLocation", "0")) };
        format!("{n:2}  {}  {place}", image.as_deref().unwrap_or("?"))
    }).collect()
}

/// What a report says, in a few lines: why the app ended first, then its
/// version and iOS, what it said itself, and the frames of the thread that
/// crashed. A report that isn't in the form iOS 15 and later write gives its
/// first lines.
pub fn brief(text: &str) -> String {
    let (head, body) = text.split_once('\n').unwrap_or((text, ""));
    let (Ok(head), Ok(body)) = (serde_json::from_str::<Json>(head), serde_json::from_str::<Json>(body)) else {
        let first: Vec<String> = text.lines().take(FRAMES).filter(|l| !l.trim().is_empty()).map(|l| l.chars().take(200).collect()).collect();
        return if first.is_empty() { "an empty report".into() } else { first.join("\n") };
    };
    let (said, ended) = (&body["exception"], &body["termination"]);
    let signal = word(&said["signal"]);
    let mut first = line(&[word(&said["type"]), if signal.is_empty() { signal } else { format!("({signal})") }, word(&said["subtype"])], " ");
    let indicator = word(&ended["indicator"]);
    if first.is_empty() {
        first = line(&[word(&ended["namespace"]), if indicator.is_empty() { word(&ended["code"]) } else { indicator.clone() }], " ");
    }
    let or = |a: String, b: &Json| if a.is_empty() { word(b) } else { a };
    let mut out = vec![if first.is_empty() { "ended by iOS".to_string() } else { first.clone() }];
    let named = line(&[or(word(&body["procName"]), &head["app_name"]),
                       or(word(&body["bundleInfo"]["CFBundleShortVersionString"]), &head["app_version"])], " ");
    out.push(line(&[named, or(word(&head["os_version"]), &body["osVersion"]["train"]), word(&body["modelCode"])], " · "));
    if !first.is_empty() && !indicator.is_empty() && !first.contains(&indicator) {
        out.push(format!("Ended: {} {indicator}", word(&ended["namespace"])));
    }
    let told = |l: &Json| -> Vec<String> { list(l).iter().take(2).map(|m| word(m).chars().take(300).collect()).collect() };
    out.extend(told(&ended["details"]));
    for messages in body["asi"].as_object().into_iter().flat_map(|m| m.values()) {
        out.extend(told(messages));
    }
    let images = list(&body["usedImages"]);
    if !list(&body["lastExceptionBacktrace"]).is_empty() {
        out.push("Exception:".into());
        out.extend(frames(&body["lastExceptionBacktrace"], images));
    }
    if let Some((at, t)) = body["faultingThread"].as_u64().and_then(|at| Some((at, list(&body["threads"]).get(at as usize)?))) {
        let name = or(word(&t["name"]), &t["queue"]);
        out.push(format!("Thread {at}{}:", if name.is_empty() { String::new() } else { format!(" ({name})") }));
        out.extend(frames(&t["frames"], images));
    }
    out.retain(|l| !l.is_empty());
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86400;

    /// A report as iOS writes them: a line of JSON, then the rest.
    pub fn ips(more: Json) -> Vec<u8> {
        let head = serde_json::json!({"app_name": "SideStore", "app_version": "0.6.2", "os_version": "iPhone OS 26.3 (23D127)"});
        let mut body = serde_json::json!({"procName": "SideStore", "modelCode": "iPhone17,3", "crashReporterKey": "abc123",
            "exception": {"type": "EXC_CRASH", "signal": "SIGABRT"}, "termination": {"namespace": "SIGNAL", "indicator": "Abort trap: 6"},
            "asi": {"libsystem_c.dylib": ["abort() called for me@example.com"]}, "faultingThread": 1,
            "usedImages": [{"name": "SideStore"}, {"name": "libsystem_kernel.dylib"}],
            "lastExceptionBacktrace": [{"imageIndex": 0, "imageOffset": 77}],
            "threads": [{"frames": []}, {"queue": "main", "frames": [
                {"imageIndex": 1, "imageOffset": 40, "symbol": "__pthread_kill", "symbolLocation": 8}, {"imageIndex": 9, "imageOffset": 5}]}]});
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        format!("{head}\n{body:#}").into_bytes()
    }

    #[test]
    fn which_are_read() {
        let now = crate::der::days_from_civil(2026, 10, 20) * DAY;
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let paths = list(&["SideStore-2026-10-19-101010.ips", "SideStore-2026-10-19-101009.ips", "SideStore-2026-10-19-101008.000.ips",
            "SideStore-2026-10-19-101007.ips", "Retired/SideStore-2026-10-19-101010.ips", "SideStore-2026-09-10-101010.ips",
            "Safari-2026-10-19-101010.ips", "junk.ips", "Retired/LiveProcess-2026-10-18-101010.ips", "iSH-2026-10-17-101010.ips.synced",
            "MyEmu-2026-10-15-101010.ips", "SideStore-2026-99-99-999999.ips", "é-2026-10-19-101010.ips"]);
        let picked = pick(&paths, &list(&["My Emu"]), now);
        assert_eq!(picked, [&paths[..3], &paths[8..11]].concat());
        assert_eq!(parse("SideStore-1970-01-02-000001.ips", &[]), Some(("SideStore".into(), DAY + 1)));
    }

    #[test]
    fn what_one_says() {
        let c = kept("/x/SideStore-2026-10-19-101010.ips", &ips(serde_json::json!({})), &[]).unwrap();
        assert_eq!((c.why(), c.when().as_str(), c.app.as_str()), ("EXC_CRASH (SIGABRT)", "2026-10-19 10:10", "SideStore"));
        assert_eq!(c.brief.lines().collect::<Vec<_>>(), ["EXC_CRASH (SIGABRT)", "SideStore 0.6.2 · iPhone OS 26.3 (23D127) · iPhone17,3",
            "Ended: SIGNAL Abort trap: 6", "abort() called for m***@example.com", "Exception:", " 0  SideStore  + 77", "Thread 1 (main):",
            " 0  libsystem_kernel.dylib  __pthread_kill + 8", " 1  ?  + 5"]);
        assert!(!c.text.contains("abc123"));
        let body: Json = serde_json::from_str(c.text.split_once('\n').unwrap().1).unwrap();
        assert_eq!(body["crashReporterKey"], "[hidden]");
    }

    #[test]
    fn one_in_another_form() {
        let odd = ips(serde_json::json!({"threads": [null], "faultingThread": 0, "usedImages": null, "exception": "x", "termination": null, "asi": [1]}));
        for data in [&b"Incident Identifier: 1\n\nHardware Model: iPhone\n"[..], b"", b"{}\n[]", b"{}\n{\"threads\": 5, \"faultingThread\": 0}",
                     b"\xff\xfe{", &odd] {
            assert!(!kept("Madeira-2026-10-19-101010.ips", data, &[]).unwrap().brief.is_empty());
        }
    }
}
