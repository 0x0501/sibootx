//! The Customize page's hand in an App. The build says which app: Custom (the
//! IPA picked), or one of iLoader X's builds, whose choices are kept apart
//! from any other app's. As the a-Shell build's customize.Editor.

use super::*;
use crate::customize::{contents, file_name, is_bundle_id, of_app, shown_png, told, ICONS};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::{Path, PathBuf};

/// A file's size and time: what was read of it holds while they do.
type Mark = (u64, Option<std::time::SystemTime>);

fn mark(path: &Path) -> Result<Mark, String> {
    std::fs::metadata(path).map(|m| (m.len(), m.modified().ok())).map_err(|e| e.to_string())
}

type Words = HashMap<&'static str, (Option<[String; 3]>, String)>;

#[derive(Clone, Default)]
pub struct Customizer {
    read: Arc<Mutex<Option<(PathBuf, Mark, Json)>>>,
    /// tweaks::summary of each, which unpacks it.
    tweaks: Arc<Mutex<HashMap<PathBuf, (Mark, Json)>>>,
    /// Which app it was, and what its choices change, for the page's state.
    words: Arc<Mutex<Words>>,
}

fn kept_of(build: Build, custom: Option<&Custom>) -> Result<Kept, String> {
    if build != Build::Custom {
        return Ok(of_app("", Some(build.key())));
    }
    let c = custom.ok_or("Choose an IPA first.")?;
    Ok(of_app(&c.bundle_id, c.recognized.map(Build::key)))
}

impl Customizer {
    /// The choices `build` is installed with.
    pub fn kept(&self, app: &App, build: Build) -> Result<Kept, String> {
        kept_of(build, lock(&app.inner).custom.as_ref())
    }

    /// {build: what its choices change, in words}, for the page's state.
    pub(super) fn changed(&self, custom: Option<&Custom>) -> Json {
        let (mut out, mut words) = (json!({}), lock(&self.words));
        for build in Build::ALL {
            let its = custom.filter(|_| build == Build::Custom);
            if build == Build::Custom && its.is_none() {
                continue;
            }
            let who = its.map(|c| [c.bundle_id.clone(), c.name.clone(), c.version.clone()]);
            if words.get(build.key()).is_none_or(|w| w.0 != who) {
                let Ok(kept) = kept_of(build, custom) else { continue };
                let mut choices = kept.choices();
                if let Some(c) = its {
                    choices = choices.resolved(&c.name, &c.bundle_id, &c.version);
                }
                words.insert(build.key(), (who, choices.in_words()));
            }
            let said = &words[build.key()].1;
            if !said.is_empty() {
                out[build.key()] = json!(said);
            }
        }
        out
    }

    /// The IPA `build` would be installed from, or else any copy of it kept;
    /// None when there's none yet.
    fn ipa(&self, app: &App, build: Build) -> Option<PathBuf> {
        let i = lock(&app.inner);
        if build == Build::Custom {
            return i.custom.as_ref().map(|c| PathBuf::from(&c.path)).filter(|p| p.is_file());
        }
        if let Some(c) = i.choice.as_ref().filter(|c| c.build == build) {
            let path = catalog::kept_path(build, c.channel, c.version.as_ref().map(|v| v.version.as_str()));
            if catalog::kept(&path).is_some() {
                return Some(path);
            }
        }
        catalog::all_kept().into_iter().find(|(_, k)| k.build == build).map(|(p, _)| p)
    }

    fn contents(&self, path: &Path) -> Result<Json, String> {
        let now = mark(path)?;
        if let Some((_, _, c)) = lock(&self.read).as_ref().filter(|(p, m, _)| p == path && *m == now) {
            return Ok(c.clone());
        }
        let found = rt::block_in_place(|| contents(path))?;
        *lock(&self.read) = Some((path.into(), now, found.clone()));
        Ok(found)
    }

    /// What the page shows: the app's own values and what's changed in it.
    /// With no IPA yet, only that (`missing`): siboot X gets the build first
    /// (`fetch`).
    pub fn open(&self, app: &App, build: Build) -> Result<Json, String> {
        let Some(path) = self.ipa(app, build) else { return Ok(json!({"missing": true})) };
        let mut out = self.now(app, build)?;
        out["contents"] = self.contents(&path)?;
        out["file"] = json!(path.file_name().unwrap_or_default().to_string_lossy());
        out["icon_sides"] = json!(ICONS.map(|(_, side)| side));
        Ok(out)
    }

