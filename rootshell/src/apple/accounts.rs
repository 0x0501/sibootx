//! The Apple IDs siboot X keeps (iLoader X's Settings › Account): what each
//! sign-in left, never a password.
//!
//! The one in use has its files in siboot X's own folder, where they always
//! were. Each of the others waits in a folder of its own, with everything a
//! sign-in goes on with: its tokens, its team, the signing key its
//! certificate was made from, and the anisette identities its tokens belong
//! to. Another certificate taken over for one Apple ID, or an identity Apple
//! refuses for it, changes nothing for the others.
//!
//! Changing over copies the one in use to its folder first, so a siboot X
//! closed halfway has lost none.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

use super::{anisette, storelogin};
use crate::{logf, state};

pub const SIGN_IN: [&str; 3] = ["account.plist", "team", "anisette-server"];
/// Before the names of the sign-in made with the other anisette engine
/// (`swap_engine`).
const AWAY: &str = "anisette-away-";
const KEYS: [&str; 2] = ["signing-key.der", "signing-key.previous.der"];
const FOLDER: &str = "accounts";
/// In a folder: which engine was in use when it was put there.
const ENGINE: &str = "engine";
/// The one to go back to, while another signs its apps.
const BACK: &str = "accounts/back";

/// A team saved: its id, its name, and whether it's a free one.
pub type SavedTeam = (String, String, Option<bool>);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Saved {
    pub email: String,
    pub team: String,
    pub team_name: String,
    pub free: Option<bool>,
}

fn home(email: &str) -> String {
    format!("{FOLDER}/{}", &hex::encode(Sha256::digest(email.trim().to_lowercase().as_bytes()))[..16])
}

/// `name` in `folder`, "" being siboot X's own.
fn at(folder: &str, name: &str) -> std::path::PathBuf {
    state::path(folder).join(name)
}

fn text(folder: &str, name: &str) -> String {
    std::fs::read_to_string(at(folder, name)).unwrap_or_default()
}

fn away(name: &str) -> String {
    format!("{AWAY}{name}")
}

/// Whose files `folder` has: signed in, or its sign-in set aside with the
/// other anisette engine.
fn email_in(folder: &str) -> String {
    [SIGN_IN[0].to_string(), away(SIGN_IN[0])].iter().find_map(|name| {
        let d = plist::from_file::<_, plist::Dictionary>(at(folder, name)).ok()?;
        d.get("email").and_then(plist::Value::as_string).filter(|e| !e.is_empty()).map(str::to_lowercase)
    }).unwrap_or_default()
}

/// The Apple ID installs and the tools sign in with, or "".
pub fn in_use() -> String {
    email_in("")
}

pub fn team_of(folder: &str) -> Option<SavedTeam> {
    let t = text(folder, "team");
    let mut lines = t.lines().map(str::trim);
    let id = lines.next().filter(|l| !l.is_empty())?.to_string();
    let name = lines.next().unwrap_or("").to_string();
    let free = match lines.next() {
        Some("free") => Some(true),
        Some("paid") => Some(false),
        _ => None,
    };
    Some((id, name, free))
}

/// Every Apple ID signed in here, by its address. The one in use is as
/// siboot X's own folder says: its own has an older copy.
pub fn saved() -> Vec<Saved> {
    let now = in_use();
    let mut out = std::collections::BTreeMap::new();
    if !now.is_empty() {
        out.insert(now.clone(), team_of(""));
    }
    for f in std::fs::read_dir(state::path(FOLDER)).into_iter().flatten().flatten() {
        let folder = format!("{FOLDER}/{}", f.file_name().to_string_lossy());
        let email = if f.path().is_dir() { email_in(&folder) } else { String::new() };
        if !email.is_empty() && email != now {
            out.insert(email, team_of(&folder));
        }
    }
    out.into_iter().map(|(email, t)| {
        let (team, team_name, free) = t.unwrap_or_default();
        Saved { email, team, team_name, free }
    }).collect()
}

/// Whether this Apple ID has a folder here, signed in or not.
pub fn known(email: &str) -> bool {
    state::path(&home(email)).is_dir()
}

/// The files of an Apple ID in `folder`.
fn names(folder: &str) -> Vec<String> {
    std::fs::read_dir(state::path(folder)).into_iter().flatten().flatten()
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .filter(|n| SIGN_IN.contains(&n.as_str()) || storelogin::FILES.contains(&n.as_str()) || KEYS.contains(&n.as_str())
                || n.strip_prefix(AWAY).is_some_and(|n| SIGN_IN.contains(&n))
                || n.starts_with("anisette-") && n.ends_with(".plist")).collect()
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::read(from).and_then(|data| state::write_private(to, &data)).map_err(|e| format!("The sign-in couldn't be kept: {e}"))
}

