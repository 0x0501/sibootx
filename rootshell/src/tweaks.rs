//! Puts tweaks into an app before it's signed (SideInstaller's
//! `TweakInjector`, after Feather's `TweakHandler`): each library is copied
//! into the app's Frameworks folder, and the app's executable made to load
//! it.
//!
//! A tweak comes as a .dylib, as a .deb package, or as a .framework in a
//! .zip (a page can't be handed a folder; the Files app's Compress makes
//! one). A package's tweak libraries
//! (`Library/MobileSubstrate/DynamicLibraries`, rootless or not) are loaded,
//! and its other libraries and frameworks only come along for them to use.
//!
//! Tweaks hook with Substrate, which isn't on an iPhone that isn't
//! jailbroken. ElleKit, which offers the same functions (and libhooker's),
//! is added as `CydiaSubstrate.framework` for those that need it:
//! SideInstaller's build of it (scripts/build-ellekit.sh there),
//! `assets/CydiaSubstrate`. The jailbreak paths tweaks look for it at, and
//! for libraries that came along, are pointed inside the app.

use plist::{Dictionary, Value};
use serde_json::json;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use crate::deb;
use crate::sign::bundle::{self, Bundle, Ipa, Kind};
use crate::sign::codesign;
use crate::sign::macho::{self, Changes};

const ELLEKIT: &str = "CydiaSubstrate.framework";
const SUBSTRATE: &str = "@rpath/CydiaSubstrate.framework/CydiaSubstrate";
const SUBSTRATE_LIBRARIES: [&str; 3] = ["libsubstrate.dylib", "libellekit.dylib", "libhooker.dylib"];
/// Where a package keeps the libraries it has the app load.
const TWEAK_FOLDERS: [&str; 2] = ["Library/MobileSubstrate/DynamicLibraries", "usr/lib/TweakInject"];

/// Whether tweaks load Substrate (or ElleKit, or libhooker) from `path`, on
/// rootful and rootless jailbreaks.
fn is_substrate(path: &str) -> bool {
    let rooted = path.strip_prefix("/var/jb").unwrap_or(path);
    path == SUBSTRATE || rooted == "/Library/Frameworks/CydiaSubstrate.framework/CydiaSubstrate"
        || path.strip_prefix("@rpath/").or_else(|| rooted.strip_prefix("/usr/lib/")).is_some_and(|n| SUBSTRATE_LIBRARIES.contains(&n))
}

type Files = BTreeMap<String, Vec<u8>>;

/// A library or a folder a tweak brings: `files` by their path in it, a
/// library's own bytes under "".
struct Item {
    name: String,
    files: Files,
    /// Its Mach-O: "" for a library, and a framework's, as its Info.plist
    /// names it, or by its own name.
    binary: Option<String>,
}

impl Item {
    fn new(name: String, files: Files) -> Item {
        let binary = if files.contains_key("") { Some(String::new()) } else {
            let info = files.get("Info.plist").and_then(|d| plist::from_bytes::<Value>(d).ok()).and_then(Value::into_dictionary);
            let named = info.and_then(|i| i.get("CFBundleExecutable").and_then(Value::as_string).map(str::to_string));
            Some(named.unwrap_or_else(|| name.rsplit_once('.').map_or(name.as_str(), |n| n.0).to_string())).filter(|n| files.contains_key(n))
        };
        Item { name, files, binary }
    }

    fn is_library(&self) -> bool {
        self.binary.as_deref() == Some("")
    }

    /// Its Mach-O's path under Frameworks/, as what loads it names it.
    fn path(&self) -> Option<String> {
        self.binary.as_ref().map(|b| if b.is_empty() { self.name.clone() } else { format!("{}/{b}", self.name) })
    }

    /// Its Mach-O, its arm64 slice alone.
    fn arm64(&self) -> Result<&[u8], String> {
        self.binary.as_ref().and_then(|b| macho::arm64(&self.files[b]))
            .ok_or_else(|| format!("{} isn't built for this iPhone (arm64).", self.name))
    }
}

/// What a tweak holds: libraries the app is made to load; ones they use,
/// copied in but not loaded; resource folders, copied to the app's root,
/// where Feather puts them.
#[derive(Default)]
struct Contents {
    load: Vec<Item>,
    libraries: Vec<Item>,
    bundles: Vec<Item>,
}

