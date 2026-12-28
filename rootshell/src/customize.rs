//! Customize: what the user changes in an app before it's signed
//! (SideInstaller 2.6.0's `IPACustomization`, after Feather): its name,
//! icon, bundle identifier and version, frameworks, extensions and libraries
//! left out, tweaks put in (tweaks.rs), entitlements of the user's own, and
//! the Info.plist switches free signing can carry.
//!
//! The choices are kept for the app, by its own bundle identifier (or by
//! which of iLoader X's builds it is), so a newer copy of it is signed the
//! same way. What an app was installed with is kept once more, by the
//! identifier it was installed under: a refresh that signs it again gives
//! the same app, whatever was changed on the page since.

use base64::{engine::general_purpose::STANDARD, Engine};
use plist::{Dictionary, Value};
use serde_json::{json, Map, Value as Json};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::sign::bundle::{self, Bundle, Ipa, Kind, NAME_KEYS};
use crate::sign::macho::{self, Changes};
use crate::{state, tweaks};

/// Each choice and what it's when nothing is changed. `version_of`: the
/// version the IPA had when `version` was set, since a newer copy of the app
/// keeps its own rather than wear the old one. `removed`: paths in the app
/// ("Frameworks/Foo.framework"); `removed_dylibs`: what its executable no
/// longer loads. `entitlements`: the picked file's name; `tweaks`: theirs,
/// in the order they load.
fn fields() -> Map<String, Json> {
    let all = json!({"name": "", "bundle_id": "", "version": "", "version_of": "", "icon": false, "removed": [],
                     "removed_dylibs": [], "appearance": "", "minimum_os": "", "files_access": false, "document_browser": false,
                     "promotion": false, "game_mode": false, "full_screen": false, "no_url_schemes": false,
                     "rename_translations": true, "liquid_glass": "", "tweaks": [], "into_extensions": false, "entitlements": ""});
    match all { Json::Object(m) => m, _ => Map::new() }
}

/// The ones that say how others are done, and change nothing themselves.
const HOW: [&str; 3] = ["version_of", "rename_translations", "into_extensions"];

/// What a choice with a list to pick from may be.
fn may_be(key: &str, value: &str) -> bool {
    match key {
        "appearance" => ["", "Light", "Dark"].contains(&value),
        "liquid_glass" => ["", "off", "on"].contains(&value),
        "minimum_os" => crate::sign::bundle::valid_min_ios(value).is_ok(),
        _ => true,
    }
}

/// Info.plist keys a switch turns on, and what the log calls it.
const SWITCHES: [(&str, &[&str], &str); 5] = [
    ("files_access", &["LSSupportsOpeningDocumentsInPlace", "UIFileSharingEnabled"], "shown in Files"),
    ("document_browser", &["UISupportsDocumentBrowser"], "document browser"),
    ("promotion", &["CADisableMinimumFrameDurationOnPhone"], "ProMotion"),
    ("game_mode", &["GCSupportsGameMode"], "Game Mode"),
    ("full_screen", &["UIRequiresFullScreen"], "iPad full screen"),
];