    fn now(&self, app: &App, build: Build) -> Result<Json, String> {
        let kept = self.kept(app, build)?;
        let choices = kept.choices();
        let tweaks: Vec<Json> = choices.list("tweaks").iter().map(|name| {
            let mut found = self.summary(name, &kept.tweak_path(name)).unwrap_or_else(|e| json!({"error": e}));
            found["name"] = json!(name);
            found
        }).collect();
        let mut entitlements: Vec<(String, String)> = kept.entitlements().unwrap_or_default().iter()
            .map(|(k, v)| (k.clone(), told(v))).collect();
        entitlements.sort();
        Ok(json!({"choices": choices.json(), "tweaks": tweaks, "entitlements": entitlements,
                  "icon": kept.icon(180).map(|d| shown_png(&d)).unwrap_or_default()}))
    }

    /// What the tweak in the file at `path` does to an app, read once.
    fn summary(&self, name: &str, path: &Path) -> Result<Json, String> {
        let now = mark(path)?;
        if let Some((_, s)) = lock(&self.tweaks).get(path).filter(|(m, _)| *m == now) {
            return Ok(s.clone());
        }
        let said = rt::block_in_place(|| std::fs::read(path).map_err(|e| e.to_string())
            .and_then(|data| crate::tweaks::summary(name, &data)))?;
        lock(&self.tweaks).insert(path.into(), (now, said.clone()));
        Ok(said)
    }

    /// Not while an install reads them.
    fn change(&self, app: &App, build: Build, change: impl FnOnce(&Kept) -> Result<(), String>) -> Result<Json, String> {
        let kept = self.kept(app, build)?;
        if lock(&app.inner).run.running {
            return Err("Wait for the install to end first.".into());
        }
        let done = change(&kept);
        lock(&self.words).remove(build.key());
        done.and_then(|()| self.now(app, build))
    }

    /// Changes some of the choices. The version is remembered with the one
    /// it replaces.
    pub fn set(&self, app: &App, build: Build, patch: &Json) -> Result<Json, String> {
        let mut patch = patch.as_object().cloned().unwrap_or_default();
        for k in ["icon", "entitlements", "version_of"] {
            patch.remove(k);
        }
        let given = |k: &str| patch.get(k).and_then(Json::as_str).map(str::trim).filter(|v| !v.is_empty());
        if given("bundle_id").is_some_and(|id| !is_bundle_id(id)) {
            return Err("An identifier has only letters, digits, hyphens and dots.".into());
        }
        if let Some(minimum) = given("minimum_os") {
            crate::sign::bundle::valid_min_ios(minimum)?;
        }
        if let (Some(_), Some(path)) = (given("version"), self.ipa(app, build)) {
            patch.insert("version_of".into(), self.contents(&path)?["version"].clone());
        }
        self.change(app, build, |kept| kept.change(&Json::Object(patch)))
    }

    /// `pictures`: {side in pixels: a PNG in base64}, or none for the app's
    /// own icon.
    pub fn set_icon(&self, app: &App, build: Build, pictures: &Json) -> Result<Json, String> {
        let read = pictures.as_object().into_iter().flatten().map(|(side, v)| {
            Some((side.parse::<u32>().ok()?, STANDARD.decode(v.as_str()?).ok()?))
        }).collect::<Option<HashMap<u32, Vec<u8>>>>().ok_or("That picture couldn't be made into an icon.")?;
        self.change(app, build, |kept| kept.set_icon(&read))
    }

    pub fn set_entitlements(&self, app: &App, build: Build, name: &str, data: &str) -> Result<Json, String> {
        let raw = STANDARD.decode(data).map_err(|_| "The file wasn't received whole.")?;
        let name = if name.is_empty() { String::new() } else { file_name(name) };
        self.change(app, build, |kept| kept.set_entitlements(&name, &raw))
    }

