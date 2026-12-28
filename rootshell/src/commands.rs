//! The commands besides `refresh`, `openjit`, `install` and `expiry`
//! (main.rs), for the terminal: what iLoader X's Shortcuts actions do. As the
//! a-Shell build's commands.py.
//!
//! ```text
//! sibootx location               where the location is set
//! sibootx location PLACE | reset
//! sibootx places                 the saved places
//! sibootx places add NAME PLACE
//! sibootx places remove NAME
//! sibootx route FILE [SPEED]     moves along the way in a file
//! sibootx route [from PLACE] to PLACE [walk | cycle | drive]
//! sibootx route stop
//! sibootx pairing save [FOLDER] | import FILE | apps
//! sibootx devmode                shows Developer Mode in Settings
//! sibootx loopback               on or off
//! ```
//!
//! A PLACE is a saved place's name, coordinates as maps copy them, or
//! anything the map's search finds. Each command is done by the siboot X that
//! runs, or else here, without the page, as `refresh` is. An iPhone keeps a
//! location only while siboot X goes on telling it: with none running, the
//! command itself does, until `sibootx location reset` in another tab, or
//! Ctrl-C in its own.

use base64::Engine;
use serde_json::{json, Value as Json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::app::App;
use crate::rootshell::osc::say;
use crate::{follow_here, follow_there, location, logf, maps, net, one_line, routes, rt, web, Running, USAGE};

const OWN: &str = "This iPhone is using its own location.";
pub const KNOWN: [&str; 6] = ["location", "places", "route", "pairing", "devmode", "loopback"];

/// Why a command wasn't done.
enum Wrong {
    /// Not a command siboot X knows: its usage is shown.
    Usage,
    /// Why it can't be done, before any siboot X was asked.
    Refused(String),
}

type Done = Result<ExitCode, Wrong>;

fn refused<T>(why: String) -> Result<T, Wrong> {
    Err(Wrong::Refused(why))
}

/// The command's exit status. `there`: the siboot X that runs, if any.
pub async fn run(words: &[String], there: Option<Running>) -> ExitCode {
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let there = there.as_ref();
    let done = match words[0].as_str() {
        "location" => place_set(&args, there).await,
        "places" => places(&args, there).await,
        "route" => route(&args, there).await,
        "pairing" => pairing(&args, there).await,
        "devmode" => devmode(&args, there).await,
        "loopback" => loopback(&args, there).await,
        _ => Err(Wrong::Usage),
    };
    match done {
        Ok(code) => code,
        Err(Wrong::Usage) => {
            say(USAGE);
            ExitCode::from(2)
        }
        Err(Wrong::Refused(why)) => {
            say(&one_line(&why));
            ExitCode::from(1)
        }
    }
}

/// What's typed, from the folder it was typed in.
fn path(text: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    match text.strip_prefix("~/") {
        Some(rest) => Path::new(&home).join(rest),
        None if text == "~" => home.into(),
        None => std::env::current_dir().map(|d| d.join(text)).unwrap_or_else(|_| text.into()),
    }
}

/// The file a command names, its name in one word or, unquoted, in several,
/// and its bytes.
fn file(words: &[&str]) -> Result<(String, Vec<u8>), Wrong> {
    let path = path(&words.join(" "));
    if !path.is_file() {
        return refused(format!("There's no file {}.", path.display()));
    }
    match std::fs::read(&path) {
        Ok(data) => Ok((path.file_name().unwrap_or_default().to_string_lossy().into_owned(), data)),
        Err(e) => refused(format!("Can't read {}: {e}", path.display())),
    }
}

fn lower_first(text: &str) -> String {
    let mut c = text.chars();
    c.next().map(|f| f.to_lowercase().collect::<String>()).unwrap_or_default() + c.as_str()
}

/// What the running siboot X does at once.
async fn asked(there: &Running, request: Json, failing: &str, said: &str) -> Done {
    let reply = there.action(&request).await.unwrap_or_default();
    if reply["ok"] != json!(true) {
        let why = reply["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("siboot X didn't answer.");
        return refused(format!("{failing}: {why}"));
    }
    let message = one_line(reply["message"].as_str().unwrap_or(""));
    say(if !said.is_empty() { said } else if message.is_empty() { "Done." } else { &message });
    Ok(ExitCode::SUCCESS)
}

/// A task with no siboot X running, without the page, as a refresh: the App
/// that did it, once it went well.
async fn here<F>(tool: &'static str, title: &str, failing: &str, job: impl FnOnce(App) -> F + 'static) -> Result<App, ExitCode>
where F: Future<Output = Result<String, String>> + 'static {
    #[cfg(feature = "ish")]
    crate::rootshell::keepalive::start();
    crate::loopback();
    let app = App::new();
    app.set_headless(); // no page: Mobile Data Mode isn't offered
    if app.spawn_task(tool, title, job).is_err() {
        say(&format!("{failing}: siboot X is busy."));
        return Err(ExitCode::from(1));
    }
    match follow_here(&app, failing).await {
        code if code == ExitCode::SUCCESS => Ok(app),
        code => Err(code),
    }
}

fn code(done: Result<App, ExitCode>) -> Done {
    Ok(done.err().unwrap_or(ExitCode::SUCCESS))
}

// ------------------------------------------------------------------- places

fn saved(name: &str) -> Option<location::Place> {
    location::saved().into_iter().find(|p| p.name.to_lowercase() == name.to_lowercase())
}

/// (coordinates, its name) of what a command calls a place.
async fn place(text: &str, failing: &str) -> Result<(Json, String), Wrong> {
    let text = text.trim();
    if let Some((a, b)) = routes::coordinate(text) {
        return Ok((json!([a, b]), String::new()));
    }
    if let Some(p) = saved(text) {
        return Ok((json!(p.at), p.name));
    }
    match maps::search(text).await {
        Err(why) => refused(format!("{failing}: {}", lower_first(&why))),
        Ok(found) => match found.into_iter().next() {
            None => refused(format!("{failing}: there's no saved place called {text}, and the map knows none.")),
            Some(p) => Ok((json!(p.at), [p.name, p.place].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", "))),
        },
    }
}