/// An icon's files, by the name iOS looks for and their side in pixels.
const ICON: &str = "SibootXCustomIcon";
pub const ICONS: [(&str, u32); 4] = [("60x60@2x.png", 120), ("60x60@3x.png", 180), ("76x76@2x~ipad.png", 152), ("83.5x83.5@2x~ipad.png", 167)];
/// The profile alone decides these: an app signed with another App ID or
/// team than its profile names doesn't install.
const PROFILE_ONLY: [&str; 2] = ["application-identifier", "com.apple.developer.team-identifier"];
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Letters, digits, hyphens and dots, as Apple allows in one.
pub fn is_bundle_id(text: &str) -> bool {
    text.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Choices with every field there, and none but what it may hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Choices(Map<String, Json>);

impl Choices {
    pub fn clean(raw: &Json) -> Choices {
        let mut out = fields();
        for (k, v) in raw.as_object().into_iter().flatten() {
            let Some(own) = out.get_mut(k) else { continue };
            match (&*own, v) {
                (Json::Bool(_), Json::Bool(_)) => *own = v.clone(),
                (Json::String(_), Json::String(s)) if may_be(k, s) => *own = json!(s.trim()),
                (Json::Array(_), Json::Array(l)) => {
                    let mut kept: Vec<&str> = Vec::new();
                    for x in l.iter().filter_map(Json::as_str) {
                        if !kept.contains(&x) {
                            kept.push(x);
                        }
                    }
                    *own = json!(kept);
                }
                _ => {}
            }
        }
        let mut c = Choices(out);
        if !c.text("bundle_id").is_empty() && !is_bundle_id(c.text("bundle_id")) {
            c.set("bundle_id", json!(""));
        }
        let minimum = crate::sign::bundle::valid_min_ios(c.text("minimum_os")).unwrap_or_default();
        c.set("minimum_os", json!(minimum));
        c
    }

    fn set(&mut self, key: &str, value: Json) {
        self.0.insert(key.into(), value);
    }

    pub fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Json::as_str).unwrap_or("")
    }

    fn on(&self, key: &str) -> bool {
        self.0.get(key).and_then(Json::as_bool).unwrap_or(false)
    }

    pub fn list(&self, key: &str) -> Vec<String> {
        self.0.get(key).and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).map(str::to_string).collect()
    }

    pub fn json(&self) -> Json {
        Json::Object(self.0.clone())
    }

    /// Whether an app signed with these comes out as it is.
    fn plain(&self) -> bool {
        fields().iter().all(|(k, v)| HOW.contains(&k.as_str()) || self.0.get(k) == Some(v))
    }

    /// The choices for an app of this name, identifier and version: what
    /// only repeats its own is dropped, and so is a version set for another
    /// one.
    pub fn resolved(&self, name: &str, bundle_id: &str, version: &str) -> Choices {
        let mut out = self.clone();
        if out.text("name") == name {
            out.set("name", json!(""));
        }
        if out.text("bundle_id") == bundle_id {
            out.set("bundle_id", json!(""));
        }
        if out.text("version") == version || out.text("version_of") != version {
            out.set("version", json!(""));
        }
        if out.list("tweaks").is_empty() {
            out.set("into_extensions", json!(false));
        }
        out
    }

    /// What the choices change, in a few words for the Install tab.
    pub fn in_words(&self) -> String {
        let n = |what: &str, count: usize| format!("{count} {what}{}", if count == 1 { "" } else { "s" });
        let (left_out, tweaks) = (self.list("removed").len() + self.list("removed_dylibs").len(), self.list("tweaks").len());
        let switched = ["appearance", "minimum_os", "liquid_glass"].iter().filter(|k| !self.text(k).is_empty()).count()
            + usize::from(self.on("no_url_schemes")) + SWITCHES.iter().filter(|s| self.on(s.0)).count();
        [("name".to_string(), !self.text("name").is_empty()), ("identifier".into(), !self.text("bundle_id").is_empty()),
         ("version".into(), !self.text("version").is_empty()), ("icon".into(), self.on("icon")), (n("tweak", tweaks), tweaks > 0),
         (format!("{left_out} left out"), left_out > 0), ("entitlements".into(), !self.text("entitlements").is_empty()),
         (n("setting", switched), switched > 0)].into_iter().filter(|w| w.1).map(|w| w.0).collect::<Vec<_>>().join(", ")
    }
}

fn safe(text: &str) -> String {
    let s: String = text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    if s.is_empty() { "app".into() } else { s }
}

/// A picked file's name, as one siboot X can keep it under.
pub fn file_name(name: &str) -> String {
    let base: String = name.rsplit('/').next().unwrap_or("").chars().map(|c| if c.is_control() || c == '\\' { '_' } else { c }).collect();
    let base = base.trim_start_matches('.');
    // A file's name has 255 bytes at most.
    let mut from = base.len().saturating_sub(120);
    while !base.is_char_boundary(from) {
        from += 1;
    }
    if base.is_empty() { "tweak".into() } else { base[from..].trim_start_matches('.').to_string() }
}