/// What's directly in `folder` and named `*.kind`: an Item each, by name.
fn in_folder(files: &Files, folder: &str, kind: &str) -> Vec<Item> {
    let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let mut found: BTreeMap<&str, Files> = BTreeMap::new();
    for (path, data) in files.range(prefix.clone()..).take_while(|(p, _)| p.starts_with(&prefix)) {
        let (top, rest) = path[prefix.len()..].split_once('/').unwrap_or((&path[prefix.len()..], ""));
        if top.to_lowercase().ends_with(&format!(".{kind}")) && !top.starts_with('.') {
            found.entry(top).or_default().insert(rest.into(), data.clone());
        }
    }
    found.into_iter().map(|(name, files)| Item::new(name.into(), files)).collect()
}

/// Every .bundle under `folder`, not looking inside one.
fn bundles_under(files: &Files, folder: &str) -> Vec<Item> {
    let mut found: BTreeMap<&str, Files> = BTreeMap::new();
    for (path, data) in files {
        let Some(inside) = path.strip_prefix(folder).and_then(|p| p.strip_prefix('/')) else { continue };
        let parts: Vec<&str> = inside.split('/').collect();
        if let Some(at) = parts[..parts.len() - 1].iter().position(|p| p.ends_with(".bundle")) {
            found.entry(parts[at]).or_default().insert(parts[at + 1..].join("/"), data.clone());
        }
    }
    found.into_iter().map(|(name, files)| Item::new(name.into(), files)).collect()
}

fn package(files: &Files) -> Contents {
    let mut found = Contents::default();
    // Rootful packages install at /, rootless ones under /var/jb.
    for root in ["", "var/jb/"] {
        for folder in TWEAK_FOLDERS {
            found.load.extend(in_folder(files, &format!("{root}{folder}"), "dylib").into_iter().filter(Item::is_library));
        }
        found.libraries.extend(in_folder(files, &format!("{root}Library/Frameworks"), "framework").into_iter().filter(|i| i.name != ELLEKIT));
        found.libraries.extend(in_folder(files, &format!("{root}usr/lib"), "dylib").into_iter()
            .filter(|i| i.is_library() && !SUBSTRATE_LIBRARIES.contains(&i.name.as_str())));
        found.bundles.extend(bundles_under(files, &format!("{root}Library/Application Support")));
    }
    if found.load.is_empty() {          // a package of frameworks alone is loaded as it is
        (found.load, found.libraries) = found.libraries.into_iter().partition(|i| i.name.to_lowercase().ends_with(".framework"));
    }
    found
}

/// A .zip's frameworks and libraries, wherever they are in it.
fn archive(data: &[u8]) -> Result<Contents, String> {
    const MOST: u64 = 1 << 30;
    let unreadable = |e: String| format!("it can't be read ({e})");
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| unreadable(e.to_string()))?;
    let (mut files, mut total) = (Files::new(), 0);
    for i in 0..zip.len() {
        crate::rt::check_in();
        let mut f = zip.by_index(i).map_err(|e| unreadable(e.to_string()))?;
        let name = bundle::entry_name(&f).trim_matches('/').to_string();
        if f.is_dir() || name.split('/').any(|p| p == "..") || name.rsplit('/').next() == Some(".DS_Store")
            || f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            continue;
        }
        let mut body = Vec::new();
        (&mut f).take(MOST - total + 1).read_to_end(&mut body).map_err(|e| unreadable(e.to_string()))?;
        total += body.len() as u64;
        if total > MOST {
            return Err("it unpacks to more than 1 GB".into());
        }
        if !bundle::macos_leftover(&name, || body.get(..4).and_then(|b| b.try_into().ok())) {
            files.insert(name, body);
        }
    }
    let mut folders: Vec<&str> = files.keys().flat_map(|p| p.match_indices('/').map(|(i, _)| &p[..i])).collect::<BTreeSet<_>>().into_iter().collect();
    folders.push("");
    folders.sort_by_key(|f| (if f.is_empty() { 0 } else { f.matches('/').count() + 1 }, *f));
    let mut found = Contents::default();
    for folder in folders {
        if folder.split('/').any(|p| p.to_lowercase().ends_with(".framework") || p.to_lowercase().ends_with(".bundle")) {
            continue;
        }
        let libraries = in_folder(&files, folder, "dylib").into_iter().filter(Item::is_library);
        for item in in_folder(&files, folder, "framework").into_iter().chain(libraries) {
            if item.name != ELLEKIT && !found.load.iter().any(|i| i.name == item.name) {
                found.load.push(item);
            }
        }
        for item in in_folder(&files, folder, "bundle") {
            if !found.bundles.iter().any(|i| i.name == item.name) {
                found.bundles.push(item);
            }
        }
    }
    Ok(found)
}