/// A location the iPhone has to be told again and again.
async fn told(mut request: Json, failing: &str, there: Option<&Running>) -> Done {
    if let Some(r) = there {
        request["action"] = json!("location");
        return Ok(follow_there(r, request, failing).await);
    }
    match here("location", location::TITLE, failing, |app| async move { app.location.ask(&app, &request).await }).await {
        Ok(app) => {
            hold(&app).await;
            Ok(ExitCode::SUCCESS)
        }
        Err(code) => Ok(code),
    }
}

/// Goes on until the iPhone has its own location back. siboot X's address
/// answers meanwhile, as if its page were open: the next command finds this
/// one there, and so does the page when sibootx is typed.
async fn hold(app: &App) {
    say("Keep this tab open. sibootx location reset, or Ctrl-C here, ends it.");
    app.has_page();
    let running = Running::next();
    let served = match net::TcpListener::bind(running.port) {
        Ok(listener) => {
            running.save();
            Some(rt::spawn(web::serve(app.clone(), listener, running.key.clone())))
        }
        Err(e) => {
            logf!("siboot X can't answer on port {}: {e}", running.port);
            None
        }
    };
    while !app.location.shown()["at"].is_null() {
        rt::time::sleep(Duration::from_millis(500)).await;
    }
    // The answer to the reset that ended it goes out first.
    rt::time::sleep(Duration::from_millis(500)).await;
    if let Some(served) = served {
        served.abort();
        let _ = std::fs::remove_file(crate::state::path("running"));
    }
    app.location.shut().await;
    let error = one_line(app.snapshot()["task"]["error"].as_str().unwrap_or(""));
    if !error.is_empty() {
        say(&error);
    }
}

/// Where the running siboot X holds the iPhone (null: nowhere).
async fn held_at(there: &Running, failing: &str) -> Result<Json, Wrong> {
    match there.get("api/state").await {
        Some(state) => Ok(state["location"]["at"].clone()),
        None => refused(format!("{failing}: siboot X didn't answer.")),
    }
}