/// The choices for one app: a folder of `choices.json` and what was picked
/// for them: the icon at each size, the entitlements file, and the tweaks.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub folder: PathBuf,
}

impl Kept {
    fn named(name: &str) -> Kept {
        Kept { folder: state::path("customize").join(name) }
    }

    pub fn tweak_path(&self, name: &str) -> PathBuf {
        self.folder.join("tweaks").join(file_name(name))
    }

    fn icon_path(&self, side: u32) -> PathBuf {
        self.folder.join(format!("icon-{side}.png"))
    }

    fn write(&self, path: &Path, data: &[u8]) -> Result<(), String> {
        state::write_private(path, data).map_err(|e| format!("Couldn't save what's customized: {e}"))
    }

    pub fn choices(&self) -> Choices {
        let read = std::fs::read(self.folder.join("choices.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Choices::clean(&read.unwrap_or(Json::Null))
    }

    /// Keeps the choices, and forgets the app once they change nothing.
    fn save(&self, choices: &Choices) -> Result<(), String> {
        let own = fields();
        if choices.plain() && HOW.iter().all(|k| *k == "version_of" || choices.0.get(*k) == own.get(*k)) {
            self.forget();
            return Ok(());
        }
        let names: Vec<String> = choices.list("tweaks").iter().map(|n| file_name(n)).collect();
        for f in std::fs::read_dir(self.folder.join("tweaks")).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && !names.contains(&name) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        self.write(&self.folder.join("choices.json"), serde_json::to_string_pretty(&choices.json()).unwrap_or_default().as_bytes())
    }

    pub fn change(&self, patch: &Json) -> Result<(), String> {
        let mut all = self.choices().json();
        for (k, v) in patch.as_object().into_iter().flatten() {
            all[k.as_str()] = v.clone();
        }
        self.save(&Choices::clean(&all))
    }

    pub fn forget(&self) {
        state::remove_tree(&self.folder);
    }

    /// (name, bytes) of the tweaks kept, in the order they load.
    pub fn tweaks(&self) -> Vec<(String, Vec<u8>)> {
        self.choices().list("tweaks").into_iter().filter_map(|n| std::fs::read(self.tweak_path(&n)).ok().map(|d| (n, d))).collect()
    }

    /// Keeps the file at `path` as the tweak `name`, loaded last; one of the
    /// same name gives way.
    pub fn add_tweak(&self, name: &str, path: &Path) -> Result<(), String> {
        let (name, to) = (file_name(name), self.tweak_path(name));
        let moved = crate::rootshell::files::make_dirs(&self.folder.join("tweaks")).and_then(|_| crate::rootshell::files::replace(path, &to));
        moved.map_err(|e| format!("Couldn't keep {name}: {e}"))?;
        let mut names = self.choices().list("tweaks");
        names.retain(|n| *n != name);
        names.push(name);
        self.change(&json!({"tweaks": names}))
    }

    pub fn has_icon(&self) -> bool {
        self.icon_path(180).is_file()
    }

    pub fn icon(&self, side: u32) -> Option<Vec<u8>> {
        std::fs::read(self.icon_path(side)).ok().filter(|_| self.choices().on("icon"))
    }

    /// `pictures`: a PNG by its side in pixels, one for each of ICONS; none
    /// for the app's own again.
    pub fn set_icon(&self, pictures: &HashMap<u32, Vec<u8>>) -> Result<(), String> {
        let any = !pictures.is_empty();
        for (_, side) in ICONS.iter().filter(|_| any) {
            let b = side.to_be_bytes();
            if !pictures.get(side).is_some_and(|d| d.starts_with(PNG) && d.get(16..24) == Some(&[b, b].concat()[..])) {
                return Err("That picture couldn't be made into an icon.".into());
            }
        }
        for (_, side) in ICONS {
            match pictures.get(&side) {
                Some(data) => self.write(&self.icon_path(side), data)?,
                None => { let _ = std::fs::remove_file(self.icon_path(side)); }
            }
        }
        self.change(&json!({"icon": any}))
    }

    pub fn entitlements(&self) -> Option<Dictionary> {
        if self.choices().text("entitlements").is_empty() {
            return None;
        }
        read_entitlements(&std::fs::read(self.folder.join("entitlements.plist")).ok()?)
    }

    /// A file of entitlements, or the profile's alone again with no name.
    pub fn set_entitlements(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let path = self.folder.join("entitlements.plist");
        if name.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else {
            read_entitlements(data).ok_or_else(|| format!("{name} isn't a list of entitlements."))?;
            self.write(&path, data)?;
        }
        self.change(&json!({"entitlements": name}))
    }

    /// The same choices for `other`, in place of its own.
    pub fn copy_to(&self, other: &Kept) -> Result<(), String> {
        if self == other {
            return Ok(());
        }
        other.forget();
        let choices = self.choices();
        if choices.plain() {
            return Ok(());
        }
        let mut files: Vec<PathBuf> = vec!["entitlements.plist".into()];
        files.extend(ICONS.iter().map(|(_, side)| PathBuf::from(format!("icon-{side}.png"))));
        files.extend(choices.list("tweaks").iter().map(|n| Path::new("tweaks").join(file_name(n))));
        for f in files {
            if let Ok(data) = std::fs::read(self.folder.join(&f)) {
                other.write(&other.folder.join(&f), &data)?;
            }
        }
        other.write(&other.folder.join("choices.json"), serde_json::to_string_pretty(&choices.json()).unwrap_or_default().as_bytes())
    }
}

/// The choices for an app by its own identifier; one of iLoader X's builds
/// has its own, whichever channel or file it comes from.
pub fn of_app(bundle_id: &str, build: Option<&str>) -> Kept {
    Kept::named(&build.map_or_else(|| format!("app-{}", safe(bundle_id)), |b| format!("build-{b}")))
}

/// What the app installed as `bundle_id` was signed with.
pub fn of_installed(bundle_id: &str) -> Kept {
    Kept::named(&format!("installed-{}", safe(bundle_id)))
}

fn read_entitlements(data: &[u8]) -> Option<Dictionary> {
    plist::from_bytes::<Value>(data).ok()?.into_dictionary().filter(|d| !d.is_empty())
}

/// An entitlement's value, for the page.
pub fn told(value: &Value) -> String {
    let some = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match value {
        Value::Boolean(b) => b.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(l) => match l.iter().map(Value::as_string).collect::<Option<Vec<_>>>() {
            Some(words) if !words.is_empty() => words.join(", "),
            _ => some(l.len(), "item"),
        },
        Value::Dictionary(d) => some(d.len(), "key"),
        Value::Data(b) => some(b.len(), "byte"),
        Value::Integer(n) => n.to_string(),
        Value::Real(n) => n.to_string(),
        Value::Date(d) => d.to_xml_format(),
        other => format!("{other:?}"),
    }
}

// ------------------------------------------------------- What an IPA holds

pub fn shown_png(data: &[u8]) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(data))
}