/// Copies the one in use to its folder (as `email`'s, when siboot X's own
/// files no longer say whose they are).
pub fn park(email: &str) -> Result<(), String> {
    let email = if email.is_empty() { in_use() } else { email.to_string() };
    if email.is_empty() {
        return Ok(());
    }
    let (own, new) = (home(&email), format!("{}.new", home(&email)));
    state::remove_tree(&state::path(&new));
    for name in names("") {
        copy(&state::path(&name), &at(&new, &name))?;
    }
    let kept = |e: std::io::Error| format!("The sign-in couldn't be kept: {e}");
    state::write_private(&at(&new, ENGINE), if anisette::on_device() { b"phone" } else { b"servers" }).map_err(kept)?;
    state::remove_tree(&state::path(&own));
    std::fs::rename(state::path(&new), state::path(&own)).map_err(kept)
}

/// Removes the sign-in in `folder`, made with either engine, and the stores'.
fn clear_sign_in(folder: &str) {
    for name in storelogin::FILES {
        let _ = std::fs::remove_file(at(folder, name));
    }
    for name in SIGN_IN {
        let _ = std::fs::remove_file(at(folder, name));
        let _ = std::fs::remove_file(at(folder, &away(name)));
    }
}

/// Puts the files of `email` in siboot X's own folder. One that has none here
/// starts with the key and the identities siboot X has, so a certificate made
/// from that key is found again; one signed out goes on with its own.
fn load(email: &str) -> Result<(), String> {
    clear_sign_in("");
    if !known(email) {
        return Ok(());
    }
    let own = home(email);
    let mut its = names(&own);
    for name in names("").iter().filter(|n| !its.contains(n)) {
        let _ = std::fs::remove_file(state::path(name));
    }
    its.sort_by_key(|n| n == SIGN_IN[0]);       // signed in once all of it is there
    for name in &its {
        copy(&at(&own, name), &state::path(name))?;
    }
    let engine = text(&own, ENGINE);
    if !engine.is_empty() && (engine.trim() == "phone") != anisette::on_device() {
        swap_engine()?;
    }
    Ok(())
}

/// Makes `email` the one in use, signed in here or not. `park_first`: false
/// where what's in siboot X's own folder was only tried.
pub fn change_to(email: &str, park_first: bool) -> Result<(), String> {
    if park_first {
        park("")?;
    }
    load(email)?;
    logf!("accounts: another Apple ID is in use");
    Ok(())
}

/// Signs `email` out. Its key and identities stay in its folder: signed in
/// again, it goes on with the certificate it has. The first of the others is
/// in use then.
pub fn forget(email: &str) -> Result<(), String> {
    let mine = email.to_lowercase() == in_use();
    if mine {
        park("")?;
    }
    clear_sign_in(&home(email));
    if mine {
        clear_sign_in("");
        if let Some(other) = saved().first() {
            load(&other.email)?;
        }
    }
    Ok(())
}

/// A sign-in belongs to the identity it was made with, so the one made with
/// the servers waits aside while this iPhone makes the anisette, and the
/// other way round.
pub fn swap_engine() -> Result<(), String> {
    for name in SIGN_IN {
        let (here, there) = (state::path(name), state::path(&away(name)));
        let kept = (std::fs::read(&here).ok(), std::fs::read(&there).ok());
        for (path, had, comes) in [(&here, &kept.0, &kept.1), (&there, &kept.1, &kept.0)] {
            match (had, comes) {
                (_, Some(data)) => state::write_private(path, data).map_err(|e| e.to_string())?,
                (Some(_), None) => { let _ = std::fs::remove_file(path); }
                (None, None) => {}
            }
        }
    }
    Ok(())
}

/// Remembers which one is in use while another signs its apps ("": no other
/// does any more).
pub fn go_back(email: &str) {
    if email.is_empty() {
        let _ = std::fs::remove_file(state::path(BACK));
    } else {
        let _ = state::write_private(&state::path(BACK), email.as_bytes());
    }
}