async fn place_set(words: &[&str], there: Option<&Running>) -> Done {
    let failing = "Can't set the location";
    if words.is_empty() {
        let at = match there {
            Some(r) => held_at(r, "Can't tell").await?,
            None => Json::Null,
        };
        say(&match location::point(&at) {
            Err(_) => OWN.to_string(),
            Ok(p) => {
                let named = location::saved().into_iter().find(|s| (s.at[0], s.at[1]) == p).map(|s| format!(" ({})", s.name));
                format!("{}{}", routes::shown(p), named.unwrap_or_default())
            }
        });
        return Ok(ExitCode::SUCCESS);
    }
    if words == ["reset"] {
        if let Some(r) = there {
            return asked(r, json!({"action": "location", "do": "reset"}), "Can't reset the location", OWN).await;
        }
        say(OWN);
        return Ok(ExitCode::SUCCESS);
    }
    let (at, name) = place(&words.join(" "), failing).await?;
    told(json!({"do": "set", "at": at, "name": name}), failing, there).await
}

async fn places(words: &[&str], there: Option<&Running>) -> Done {
    let failing = "Can't save the place";
    match words {
        [] => {
            let all = location::saved();
            for p in &all {
                say(&format!("{}: {}", p.name, routes::shown((p.at[0], p.at[1]))));
            }
            if all.is_empty() {
                say("No saved places.");
            }
        }
        ["add", name, where_ @ ..] if !where_.is_empty() => {
            let (at, _) = place(&where_.join(" "), failing).await?;
            let said = format!("Saved {name}.");
            if let Some(r) = there {
                return asked(r, json!({"action": "location", "do": "place_save", "name": name, "at": at}), failing, &said).await;
            }
            if let Err(e) = location::Location::default().save_place(name, &at) {
                return refused(format!("{failing}: {}", lower_first(&e)));
            }
            say(&said);
        }
        ["remove", name @ ..] if !name.is_empty() => {
            let name = name.join(" ");
            let Some(found) = saved(&name) else { return refused(format!("There's no saved place called {name}.")) };
            let said = format!("Removed {}.", found.name);
            if let Some(r) = there {
                return asked(r, json!({"action": "location", "do": "place_delete", "id": found.id}), "Can't remove the place", &said).await;
            }
            if let Err(e) = location::Location::default().delete_place(found.id) {
                return refused(e);
            }
            say(&said);
        }
        _ => return Err(Wrong::Usage),
    }
    Ok(ExitCode::SUCCESS)
}

async fn route(mut words: &[&str], there: Option<&Running>) -> Done {
    let failing = "Can't play the route";
    if words == ["stop"] {
        return match there {
            Some(r) => asked(r, json!({"action": "location", "do": "stop"}), "Can't stop the route",
                             "Route stopped. This iPhone stays where it got to.").await,
            None => refused("No route is playing.".into()),
        };
    }
    let mut pace = String::new();
    if let [rest @ .., last] = words {
        let last = last.to_lowercase();
        if !rest.is_empty() && [routes::WALK, routes::CYCLE, routes::DRIVE, routes::RECORDED].contains(&last.as_str()) {
            (words, pace) = (rest, last);
        }
    }
    let Some(first) = words.first() else { return Err(Wrong::Usage) };
    if *first != "from" && *first != "to" {
        let (name, data) = file(words)?;
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        return told(json!({"do": "file", "name": name, "data": data, "speed": pace}), failing, there).await;
    }
    let to = words.iter().position(|w| *w == "to").filter(|i| *i != 1 && i + 1 < words.len() && pace != routes::RECORDED);
    let Some(i) = to else { return Err(Wrong::Usage) };
    if i == 0 && match there { Some(r) => held_at(r, failing).await?.is_null(), None => true } {
        return refused(format!("{failing}: set a location first, or say where it starts: sibootx route from PLACE to PLACE."));
    }
    let (at, name) = place(&words[i + 1..].join(" "), failing).await?;
    let mode = if pace.is_empty() { routes::WALK } else { &pace };
    let mut request = json!({"do": "travel", "at": at, "name": name, "mode": mode});
    if i > 0 {
        let (start, start_name) = place(&words[1..i].join(" "), failing).await?;
        request["start"] = start;
        request["start_name"] = json!(start_name);
    }
    told(request, failing, there).await
}