/// What the Customize page shows of the IPA at `path`, read without
/// unpacking it: the app's own values, its icon and the other icons it has
/// as PNGs, what's in Frameworks/, PlugIns/ and Extensions/, and the
/// libraries its executable loads from inside the app.
pub fn contents(path: &Path) -> Result<Json, String> {
    let peek = bundle::peek(path)?;
    let mut zip = zip::ZipArchive::new(bundle::open(path)?).map_err(|_| "This file is not an IPA.".to_string())?;
    let (mut all, mut root) = (Vec::new(), None);
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(|e| e.to_string())?;
        let name = bundle::entry_name(&f);
        if root.is_none() && name.starts_with("Payload/") && name.ends_with(".app/Info.plist") && name.matches('/').count() == 2 {
            root = Some(name.trim_end_matches("Info.plist").to_string());
        }
        if !f.is_dir() {
            all.push((name, i, f.size()));
        }
    }
    let root = root.ok_or("This IPA has no app in Payload/.")?;
    let files: BTreeMap<String, (usize, u64)> = all.into_iter().filter_map(|(n, i, size)| Some((n.strip_prefix(&root)?.to_string(), (i, size)))).collect();
    let mut read = |i: usize| -> Option<Vec<u8>> {
        let mut data = Vec::new();
        zip.by_index(i).ok()?.read_to_end(&mut data).ok().map(|_| data)
    };
    let info = files.get("Info.plist").and_then(|f| read(f.0)).and_then(|d| plist::from_bytes::<Value>(&d).ok())
        .and_then(Value::into_dictionary).ok_or("The app's Info.plist cannot be read.")?;

    // The biggest PNG of an icon's name: "AppIcon60x60" is there as AppIcon60x60@2x.png, @3x, ~ipad… `loose`: any that
    // starts with it, for an asset catalog's name.
    let mut picture = |base: &str, loose: bool| -> Option<String> {
        let stem = if base.to_lowercase().ends_with(".png") { &base[..base.len() - 4] } else { base };
        let mut fits: Vec<&(usize, u64)> = files.iter().filter(|(p, f)| {
            !stem.is_empty() && !p.contains('/') && p.to_lowercase().ends_with(".png") && f.1 < 2 << 20
                && p.strip_prefix(stem).is_some_and(|rest| loose || rest.starts_with(['@', '~', '.']))
        }).map(|(_, f)| f).collect();
        fits.sort_by_key(|f| std::cmp::Reverse(f.1));
        fits.into_iter().filter_map(|f| read(f.0)).find(|d| d.starts_with(PNG)).map(|d| shown_png(&d))
    };
    let dict = |v: Option<&Value>| v.and_then(Value::as_dictionary).cloned().unwrap_or_default();
    let words = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_string).map(str::to_string).collect()
    };
    let one = |v: Option<&Value>| v.and_then(Value::as_string).map(str::to_string);
    let icons = dict(info.get("CFBundleIcons"));
    let primary = dict(icons.get("CFBundlePrimaryIcon"));
    let own: Vec<String> = words(primary.get("CFBundleIconFiles")).into_iter().rev().chain(words(info.get("CFBundleIconFiles")))
        .chain(one(info.get("CFBundleIconFile"))).collect();
    let listed: Vec<String> = one(primary.get("CFBundleIconName")).into_iter().chain(["AppIcon".to_string()]).collect();
    let icon = own.iter().find_map(|n| picture(n, false)).or_else(|| listed.iter().find_map(|n| picture(n, true))).unwrap_or_default();
    let mut others = Vec::new();
    let alternate = dict(icons.get("CFBundleAlternateIcons"));
    let mut names: Vec<&String> = alternate.keys().collect();
    names.sort();
    for name in names.into_iter().take(60) {
        if let Some(shown) = words(dict(alternate.get(name)).get("CFBundleIconFiles")).iter().rev().find_map(|n| picture(n, false)) {
            others.push(json!({"name": name, "icon": shown}));
        }
    }
    let items = |folder: &str, only: &str| -> Vec<Json> {
        let mut sizes: BTreeMap<String, (String, u64)> = BTreeMap::new();
        for (p, (_, size)) in &files {
            let top = p.strip_prefix(folder).and_then(|p| p.strip_prefix('/')).and_then(|p| p.split('/').next()).unwrap_or("");
            if !top.is_empty() && top.ends_with(only) {
                sizes.entry(format!("{}\0{top}", top.to_lowercase())).or_insert((top.into(), 0)).1 += size;
            }
        }
        sizes.into_values().map(|(name, size)| json!({"path": format!("{folder}/{name}"), "size": size})).collect()
    };
    let mut plugins = items("PlugIns", "");
    plugins.extend(items("Extensions", ".appex"));
    let loads = match info.get("CFBundleExecutable").and_then(Value::as_string).and_then(|e| files.get(e)) {
        Some((i, size)) => macho::dylibs(&macho::first_head(&mut zip.by_index(*i).map_err(|e| e.to_string())?, *size as usize)?),
        None => vec![],
    };
    let (system, dylibs): (Vec<&String>, Vec<&String>) = loads.iter().partition(|p| p.starts_with('/'));
    let schemes = info.get("CFBundleURLTypes").and_then(Value::as_array).is_some_and(|l| !l.is_empty());
    Ok(json!({"name": peek.name, "bundle_id": peek.id, "version": peek.version, "minimum_os": peek.minimum_os, "icon": icon, "icons": others,
              "frameworks": items("Frameworks", ""), "plugins": plugins, "dylibs": dylibs, "system": system.len(), "url_schemes": schemes}))
}