/// After a siboot X closed while another Apple ID signed its apps, or halfway
/// through changing over.
pub fn recover() -> Result<(), String> {
    let back = text("", BACK).trim().to_string();
    if !back.is_empty() {
        go_back("");
        if back != in_use() && saved().iter().any(|a| a.email == back) {
            return change_to(&back, true);
        }
    }
    match saved().first() {
        Some(first) if in_use().is_empty() => load(&first.email),
        _ => Ok(()),
    }
}

pub fn forget_all() {
    state::remove_tree(&state::path(FOLDER));
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "ann@example.com";
    const B: &str = "bob@example.com";

    /// No Apple ID left by another test, nor by this one.
    fn clean() {
        forget_all();
        clear_sign_in("");
    }

    fn put(name: &str, text: &str) {
        state::write_private(&state::path(name), text.as_bytes()).unwrap();
    }

    fn sign_in(email: &str, token: &str) {
        crate::apple::gsa::Account { email: email.into(), xcode_token: token.into(), ..Default::default() }.save().unwrap();
    }

    fn token() -> Option<String> {
        crate::apple::gsa::Account::load().map(|a| a.xcode_token)
    }

    fn emails() -> Vec<String> {
        saved().into_iter().map(|a| a.email).collect()
    }

    #[test]
    fn each_ones_files_go_and_come_back_with_it() {
        let _home = state::test_home();
        clean();
        sign_in(A, "ann's");
        put("team", "TEAMANN111\nAnn\nfree");
        put("signing-key.der", "key 1");
        put("anisette-one.example-12345678.plist", "identity 1");
        put("settings.json", "{}");
        assert_eq!(saved(), [Saved { email: A.into(), team: "TEAMANN111".into(), team_name: "Ann".into(), free: Some(true) }]);
        // Another starts with the key and the identities siboot X has, and with no team.
        change_to(B, true).unwrap();
        assert_eq!([in_use(), text("", "team"), text("", "signing-key.der"), text("", "anisette-one.example-12345678.plist")],
                   ["", "", "key 1", "identity 1"]);
        sign_in(B, "bob's");
        put("signing-key.der", "key 2");
        std::fs::remove_file(state::path("anisette-one.example-12345678.plist")).unwrap();
        put("anisette-two.example-12345678.plist", "identity 2");
        assert_eq!(emails(), [A, B]);
        change_to(A, true).unwrap();
        assert_eq!((token().unwrap(), text("", "signing-key.der"), team_of("").unwrap().0),
                   ("ann's".into(), "key 1".into(), "TEAMANN111".into()));
        assert_eq!(text("", "anisette-one.example-12345678.plist"), "identity 1");
        assert!(!state::path("anisette-two.example-12345678.plist").exists() && state::path("settings.json").exists());
        change_to(B, true).unwrap();
        assert_eq!((token().unwrap(), text("", "signing-key.der")), ("bob's".into(), "key 2".into()));
        // Signed out and back in: it goes on with its own key.
        forget(B).unwrap();
        assert_eq!((in_use(), emails(), text("", "signing-key.der")), (A.into(), vec![A.to_string()], "key 1".into()));
        change_to(B, true).unwrap();
        assert_eq!((in_use(), text("", "signing-key.der")), (String::new(), "key 2".into()));
        change_to(A, true).unwrap();
        forget(A).unwrap();
        assert!(saved().is_empty() && in_use().is_empty());
        forget_all();
    }

    #[test]
    fn the_engine_changed_while_one_waited() {
        let _home = state::test_home();
        clean();
        sign_in(A, "servers'");
        change_to(B, true).unwrap();
        sign_in(B, "t");
        swap_engine().unwrap();
        state::save_settings(&serde_json::json!({"anisette": anisette::ON_DEVICE}));
        assert_eq!((token(), in_use()), (None, B.into()), "waits with the other engine");
        change_to(A, true).unwrap();
        assert_eq!((token(), in_use()), (None, A.into()));
        swap_engine().unwrap();
        assert_eq!(token().unwrap(), "servers'");
        state::save_settings(&serde_json::json!({"anisette": ""}));
    }

    #[test]
    fn closed_halfway() {
        let _home = state::test_home();
        clean();
        sign_in(A, "t");
        change_to(B, true).unwrap();
        sign_in(B, "t");
        change_to(A, true).unwrap();
        go_back(A);         // and Bob signs his apps
        change_to(B, true).unwrap();
        recover().unwrap();
        assert_eq!((in_use(), state::path(BACK).exists()), (A.into(), false));
        std::fs::remove_file(state::path("account.plist")).unwrap();
        recover().unwrap();
        assert!([A, B].contains(&in_use().as_str()) && saved().len() == 2);
    }
}