/// What the tweak file `name` holds, by what it is: a .deb, a .zip, or a
/// library.
fn contents(name: &str, data: &[u8]) -> Result<Contents, String> {
    let unpacked = |r: Result<Contents, String>| r.map_err(|e| format!("Couldn't unpack {name}: {e}."));
    let found = if data.starts_with(deb::MAGIC) {
        unpacked(deb::files(data).map(|f| package(&f)))?
    } else if data.starts_with(b"PK\x03\x04") {
        unpacked(archive(data))?
    } else if codesign::is_macho(data) {
        let name = if name.to_lowercase().ends_with(".dylib") { name.to_string() } else { format!("{name}.dylib") };
        Contents { load: vec![Item::new(name, [(String::new(), data.to_vec())].into())], ..Default::default() }
    } else {
        return Err(format!("{name} isn't a .deb, a .dylib or a zipped .framework."));
    };
    if !found.load.iter().any(|i| i.binary.is_some()) {
        return Err(format!("{name} has no tweak library in it."));
    }
    Ok(found)
}

/// Whether `path` is one only a jailbroken iPhone has.
fn jailbreak(path: &str) -> bool {
    ["/var/jb/", "/Library/", "/usr/lib/TweakInject/", "/usr/local/"].iter().any(|p| path.starts_with(p))
}

/// What `path` would be called in Frameworks/: "X.framework/X" for a
/// framework, the file's name for a library.
fn inside(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let of = if parts.len() > 1 && parts[parts.len() - 2].ends_with(".framework") { 2 } else { 1 };
    parts[parts.len() - of..].join("/")
}

/// What a tweak does to an app, for the page: the libraries it has the app
/// load, how many more it brings, whether it needs ElleKit, and the
/// jailbreak libraries it loads that it doesn't bring.
pub fn summary(name: &str, data: &[u8]) -> Result<serde_json::Value, String> {
    let found = contents(name, data)?;
    let items: Vec<&Item> = found.load.iter().chain(&found.libraries).filter(|i| i.binary.is_some()).collect();
    let brought: BTreeSet<String> = items.iter().filter_map(|i| i.path()).collect();
    let (mut needs, mut missing) = (false, BTreeSet::new());
    for item in items {
        for path in macho::dylibs(item.arm64()?) {
            if is_substrate(&path) {
                needs = true;
            } else if jailbreak(&path) && !brought.contains(&inside(&path)) {
                missing.insert(path.rsplit('/').next().unwrap_or("").to_string());
            }
        }
    }
    Ok(json!({"loads": found.load.iter().map(|i| &i.name).collect::<Vec<_>>(), "libraries": found.libraries.len(),
              "substrate": needs, "missing": missing}))
}

fn place(ipa: &mut Ipa, item: &Item, folder: &str) -> Result<(), String> {
    ipa.remove(&format!("{folder}{}", item.name));
    for (path, body) in &item.files {
        let its = Some(path) == item.binary.as_ref();
        let body = if !codesign::is_macho(body) { body } else if its { item.arm64()? } else { macho::arm64(body).unwrap_or(body) };
        let to = if path.is_empty() { format!("{folder}{}", item.name) } else { format!("{folder}{}/{path}", item.name) };
        ipa.put(&to, body.to_vec(), if its { 0o755 } else { 0o644 });
    }
    Ok(())
}