// ------------------------------------------------------ Changing the app

fn text(v: &str) -> Value {
    Value::String(v.into())
}

/// Changes the app in `ipa` as `kept` says, before it's signed: (what it
/// changed, for the log; the entitlements to sign it with as well). Nothing
/// is asked of Apple before this has gone well.
pub fn apply(ipa: &mut Ipa, kept: &Kept) -> Result<(Vec<String>, Option<Dictionary>), String> {
    let main = ipa.main_app()?;
    let c = kept.choices().resolved(&main.name, &main.id, &main.version);
    if c.plain() {
        return Ok((vec![], None));
    }
    let (mut info, mut done) = (main.info.clone(), Vec::new());
    for path in c.list("removed") {         // first, so nothing below changes what goes
        let inside = path.trim_matches('/');
        if !inside.is_empty() && !inside.split('/').any(|p| p == "..") && ipa.remove(&format!("{}/{inside}", main.dir)) {
            done.push(format!("removed {path}"));
        }
    }
    let new = c.text("bundle_id");
    if !new.is_empty() {
        let moved = move_identifiers(ipa, &main, new)?;
        info.insert("CFBundleIdentifier".into(), text(new));
        let others = if moved > 0 { format!(" (and {moved} extension{})", if moved == 1 { "" } else { "s" }) } else { String::new() };
        done.push(format!("identifier {} → {new}{others}", main.id));
    }
    let name = c.text("name");
    if !name.is_empty() {
        for key in NAME_KEYS {
            info.insert(key.into(), text(name));
        }
        done.push(format!("name → {name}"));
        let renamed = if c.on("rename_translations") { rename_translations(ipa, &main.dir, name) } else { 0 };
        if renamed > 0 {
            done.push(format!("name written over {renamed} translation{}", if renamed == 1 { "" } else { "s" }));
        }
    }
    let version = c.text("version");
    if !version.is_empty() {
        info.insert("CFBundleShortVersionString".into(), text(version));
        info.insert("CFBundleVersion".into(), text(version));
        done.push(format!("version → {version}"));
    }
    if c.on("icon") {
        new_icon(ipa, &main.dir, &mut info, kept)?;
        done.push("new icon".into());
    }
    if !c.text("appearance").is_empty() {
        info.insert("UIUserInterfaceStyle".into(), text(c.text("appearance")));
        done.push(format!("appearance → {}", c.text("appearance")));
    }
    let minimum = c.text("minimum_os");
    if !minimum.is_empty() {
        info.insert("MinimumOSVersion".into(), text(minimum));
        let lowered = lower_extensions(ipa, &main, minimum)?;
        let others = if lowered > 0 { format!(" (and {lowered} extension{})", if lowered == 1 { "" } else { "s" }) } else { String::new() };
        done.push(format!("minimum iOS → {minimum}{others}"));
    }
    for (choice, keys, what) in SWITCHES {
        if c.on(choice) {
            for key in keys {
                info.insert(key.to_string(), Value::Boolean(true));
            }
            done.push(what.into());
        }
    }
    if c.on("no_url_schemes") && info.remove("CFBundleURLTypes").is_some() {
        done.push("URL schemes removed".into());
    }
    // A list of devices keeps the app off any iPhone it doesn't name; Feather drops it every time.
    if info.remove("UISupportedDevices").is_some() {
        done.push("device list removed".into());
    }
    let executable = format!("{}/{}", main.dir, main.executable);
    let (glass, gone) = (c.text("liquid_glass"), c.list("removed_dylibs"));
    if !gone.is_empty() || glass == "on" {
        let loaded = macho::dylibs(macho::first_slice(&ipa.files[&executable].data));
        ipa.change_binary(&executable, &Changes { remove: &gone, sdk: (glass == "on").then_some(26), ..Default::default() })?;
        done.extend(gone.iter().filter(|p| loaded.contains(p)).map(|p| format!("no longer loads {p}")));
    }
    if !glass.is_empty() {
        info.insert("UIDesignRequiresCompatibility".into(), Value::Boolean(glass == "off"));
        done.push(format!("Liquid Glass {glass}"));
    }
    ipa.write_info(&main.dir, &info)?;
    done.extend(tweaks::inject(ipa, &main, &kept.tweaks(), c.on("into_extensions"))?);
    let extra = kept.entitlements();
    if extra.is_some() {
        done.push(format!("the entitlements in {}", c.text("entitlements")));
    }
    Ok((done, extra))
}