// --------------------------------------------------------------- the iPhone

async fn pairing(words: &[&str], there: Option<&Running>) -> Done {
    match words {
        ["apps"] => {
            let failing = "Can't write the pairing file into your apps";
            match there {
                Some(r) => Ok(follow_there(r, json!({"action": "write_pairing"}), failing).await),
                None => code(here("pairing", "Writing the pairing", failing, |app| async move { app.write_pairing(None).await }).await),
            }
        }
        ["save", folder @ ..] => {
            let folder = path(&if folder.is_empty() { ".".into() } else { folder.join(" ") });
            if !folder.is_dir() {
                return refused(format!("There's no folder {}.", folder.display()));
            }
            let wrote = App::pairing_file("").and_then(|f| {
                let name = f["name"].as_str().unwrap_or("").to_string();
                let data = base64::engine::general_purpose::STANDARD.decode(f["data"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
                std::fs::write(folder.join(&name), data).map_err(|e| e.to_string())?;
                Ok(name)
            });
            match wrote {
                Err(why) => refused(format!("Can't save the pairing file: {}", lower_first(&why))),
                Ok(name) => {
                    logf!("pairing: saved by a command");
                    say(&format!("Saved {name}. Whoever has it can install apps on this iPhone and read their data: delete it \
                                  once you've used it."));
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
        ["import", rest @ ..] if !rest.is_empty() => {
            let failing = "Can't import the pairing file";
            let (name, data) = file(rest)?;
            let data = base64::engine::general_purpose::STANDARD.encode(data);
            if let Some(r) = there {
                return asked(r, json!({"action": "import_pairing", "name": name, "data": data}), failing, "").await;
            }
            match App::new().import_pairing(&data, &name) {
                Ok((_, said)) => say(&one_line(&said)),
                Err(why) => return refused(format!("{failing}: {why}")),
            }
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(Wrong::Usage),
    }
}

async fn devmode(words: &[&str], there: Option<&Running>) -> Done {
    if !words.is_empty() {
        return Err(Wrong::Usage);
    }
    let failing = "Can't show Developer Mode";
    match there {
        Some(r) => Ok(follow_there(r, json!({"action": "devmode_show"}), failing).await),
        None => code(here("pairing", "Developer Mode", failing, |app| async move { app.developer_mode(false).await }).await),
    }
}

async fn loopback(words: &[&str], there: Option<&Running>) -> Done {
    if !words.is_empty() {
        return Err(Wrong::Usage);
    }
    match there {
        // Answered at once, with no task to follow.
        Some(r) => {
            let reply = r.action(&json!({"action": "check", "now": true})).await.unwrap_or_default();
            say(if reply["on"] == json!(true) { "on" } else { "off" });
            Ok(ExitCode::SUCCESS)
        }
        None => code(here("pairing", "Loopback", "Can't tell", |app| async move {
            Ok(if app.loopback_on().await { "on" } else { "off" }.to_string())
        }).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{rootshell::osc::said, state};

    const GPX: &str = r#"<gpx><trk><trkseg><trkpt lat="45" lon="9"/><trkpt lat="45.001" lon="9"/></trkseg></trk></gpx>"#;

    async fn typed(words: &[&str], there: Option<&Running>) -> (bool, String) {
        said();
        let there = there.map(|r| Running { port: r.port, key: r.key.clone() });
        let code = run(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>(), there).await;
        (code == ExitCode::SUCCESS, said().trim().to_string())
    }

    fn ok(text: &str) -> (bool, String) {
        (true, text.into())
    }

    /// A siboot X that runs, its page served.
    fn serve() -> (App, Running, rt::JoinHandle<()>) {
        let (app, running) = (App::new(), Running::next());
        let listener = net::TcpListener::bind(running.port).unwrap();
        let task = rt::spawn(web::serve(app.clone(), listener, running.key.clone()));
        (app, running, task)
    }

    #[test]
    fn places_here_and_there() {
        let _home = state::test_home();
        let _ = std::fs::remove_file(state::path("places.json"));
        rt::block_on(async {
            let (_app, r, task) = serve();
            for there in [None, Some(&r)] {
                assert_eq!(typed(&["places"], there).await, ok("No saved places."));
                assert_eq!(typed(&["places", "add", "Home", "45.5,", "9.25"], there).await, ok("Saved Home."));
                assert!(typed(&["places"], there).await.1.starts_with("Home: 45.5"));
                assert_eq!(typed(&["places", "remove", "home"], there).await, ok("Removed Home."));
                assert_eq!(typed(&["places", "remove", "home"], there).await, (false, "There's no saved place called home.".into()));
            }
            for wrong in [&["places", "add", "Home"][..], &["route"], &["route", "from", "a"], &["route", "from", "to", "b"],
                          &["pairing"], &["pairing", "import"], &["devmode", "x"], &["loopback", "x"]] {
                assert_eq!(typed(wrong, None).await, (false, USAGE.into()), "{wrong:?}");
            }
            task.abort();
        });
    }

    #[test]
    fn a_location_through_the_running_one() {
        let _home = state::test_home();
        let _ = std::fs::remove_file(state::path("places.json"));
        location::tests::stand_in();
        rt::block_on(async {
            let (app, r, task) = serve();
            let there = Some(&r);
            assert_eq!(typed(&["location"], there).await, ok(OWN));
            typed(&["places", "add", "Home", "45.5, 9.25"], there).await;
            assert_eq!(typed(&["location", "home"], there).await, ok("Location set to Home."));
            assert!(typed(&["location"], there).await.1.ends_with("(Home)"));
            let way = state::path("my way.gpx");
            std::fs::write(&way, GPX).unwrap();
            let (went, text) = typed(&["route", &way.to_string_lossy(), "cycle"], there).await;
            assert!(went && text.starts_with("Route started: "), "{text}");
            assert_eq!(app.location.shown()["speed"], "cycle");
            assert!(typed(&["route", "stop"], there).await.1.starts_with("Route stopped."));
            assert!(typed(&["route", "other.gpx"], there).await.1.starts_with("There's no file"));
            assert_eq!(typed(&["location", "reset"], there).await, ok(OWN));
            assert!(typed(&["route", "to", "46, 9"], there).await.1.contains("set a location first"));
            task.abort();
        });
        location::tests::real_one();
    }

    #[test]
    fn a_location_held_by_the_command_until_another_gives_it_back() {
        let _home = state::test_home();
        let _ = std::fs::remove_file(state::path("running"));
        location::tests::stand_in();
        rt::block_on(async {
            let held = rt::spawn(async { typed(&["location", "45,", "9"], None).await.0 });
            let mut there = None;
            for _ in 0..200 {
                rt::time::sleep(Duration::from_millis(25)).await;
                there = Running::load();
                if there.is_some() {
                    break;
                }
            }
            let there = there.expect("its address");
            assert!(crate::answers(&there).await && held_at(&there, "").await.is_ok_and(|at| at == json!([45.0, 9.0])));
            assert_eq!(typed(&["location", "reset"], Some(&there)).await, ok(OWN));
            assert!(held.await.unwrap());
            assert!(Running::load().is_none() && !crate::answers(&there).await);
        });
        location::tests::real_one();
    }

    #[test]
    fn a_pairing_file_and_a_folder() {
        let _home = state::test_home();
        rt::block_on(async {
            assert!(typed(&["pairing", "save", "/nowhere/at/all"], None).await.1.starts_with("There's no folder"));
            let odd = state::path("in.plist");
            std::fs::write(&odd, "x").unwrap();
            let (went, text) = typed(&["pairing", "import", &odd.to_string_lossy()], None).await;
            assert!(!went && text.starts_with("Can't import the pairing file: "), "{text}");
        });
    }
}