fn once(list: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    list.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

/// Copies `tweaks` ((name, bytes)) into the app `main` of `ipa` and makes it
/// load them; its extensions too with `into_extensions`. What it did, for
/// the log.
pub fn inject(ipa: &mut Ipa, main: &Bundle, tweaks: &[(String, Vec<u8>)], into_extensions: bool) -> Result<Vec<String>, String> {
    if tweaks.is_empty() {
        return Ok(vec![]);
    }
    let frameworks = format!("{}/Frameworks/", main.dir);
    let (mut done, mut loads, mut binaries) = (Vec::new(), Vec::new(), Vec::new());
    for (name, data) in tweaks {
        crate::rt::check_in();
        let found = contents(name, data)?;
        for (loaded, item) in found.load.iter().map(|i| (true, i)).chain(found.libraries.iter().map(|i| (false, i))) {
            place(ipa, item, &frameworks)?;
            if let Some(path) = item.path() {
                binaries.push(format!("{frameworks}{path}"));
                if loaded {
                    loads.push(format!("@rpath/{path}"));
                }
            }
        }
        for item in &found.bundles {
            place(ipa, item, &format!("{}/", main.dir))?;
        }
        done.push(format!("added tweak {name}"));
    }

    // Jailbreak paths become paths inside the app.
    let mut needs = false;
    for binary in once(binaries) {
        let its = binary.rsplit('/').next().unwrap_or("").to_string();
        // (what moved, what no tweak added, whether it hooks)
        let seen = RefCell::new((Vec::new(), Vec::new(), false));
        let there: BTreeSet<String> = ipa.files.range(frameworks.clone()..).take_while(|(p, _)| p.starts_with(&frameworks)).map(|(p, _)| p.clone()).collect();
        let find = |path: &str| {
            let mut seen = seen.borrow_mut();
            let new = if is_substrate(path) {
                seen.2 = true;
                SUBSTRATE.to_string()
            } else if jailbreak(path) || path.starts_with("@rpath/") || path.starts_with("/usr/lib/") {
                if !there.contains(&format!("{frameworks}{}", inside(path))) {
                    if jailbreak(path) {
                        seen.1.push(format!("{its} loads {path}, which no tweak added"));
                    }
                    return None;
                }
                format!("@rpath/{}", inside(path))
            } else {
                return None;
            };
            if new != path {
                seen.0.push(path.to_string());
            }
            Some(new)
        };
        ipa.change_binary(&binary, &Changes { repoint: Some(&find), ..Default::default() })?;
        let (moved, missing, hooks) = seen.into_inner();
        needs |= hooks;
        done.extend(missing);
        if !moved.is_empty() {
            done.push(format!("{its} now finds {} inside the app", moved.join(", ")));
        }
    }
    if needs {
        let folder = format!("{frameworks}{ELLEKIT}");
        if ipa.files.keys().any(|p| p.starts_with(&format!("{folder}/"))) {
            done.push(format!("kept the app's own {ELLEKIT}"));
        } else {
            add_ellekit(ipa, &folder);
            done.push(format!("added ElleKit as {ELLEKIT}"));
        }
    }

    // The app loads them, last in its load order.
    let loads = once(loads);
    ipa.change_binary(&format!("{}/{}", main.dir, main.executable),
                      &Changes { rpath: Some("@executable_path/Frameworks"), add: &loads, ..Default::default() })?;
    done.push(format!("{} loads {}", main.executable, loads.iter().map(|p| &p["@rpath/".len()..]).collect::<Vec<_>>().join(", ")));
    if into_extensions {
        let mut count = 0;
        for b in ipa.bundles()? {
            let inside = |folder: &str| b.dir.starts_with(&format!("{}/{folder}/", main.dir));
            if b.kind == Kind::Extension && (inside("PlugIns") || inside("Extensions")) {
                ipa.change_binary(&format!("{}/{}", b.dir, b.executable),
                                  &Changes { rpath: Some("@executable_path/../../Frameworks"), add: &loads, ..Default::default() })?;
                count += 1;
            }
        }
        if count > 0 {
            done.push(if count == 1 { "1 extension loads them too".into() } else { format!("{count} extensions load them too") });
        }
    }
    Ok(done)
}

/// ElleKit as a framework at `folder`, its license with it, which asks for
/// that.
fn add_ellekit(ipa: &mut Ipa, folder: &str) {
    ipa.put(&format!("{folder}/CydiaSubstrate"), include_bytes!("../assets/CydiaSubstrate").to_vec(), 0o755);
    ipa.put(&format!("{folder}/LICENSE.txt"), include_bytes!("../assets/ElleKit-LICENSE.txt").to_vec(), 0o644);
    let info: Dictionary = [("CFBundleDevelopmentRegion", "en"), ("CFBundleExecutable", "CydiaSubstrate"), ("CFBundleIdentifier", "com.evelyneee.ellekit"),
        ("CFBundleInfoDictionaryVersion", "6.0"), ("CFBundleName", "CydiaSubstrate"), ("CFBundlePackageType", "FMWK"),
        ("CFBundleShortVersionString", "1.0"), ("CFBundleVersion", "1"), ("MinimumOSVersion", "15.0")]
        .into_iter().map(|(k, v)| (k.to_string(), Value::String(v.into()))).collect();
    ipa.put(&format!("{folder}/Info.plist"), codesign::plist_xml(&Value::Dictionary(info)), 0o644);
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::deb::tests::packed;
    use crate::sign::bundle::tests::{info, zipped_as};
    use crate::sign::macho::tests::{binary, fat, plain, Made, SYSTEM};

    pub const APP: &str = "Payload/A.app/";

    /// The files of an app with a framework, an extension and a translation.
    pub fn app_files(extra: &[(&str, Value)], more: &[(&str, Vec<u8>)]) -> Vec<(String, Vec<u8>, u32)> {
        let text = |v: &str| Value::String(v.into());
        let dict = |l: &[(&str, Value)]| Value::Dictionary(l.iter().map(|(k, v)| (k.to_string(), v.clone())).collect());
        let mut own = vec![("CFBundleName", text("Ay")), ("CFBundleShortVersionString", text("1.0")), ("MinimumOSVersion", text("17.0"))];
        own.extend(extra.iter().cloned());
        let extension = dict(&[("NSExtensionFileProviderDocumentGroup", text("group.com.a")),
                               ("NSExtensionAttributes", dict(&[("WKAppBundleIdentifier", text("com.a.watch"))]))]);
        let mut files = vec![("Info.plist", info("com.a", "A", &own), 0o644),
            ("A", plain(&["@rpath/F.framework/F", "@rpath/Old.dylib", SYSTEM]), 0o755), ("Frameworks/F.framework/Info.plist", info("f", "F", &[]), 0o644),
            ("Frameworks/F.framework/F", plain(&[SYSTEM]), 0o755), ("Frameworks/Old.dylib", plain(&[SYSTEM]), 0o755),
            ("PlugIns/E.appex/Info.plist", info("com.a.ext", "E", &[("NSExtension", extension)]), 0o644), ("PlugIns/E.appex/E", plain(&[SYSTEM]), 0o755)];
        files.extend(more.iter().map(|(n, d)| (*n, d.clone(), 0o644)));
        files.into_iter().map(|(n, d, m)| (format!("{APP}{n}"), d, m)).collect()
    }

    pub fn ipa_at(name: &str, files: &[(String, Vec<u8>, u32)]) -> std::path::PathBuf {
        zipped_as(name, &files.iter().map(|(n, d, m)| (n.as_str(), d.clone(), *m)).collect::<Vec<_>>())
    }

    pub fn opened(name: &str, files: &[(String, Vec<u8>, u32)]) -> Ipa {
        Ipa::read(&ipa_at(name, files), &|_, _| {}).unwrap()
    }

    fn loads(ipa: &Ipa, path: &str) -> Vec<String> {
        macho::dylibs(&ipa.read_file(&format!("{APP}{path}")).unwrap())
    }

    #[test]
    fn a_rootless_package() {
        // Its tweak is loaded, its library comes along, ElleKit is added once.
        let paths = ["/var/jb/Library/Frameworks/CydiaSubstrate.framework/CydiaSubstrate", "/usr/lib/libhooker.dylib", "/var/jb/usr/lib/libhelp.dylib",
                     "/var/jb/usr/lib/libgone.dylib", SYSTEM];
        let data = packed(&[("var/jb/Library/MobileSubstrate/DynamicLibraries/T.dylib", &fat(&plain(&paths))), ("var/jb/usr/lib/libhelp.dylib", &plain(&[SYSTEM])),
            ("var/jb/usr/lib/libsubstrate.dylib", &plain(&[SYSTEM])), ("var/jb/Library/Application Support/T/T.bundle/en.lproj/x.strings", b"strings")]);
        assert_eq!(summary("t.deb", &data).unwrap(), json!({"loads": ["T.dylib"], "libraries": 1, "substrate": true, "missing": ["libgone.dylib"]}));
        let mut ipa = opened("tweaks.ipa", &app_files(&[], &[]));
        let main = ipa.main_app().unwrap();
        let done = inject(&mut ipa, &main, &[("t.deb".into(), data)], true).unwrap();
        for said in ["T.dylib loads /var/jb/usr/lib/libgone.dylib, which no tweak added", "added ElleKit as CydiaSubstrate.framework", "1 extension loads them too"] {
            assert!(done.iter().any(|d| d == said), "{said}: {done:?}");
        }
        let its = ipa.read_file(&format!("{APP}Frameworks/T.dylib")).unwrap();
        assert!(macho::is_thin(&its));
        assert_eq!(macho::dylibs(&its), [SUBSTRATE, "@rpath/./CydiaSubstrate.framework/CydiaSubstrate", "@rpath/libhelp.dylib", paths[3], SYSTEM]);
        assert_eq!(ipa.read_file(&format!("{APP}T.bundle/en.lproj/x.strings")).unwrap(), b"strings");
        assert!(!ipa.files.contains_key(&format!("{APP}Frameworks/libsubstrate.dylib")));
        for p in ["A", "PlugIns/E.appex/E"] {
            assert_eq!(loads(&ipa, p).last().unwrap(), "@rpath/T.dylib");
        }
        assert!(macho::rpaths(&ipa.read_file(&format!("{APP}PlugIns/E.appex/E")).unwrap()).iter().any(|p| p == "@executable_path/../../Frameworks"));
        let ellekit = ipa.bundles().unwrap().into_iter().find(|b| b.id == "com.evelyneee.ellekit").unwrap();
        let code = ipa.read_file(&format!("{}/CydiaSubstrate", ellekit.dir)).unwrap();
        assert!(macho::arm64(&code).is_some() && !macho::dylibs(&code).is_empty());
        assert!(macho::dylibs(&code).iter().all(|p| p.starts_with("/usr/lib/") || p.starts_with("/System/")));
    }

    #[test]
    fn a_zipped_framework_and_a_library() {
        let zip = zipped_as("k.zip", &[("dir/K.framework/Info.plist", info("k", "Kay", &[]), 0o644), ("dir/K.framework/Kay", plain(&[SYSTEM]), 0o755),
            ("dir/K.framework/res/lib.dylib", plain(&[SYSTEM]), 0o644), ("__MACOSX/dir/K.framework/._Kay", vec![0, 5, 0x16, 7], 0o644),
            ("dir/L.dylib", plain(&[SYSTEM]), 0o644)]);
        let data = std::fs::read(zip).unwrap();
        assert_eq!(summary("k.zip", &data).unwrap()["loads"], json!(["K.framework", "L.dylib"]));
        let mut ipa = opened("zipped.ipa", &app_files(&[], &[]));
        let main = ipa.main_app().unwrap();
        inject(&mut ipa, &main, &[("k.zip".into(), data), ("Plain".into(), plain(&[SYSTEM]))], false).unwrap();
        assert_eq!(loads(&ipa, "A")[3..], ["@rpath/K.framework/Kay", "@rpath/L.dylib", "@rpath/Plain.dylib"]);
        assert_eq!(loads(&ipa, "PlugIns/E.appex/E"), [SYSTEM]);
    }

    #[test]
    fn what_is_no_tweak() {
        for (name, data, why) in [("a.txt", b"text".to_vec(), "isn't a .deb"), ("a.deb", b"!<arch>\ncut".to_vec(), "no data.tar"),
            ("a.deb", packed(&[("usr/bin/x", b"x")]), "no tweak library"), ("a.zip", b"PK\x03\x04cut".to_vec(), "can't be read"),
            ("e.dylib", binary(&[SYSTEM], &Made { sub: 2, ..Made::default() }), "isn't built for this iPhone (arm64)")] {
            let said = summary(name, &data).unwrap_err();
            assert!(said.contains(why), "{why}: {said}");
        }
    }
}