/// Lowers the minimum iOS of what's inside the app where it's higher, or its
/// extensions would stay off on the iOS it now runs on; how many were.
fn lower_extensions(ipa: &mut Ipa, main: &Bundle, minimum: &str) -> Result<usize, String> {
    use crate::sign::bundle::version_key;
    let mut count = 0;
    for b in ipa.bundles()? {
        let higher = b.info.get("MinimumOSVersion").and_then(Value::as_string).is_some_and(|v| version_key(v) > version_key(minimum));
        if b.dir == main.dir || b.kind == Kind::Framework || !higher {
            continue;
        }
        let mut info = b.info.clone();
        info.insert("MinimumOSVersion".into(), text(minimum));
        ipa.write_info(&b.dir, &info)?;
        count += 1;
    }
    Ok(count)
}

/// Moves every app and extension inside the app from under its old
/// identifier to `new`, with the keys that name the app they belong to; how
/// many moved.
fn move_identifiers(ipa: &mut Ipa, main: &Bundle, new: &str) -> Result<usize, String> {
    let (old, mut count) = (main.id.as_str(), 0);
    let moved = |v: &mut Value| {
        if let Some(rest) = v.as_string().and_then(|s| s.strip_prefix(old)).filter(|r| r.is_empty() || r.starts_with('.')) {
            *v = Value::String(format!("{new}{rest}"));
        }
    };
    for b in ipa.bundles()? {
        if b.dir == main.dir || b.kind == Kind::Framework {
            continue;
        }
        let mut info = b.info.clone();
        for key in ["CFBundleIdentifier", "WKCompanionAppBundleIdentifier"] {
            if let Some(v) = info.get_mut(key) {
                moved(v);
            }
        }
        if let Some(extension) = info.get_mut("NSExtension").and_then(Value::as_dictionary_mut) {
            if let Some(v) = extension.get_mut("NSExtensionAttributes").and_then(Value::as_dictionary_mut).and_then(|a| a.get_mut("WKAppBundleIdentifier")) {
                moved(v);
            }
            if let Some(group) = extension.get_mut("NSExtensionFileProviderDocumentGroup") {
                if let Some(now) = group.as_string().map(|g| g.replace(old, new)) {
                    *group = Value::String(now);
                }
            }
        }
        if info != b.info {
            count += usize::from(info.get("CFBundleIdentifier").and_then(Value::as_string) != Some(&b.id));
            ipa.write_info(&b.dir, &info)?;
        }
    }
    Ok(count)
}