    /// Refuses what's no tweak.
    pub fn add_tweak(&self, app: &App, build: Build, name: &str, path: &Path) -> Result<Json, String> {
        let name = file_name(name);
        self.summary(&name, path)?;
        let read = lock(&self.tweaks).remove(path);
        self.change(app, build, |kept| {
            kept.add_tweak(&name, path)?;
            if let Some(read) = read {      // moved there, it has the same size and time
                lock(&self.tweaks).insert(kept.tweak_path(&name), read);
            }
            Ok(())
        })
    }

    pub fn reset(&self, app: &App, build: Build) -> Result<Json, String> {
        self.change(app, build, |kept| {
            kept.forget();
            Ok(())
        })
    }

    /// Gets the build to customize, as an install would.
    pub async fn fetch(&self, app: &App, build: Build) -> Result<String, String> {
        let (choice, ios) = {
            let i = lock(&app.inner);
            (i.choice.clone(), i.device.ios.clone())
        };
        let choice = choice.filter(|c| c.build == build && build != Build::Custom).ok_or("Pick it on the Install tab first.")?;
        app.get_build(build, &choice, &ios).await?;
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::customize::{apply, merge_entitlements};
    use crate::sign::bundle::{self, tests::zipped_as, Ipa, Plan, Signing};
    use crate::sign::codesign::tests::identity;
    use crate::sign::macho::{self, tests::{plain, sdk_of, SYSTEM}};
    use crate::tweaks::tests::{app_files, APP};
    use plist::{Dictionary, Value};

    const B: Build = Build::Custom;

    fn png(side: u32) -> Vec<u8> {
        let side = side.to_be_bytes();
        [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &side, &side, &[8, 6, 0, 0, 0]].concat()
    }

    fn pictures() -> Json {
        Json::Object(ICONS.iter().map(|(_, s)| (s.to_string(), json!(STANDARD.encode(png(*s))))).collect())
    }

    fn s(v: &str) -> Value {
        Value::String(v.into())
    }

    fn d(l: &[(&str, Value)]) -> Value {
        Value::Dictionary(l.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }

    fn l(l: &[&str]) -> Value {
        Value::Array(l.iter().map(|v| s(v)).collect())
    }

    fn xml(v: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        v.to_writer_xml(&mut out).unwrap();
        out
    }

    fn read(data: &[u8]) -> Dictionary {
        plist::from_bytes(data).unwrap()
    }

    /// siboot X with nothing kept.
    fn fresh() -> App {
        state::remove_tree(&state::path("customize"));
        state::remove_tree(&catalog::downloads_dir());
        crate::rootshell::files::make_dirs(&catalog::downloads_dir()).unwrap();
        App::new()
    }

    fn put(path: &Path, extra: &[(&str, Value)], more: &[(&str, Vec<u8>)]) {
        let files = app_files(extra, more);
        let made = zipped_as("customize.ipa", &files.iter().map(|(n, d, m)| (n.as_str(), d.clone(), *m)).collect::<Vec<_>>());
        std::fs::copy(made, path).unwrap();
    }

    fn custom(app: &App, extra: &[(&str, Value)], more: &[(&str, Vec<u8>)]) -> PathBuf {
        let part = catalog::downloads_dir().join(CUSTOM_PART);
        put(&part, extra, more);
        app.set_custom(&part).unwrap();
        catalog::downloads_dir().join("Custom.ipa")
    }

    fn pick(app: &App, name: &str, data: &[u8]) -> Result<Json, String> {
        let part = state::path("tweak.part");
        std::fs::write(&part, data).unwrap();
        app.customizer.add_tweak(app, B, name, &part)
    }

    fn set(app: &App, choices: Json) -> Result<Json, String> {
        app.customizer.set(app, B, &choices)
    }

    fn changed(app: &App) -> Json {
        app.snapshot()["customized"].clone()
    }

    #[test]
    fn what_an_ipa_holds() {
        let _home = state::test_home();
        let app = fresh();
        let bigger = [png(180), b"bigger".to_vec()].concat();
        let primary = d(&[("CFBundleIconFiles", l(&["I60x60"])), ("CFBundleIconName", s("I"))]);
        let others = d(&[("Dark", d(&[("CFBundleIconFiles", l(&["D"]))])), ("Gone", d(&[("CFBundleIconFiles", l(&["G"]))]))]);
        custom(&app, &[("CFBundleIcons", d(&[("CFBundlePrimaryIcon", primary), ("CFBundleAlternateIcons", others)])),
                       ("CFBundleURLTypes", Value::Array(vec![d(&[])]))],
               &[("I60x60@2x.png", png(120)), ("I60x60@3x.png", bigger.clone()), ("D@3x.png", png(60))]);
        let c = app.customizer.open(&app, B).unwrap()["contents"].clone();
        assert_eq!([&c["name"], &c["bundle_id"], &c["version"], &c["minimum_os"]], ["Ay", "com.a", "1.0", "17.0"]);
        assert_eq!((&c["icon"], &c["icons"]), (&json!(shown_png(&bigger)), &json!([{"name": "Dark", "icon": shown_png(&png(60))}])));
        let paths = |k: &str| c[k].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!((paths("frameworks"), paths("plugins")), (vec!["Frameworks/F.framework", "Frameworks/Old.dylib"], vec!["PlugIns/E.appex"]));
        assert_eq!((&c["dylibs"], &c["system"], &c["url_schemes"]), (&json!(["@rpath/F.framework/F", "@rpath/Old.dylib"]), &json!(1), &json!(true)));
    }

    /// By its own identifier: a newer copy has them, but for the version set
    /// for the older one; another app doesn't.
    #[test]
    fn choices_are_kept_for_the_app() {
        let _home = state::test_home();
        let app = fresh();
        custom(&app, &[], &[]);
        assert_eq!(changed(&app), json!({}));
        let r = set(&app, json!({"name": "Bee", "version": "9", "removed": ["Frameworks/Old.dylib"], "nonsense": 1, "game_mode": "yes"})).unwrap();
        assert_eq!([&r["choices"]["name"], &r["choices"]["version_of"], &r["choices"]["game_mode"]], [&json!("Bee"), &json!("1.0"), &json!(false)]);
        assert_eq!(changed(&app), json!({"custom": "name, version, 1 left out"}));
        custom(&app, &[("CFBundleShortVersionString", s("2.0"))], &[]);
        assert_eq!(changed(&app), json!({"custom": "name, 1 left out"}));
        custom(&app, &[("CFBundleIdentifier", s("com.b"))], &[]);
        assert_eq!(changed(&app), json!({}));
        custom(&app, &[], &[]);
        let r = app.customizer.reset(&app, B).unwrap();
        assert_eq!(r["choices"], crate::customize::Choices::clean(&json!({})).json());
        assert_eq!(std::fs::read_dir(state::path("customize")).unwrap().count(), 0);
    }

    #[test]
    fn what_is_refused() {
        let _home = state::test_home();
        let app = fresh();
        custom(&app, &[], &[]);
        for (r, why) in [(set(&app, json!({"bundle_id": "com.a b"})), "only letters"),
                         (app.customizer.set_icon(&app, B, &json!({"180": "bm90IGE="})), "couldn't be made into an icon"),
                         (app.customizer.set_entitlements(&app, B, "x.plist", "bm90IGE="), "isn't a list")] {
            let said = r.unwrap_err();
            assert!(said.contains(why), "{said}");
        }
        lock(&app.inner).run.running = true;
        assert!(set(&app, json!({"name": "x"})).unwrap_err().contains("Wait for the install"));
    }

    #[test]
    fn icon_entitlements_and_tweaks() {
        let _home = state::test_home();
        let app = fresh();
        custom(&app, &[], &[]);
        assert!(app.customizer.set_icon(&app, B, &pictures()).unwrap()["icon"].as_str().unwrap().starts_with("data:image/png"));
        let extra = xml(&d(&[("b", Value::Array(vec![1.into(), 2.into()])), ("a", true.into()), ("c", l(&["x", "y"]))]));
        let r = app.customizer.set_entitlements(&app, B, "Mine.entitlements", &STANDARD.encode(extra)).unwrap();
        assert_eq!(r["entitlements"], json!([["a", "true"], ["b", "2 items"], ["c", "x, y"]]));
        let r = pick(&app, "../My tweak.dylib", &plain(&[SYSTEM])).unwrap();
        assert_eq!((&r["tweaks"][0]["name"], &r["tweaks"][0]["loads"]), (&json!("My tweak.dylib"), &json!(["My tweak.dylib"])));
        pick(&app, "B.dylib", &plain(&[SYSTEM])).unwrap();
        assert_eq!(changed(&app), json!({"custom": "icon, 2 tweaks, entitlements"}));
        // In the order asked for, then without one: its file goes.
        let kept = app.customizer.kept(&app, B).unwrap();
        let names = || kept.tweaks().into_iter().map(|t| t.0).collect::<Vec<_>>();
        set(&app, json!({"tweaks": ["B.dylib", "My tweak.dylib"]})).unwrap();
        assert_eq!(names(), ["B.dylib", "My tweak.dylib"]);
        set(&app, json!({"tweaks": ["B.dylib"]})).unwrap();
        assert_eq!((names(), std::fs::read_dir(kept.folder.join("tweaks")).unwrap().count()), (vec!["B.dylib".to_string()], 1));
        assert!(pick(&app, "no.dylib", b"no library").unwrap_err().contains("isn't a .deb"));
        let r = app.customizer.set_icon(&app, B, &json!({})).unwrap();
        assert_eq!((&r["icon"], &r["choices"]["icon"]), (&json!(""), &json!(false)));
        let r = app.customizer.set_entitlements(&app, B, "", "").unwrap();
        assert_eq!((&r["entitlements"], &r["choices"]["entitlements"]), (&json!([]), &json!("")));
    }

    /// One of iLoader X's builds is got first, and what's changed in it is
    /// for it alone, also when it comes as a file.
    #[test]
    fn a_build_has_its_own() {
        let _home = state::test_home();
        let app = fresh();
        app.choose_build(Build::SideStore, crate::catalog::Channel::Stable);
        assert_eq!(app.customizer.open(&app, Build::SideStore).unwrap(), json!({"missing": true}));
        let store = [("CFBundleIdentifier", s("com.SideStore.SideStore"))];
        custom(&app, &store, &[]);
        set(&app, json!({"name": "Store"})).unwrap();
        assert_eq!(changed(&app)["custom"], "name");
    }

    /// The whole way: changed, signed, and read back.
    fn signed(app: &App, path: &Path) -> (Vec<String>, Option<Dictionary>, bundle::Bundle, Ipa) {
        let mut ipa = Ipa::read(path, &|_, _| {}).unwrap();
        let (done, extra) = apply(&mut ipa, &app.customizer.kept(app, B).unwrap()).unwrap();
        let main = ipa.main_app().unwrap();
        let bundles = ipa.bundles().unwrap().into_iter().filter(|b| b.kind != bundle::Kind::Framework).map(|b| {
            let entitlements = [("application-identifier".to_string(), s(&b.id))].into_iter().collect();
            (b.dir, Signing { new_id: b.id, profile: b"p".to_vec(), entitlements })
        }).collect();
        let plan = Plan { identity: identity(), bundles, info_edits: HashMap::new(), add_files: vec![], loads: HashMap::new() };
        bundle::sign(&mut ipa, &plan, &mut |_, _| {}).unwrap();
        let out = state::path("out.ipa");
        ipa.write(&out).unwrap();
        (done, extra, main, Ipa::read(&out, &|_, _| {}).unwrap())
    }

    /// Any version, a decimal keypad's comma too; the extensions' lowered
    /// where theirs is higher; and nothing that isn't a version.
    #[test]
    fn a_minimum_ios_is_typed() {
        let _home = state::test_home();
        let app = fresh();
        let more = |id: &str, min: &str| xml(&d(&[("CFBundleIdentifier", s(id)), ("CFBundleExecutable", s("X")), ("MinimumOSVersion", s(min))]));
        let path = custom(&app, &[], &[("PlugIns/H.appex/Info.plist", more("com.a.h", "18.2")), ("PlugIns/H.appex/X", plain(&[])),
                                       ("PlugIns/L.appex/Info.plist", more("com.a.l", "15.0")), ("PlugIns/L.appex/X", plain(&[]))]);
        set(&app, json!({"minimum_os": "16,4"})).unwrap();
        let (done, _, _, back) = signed(&app, &path);
        let min = |p: &str| read(&back.read_file(&format!("{APP}{p}")).unwrap())["MinimumOSVersion"].clone();
        assert_eq!([min("Info.plist"), min("PlugIns/H.appex/Info.plist"), min("PlugIns/L.appex/Info.plist")], [s("16.4"), s("16.4"), s("15.0")]);
        assert!(done.contains(&"minimum iOS → 16.4 (and 1 extension)".to_string()), "{done:?}");
        assert!(set(&app, json!({"minimum_os": "v17"})).unwrap_err().contains("looks like"));
        set(&app, json!({"minimum_os": ""})).unwrap();
        assert_eq!(app.customizer.kept(&app, B).unwrap().choices().text("minimum_os"), "");
    }

    #[test]
    fn everything_at_once() {
        let _home = state::test_home();
        let app = fresh();
        let strings = "\"CFBundleDisplayName\" = \"Ah\";\nCFBundleName = Ah;\n\"Other\" = \"x\";\n";
        let utf16 = |t: &str| t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let table = d(&[("de", d(&[("CFBundleDisplayName", s("Oh"))])), ("LocProvenance", d(&[]))]);
        let path = custom(&app, &[("UISupportedDevices", l(&["iPhone1,1"])), ("CFBundleURLTypes", Value::Array(vec![d(&[])])),
                                  ("CFBundleIcons", d(&[("CFBundleAlternateIcons", d(&[("D", d(&[]))]))]))],
            &[("it.lproj/InfoPlist.strings", utf16(&format!("\u{feff}{strings}"))), ("fr.lproj/InfoPlist.strings", xml(&d(&[("CFBundleName", s("Eh"))]))),
              ("InfoPlist.loctable", xml(&table)), ("sub/InfoPlist.strings", b"\"CFBundleName\" = \"stays\";".to_vec())]);
        app.customizer.set_icon(&app, B, &pictures()).unwrap();
        pick(&app, "T.dylib", &plain(&["/usr/lib/libsubstrate.dylib", SYSTEM])).unwrap();
        set(&app, json!({"name": "New \"one\"", "bundle_id": "net.b", "version": "9.9", "removed": ["Frameworks/Old.dylib", "../x"],
            "removed_dylibs": ["@rpath/Old.dylib"], "appearance": "Dark", "minimum_os": "15.0", "files_access": true, "document_browser": true,
            "promotion": true, "game_mode": true, "full_screen": true, "no_url_schemes": true, "liquid_glass": "on", "into_extensions": true})).unwrap();
        let (done, _, main, back) = signed(&app, &path);
        assert_eq!([&main.name, &main.id, &main.version], ["New \"one\"", "net.b", "9.9"]);
        let file = |p: &str| back.read_file(&format!("{APP}{p}")).unwrap();
        let info = read(&file("Info.plist"));
        for (key, v) in [("CFBundleName", "New \"one\""), ("CFBundleVersion", "9.9"), ("UIUserInterfaceStyle", "Dark"), ("MinimumOSVersion", "15.0")] {
            assert_eq!(info[key], s(v), "{key}");
        }
        for key in ["UIFileSharingEnabled", "GCSupportsGameMode", "LSSupportsOpeningDocumentsInPlace", "UISupportsDocumentBrowser",
                    "CADisableMinimumFrameDurationOnPhone", "UIRequiresFullScreen"] {
            assert_eq!(info[key], true.into(), "{key}");
        }
        assert_eq!(info["UIDesignRequiresCompatibility"], false.into());
        assert!(!info.contains_key("CFBundleURLTypes") && !info.contains_key("UISupportedDevices"));
        let icons = info["CFBundleIcons"].as_dictionary().unwrap();
        assert_eq!(icons["CFBundlePrimaryIcon"], d(&[("CFBundleIconFiles", l(&["SibootXCustomIcon60x60"])), ("CFBundleIconName", s("SibootXCustomIcon"))]));
        assert!(icons.contains_key("CFBundleAlternateIcons"));
        assert_eq!(file("SibootXCustomIcon60x60@3x.png"), png(180));
        let extension = read(&file("PlugIns/E.appex/Info.plist"));
        assert_eq!(extension["CFBundleIdentifier"], s("net.b.ext"));
        assert_eq!(extension["NSExtension"], d(&[("NSExtensionFileProviderDocumentGroup", s("group.net.b")),
                                                 ("NSExtensionAttributes", d(&[("WKAppBundleIdentifier", s("net.b.watch"))]))]));
        let named = strings.replace("\"Ah\"", "\"New \\\"one\\\"\"").replace("CFBundleName = Ah", "\"CFBundleName\" = \"New \\\"one\\\"\"");
        let units: Vec<u16> = file("it.lproj/InfoPlist.strings").chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap().trim_start_matches('\u{feff}'), named);
        assert_eq!(read(&file("fr.lproj/InfoPlist.strings"))["CFBundleName"], s("New \"one\""));
        assert_eq!(read(&file("InfoPlist.loctable"))["de"], d(&[("CFBundleDisplayName", s("New \"one\""))]));
        assert_eq!(file("sub/InfoPlist.strings"), b"\"CFBundleName\" = \"stays\";");
        assert!(!back.files.contains_key(&format!("{APP}Frameworks/Old.dylib")));
        assert_eq!(macho::dylibs(&file("A")), ["@rpath/F.framework/F", "/-", SYSTEM, "@rpath/T.dylib"]);
        assert_eq!(sdk_of(&file("A")), 26);
        assert_eq!(macho::dylibs(&file("PlugIns/E.appex/E")).last().unwrap(), "@rpath/T.dylib");
        assert!(back.files.contains_key(&format!("{APP}Frameworks/CydiaSubstrate.framework/_CodeSignature/CodeResources")));
        assert!(done.iter().any(|w| w == "name written over 3 translations"), "{done:?}");
    }

    #[test]
    fn an_app_with_nothing_changed_is_signed_as_it_is() {
        let _home = state::test_home();
        let app = fresh();
        let path = custom(&app, &[("UISupportedDevices", l(&["iPhone1,1"]))], &[]);
        set(&app, json!({"name": "Ay", "rename_translations": false})).unwrap();
        let (done, extra, main, back) = signed(&app, &path);
        assert_eq!((done.len(), extra, main.name.as_str()), (0, None, "Ay"));
        assert!(read(&back.read_file(&format!("{APP}Info.plist")).unwrap()).contains_key("UISupportedDevices"));
    }

    /// Whatever the page says since: the choices an app was installed with
    /// are kept by the identifier it has there.
    #[test]
    fn a_refresh_signs_what_was_installed() {
        let _home = state::test_home();
        let app = fresh();
        custom(&app, &[], &[]);
        set(&app, json!({"name": "First"})).unwrap();
        pick(&app, "T.dylib", &plain(&[SYSTEM])).unwrap();
        let (kept, its) = (app.customizer.kept(&app, B).unwrap(), crate::customize::of_installed("com.a.TEAM"));
        kept.copy_to(&its).unwrap();
        set(&app, json!({"name": "Second", "tweaks": []})).unwrap();
        assert_eq!((its.choices().text("name"), its.tweaks()[0].0.as_str()), ("First", "T.dylib"));
        app.customizer.reset(&app, B).unwrap();
        kept.copy_to(&its).unwrap();
        assert!(!its.folder.exists());
    }

    #[test]
    fn entitlements_over_the_profiles() {
        let dict = |v: Value| v.into_dictionary().unwrap();
        let mut base = dict(d(&[("application-identifier", s("TEAMID1234.com.a")), ("get-task-allow", true.into()), ("keychain-access-groups", l(&["x"]))]));
        let extra = dict(d(&[("application-identifier", s("ABCDE12345.com.b")), ("com.apple.developer.team-identifier", s("ABCDE12345")),
            ("keychain-access-groups", l(&["ABCDE12345.shared", "$(AppIdentifierPrefix)more"])), ("new", d(&[("k", s("ABCDE12345."))]))]));
        merge_entitlements(&mut base, &extra, "TEAMID1234");
        assert_eq!(Value::Dictionary(base), d(&[("application-identifier", s("TEAMID1234.com.a")), ("get-task-allow", true.into()),
            ("keychain-access-groups", l(&["TEAMID1234.shared", "TEAMID1234.more"])), ("new", d(&[("k", s("ABCDE12345."))]))]));
    }
}