/// Writes the name over the one in each translation, which the Home Screen
/// shows ahead of the app's own; how many had one.
fn rename_translations(ipa: &mut Ipa, app: &str, name: &str) -> usize {
    let mut count = 0;
    let inside = format!("{app}/");
    let paths: Vec<String> = ipa.files.keys().filter(|p| p.strip_prefix(&inside)
        .is_some_and(|r| r.ends_with(bundle::INFO_STRINGS) && r.matches('/').count() == 1)).cloned().collect();
    for path in paths {
        let Ok(data) = ipa.read_file(&path) else { continue };
        if let Some(new) = bundle::renamed_keys(&data, name, &NAME_KEYS) {
            let mode = ipa.files[&path].mode;
            ipa.put(&path, new, mode);
            count += 1;
        }
    }
    // Newer builds can keep every language in one table.
    let table = format!("{app}/InfoPlist.loctable");
    let read = ipa.read_file(&table).ok().and_then(|d| plist::from_bytes::<Value>(&d).ok()).and_then(Value::into_dictionary);
    let Some(mut languages) = read else { return count };
    let mut named = 0;
    for (_, strings) in languages.iter_mut() {
        let Some(strings) = strings.as_dictionary_mut() else { continue };
        let there: Vec<&str> = NAME_KEYS.into_iter().filter(|k| strings.contains_key(k)).collect();
        named += usize::from(!there.is_empty());
        for key in there {
            strings.insert(key.into(), text(name));
        }
    }
    let mut out = Vec::new();
    if named > 0 && plist::to_writer_binary(&mut out, &Value::Dictionary(languages)).is_ok() {
        let mode = ipa.files[&table].mode;
        ipa.put(&table, out, mode);
        count += named;
    }
    count
}

/// The icon's files, and the keys that point at them. Its name matches
/// nothing in the asset catalog, so iOS takes the files; the app's alternate
/// icons stay.
fn new_icon(ipa: &mut Ipa, app: &str, info: &mut Dictionary, kept: &Kept) -> Result<(), String> {
    for (name, side) in ICONS {
        let data = kept.icon(side).ok_or("The icon picked for it is gone. Pick it again.")?;
        ipa.put(&format!("{app}/{ICON}{name}"), data, 0o644);
    }
    for (key, sizes) in [("CFBundleIcons", &["60x60"][..]), ("CFBundleIcons~ipad", &["60x60", "76x76", "83.5x83.5"])] {
        let mut icons = info.get(key).and_then(Value::as_dictionary).cloned().unwrap_or_default();
        let mut primary = Dictionary::new();
        primary.insert("CFBundleIconFiles".into(), Value::Array(sizes.iter().map(|s| text(&format!("{ICON}{s}"))).collect()));
        primary.insert("CFBundleIconName".into(), text(ICON));
        icons.insert("CFBundlePrimaryIcon".into(), Value::Dictionary(primary));
        info.insert(key.into(), Value::Dictionary(icons));
    }
    Ok(())
}

/// `extra`'s entitlements over the profile's `base`, but for its App ID and
/// team. A team in front of a value becomes this one: Xcode's
/// $(AppIdentifierPrefix), or another team's, as in a file taken from
/// someone else's app. One the profile doesn't grant stops the app
/// installing, which is the user's to weigh.
pub fn merge_entitlements(base: &mut Dictionary, extra: &Dictionary, team: &str) {
    fn ours(v: &Value, team: &str) -> Value {
        match v {
            Value::String(s) => {
                let s = s.replace("$(AppIdentifierPrefix)", &format!("{team}.")).replace("$(TeamIdentifierPrefix)", &format!("{team}."));
                let b = s.as_bytes();
                let other = b.len() > 11 && b[10] == b'.' && b[..10].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                Value::String(if other { format!("{team}{}", &s[10..]) } else { s })
            }
            Value::Array(l) => Value::Array(l.iter().map(|x| ours(x, team)).collect()),
            Value::Dictionary(d) => Value::Dictionary(d.iter().map(|(k, x)| (k.clone(), ours(x, team))).collect()),
            v => v.clone(),
        }
    }
    for (k, v) in extra {
        if !PROFILE_ONLY.contains(&k.as_str()) {
            base.insert(k.clone(), ours(v, team));
        }
    }
}
