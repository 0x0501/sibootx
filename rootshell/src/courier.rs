//! SideStore and AltStore opening signed in, with the Apple ID that signs
//! them.
//!
//! Neither has a way to be told an account that doesn't end in a question, so
//! siboot X does as iLoader X does (`StoreSignIn.swift`): it adds a small
//! library, SignInCourier (iLoader X's signin-courier/,
//! assets/SignInCourier.bin here), to the store it signs, and leaves a note in
//! the store's container once it's installed. The first time the store opens,
//! the library moves the note into the store's Keychain, marks the account
//! active in its database and deletes it.
//!
//! SideStore takes the developer-portal token of this sign-in in place of the
//! password, with an identity it can show (apple/storelogin.rs). AltStore, and
//! SideStore builds from before it kept tokens, sign in with the password
//! only: they get it when the user says so, since siboot X never saves it.
//!
//! A SideStore that asks for the Apple ID itself may still carry the library.
//! SideStore 0.7.0 cleans up at its first launch, and with it goes what
//! `handoff::sidestore_anisette` has just set for its sign-in. The note then
//! holds no account, only that those settings are to be put back
//! (`settings_note`).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use plist::{Dictionary, Value};

use crate::apple::gsa::{Account, GrandSlam};
use crate::catalog::{version_numbers, Build};
use crate::handoff::SignIn;

pub const LIBRARY: &str = "SignInCourier.dylib";
/// From the store's own binary: LiveContainer has dyld take SideStore's for the app's executable before it opens it, so
/// `@executable_path` isn't the app's folder there.
pub const LOAD_PATH: &str = "@loader_path/Frameworks/SignInCourier.dylib";
/// Where `LOAD_PATH` looks for it, for the store whose binary is in `store_dir`.
pub fn library_path(store_dir: &str) -> String {
    format!("{store_dir}/Frameworks/{LIBRARY}")
}
/// The library, as iLoader X builds it.
pub const BINARY: &[u8] = include_bytes!("../assets/SignInCourier.bin");
/// In every SideStore build that signs in with a token: the Keychain name it
/// keeps it under.
pub const TOKEN_MARKER: &[u8] = b"appleIDXcodeToken";
/// In every SideStore build that resets its anisette settings at its first
/// launch: the file that says it has.
pub const RESET_MARKER: &[u8] = b".maintenance_counter";
/// How long a store that isn't opened keeps its note: the library throws away
/// an older one unread.
const LIFETIME: u64 = 7 * 86400;

/// The Keychain services `build` may keep its sign-in under: SideStore uses
/// LiveContainer's bundle ID inside it, and its own in older builds. Empty for
/// an app that isn't one of these stores.
pub fn services(build: Build) -> &'static [&'static str] {
    match build {
        Build::SideStore => &["com.SideStore.SideStore"],
        Build::LiveContainer => &["com.kdt.livecontainer", "com.SideStore.SideStore"],
        Build::AltStore => &["com.rileytestut.AltStore"],
        _ => &[],
    }
}

/// Where the note goes in the container: the store's own Library, which the
/// Files app doesn't show (in LiveContainer it's inside Documents, which it
/// does).
pub fn note_path(build: Build) -> &'static str {
    if build == Build::LiveContainer { "Documents/SideStore/Library/Preferences/signin-courier.plist" }
    else { "Library/Preferences/signin-courier.plist" }
}

/// Whether SideStore keeps to iOS's 3 apps for a free Apple ID on `ios`: it
/// doesn't where the limit could be lifted, before 18.7.2 and on 26.0 and
/// 26.0.1.
fn limits_active_apps(ios: &str) -> bool {
    let v: Vec<u64> = version_numbers(ios).into_iter().take(3).collect();
    match v.first() {
        None => false,
        Some(18) => v >= vec![18, 7, 2],
        Some(_) => v >= vec![26, 0, 2],
    }
}

fn text(v: &str) -> Value {
    Value::String(v.into())
}

fn dictionary<const N: usize>(pairs: [(&str, Value); N]) -> Dictionary {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// The note for `build`, just installed (its format is in iLoader X's
/// SignInCourier.m); None when the sign-in lacks what that store needs.
pub fn note(build: Build, takes_token: bool, s: &SignIn, udid: &str, ios: &str, now: u64) -> Option<Dictionary> {
    if s.email.is_empty() || s.team.is_empty() {
        return None;
    }
    let mut until = now + LIFETIME;
    let mut keychain = dictionary([("appleIDEmailAddress", text(&s.email))]);
    let mut defaults = Dictionary::new();
    if takes_token {
        if s.adsid.is_empty() || s.token.is_empty() || s.anisette_adi_pb.is_empty() {
            return None;
        }
        // The token goes with the identity it was issued to.
        keychain.extend(dictionary([("appleIDAdsid", text(&s.adsid)), ("appleIDXcodeToken", text(&s.token)),
                                    ("identifier", text(&B64.encode(s.anisette_identifier))),
                                    ("adiPb", text(&B64.encode(&s.anisette_adi_pb)))]));
        if !udid.is_empty() {
            keychain.insert("deviceUDID".into(), text(udid));
        }
        if s.token_expires > 0 {
            until = until.min(s.token_expires);
        }
        // Signing has just registered the device with this team.
        defaults.insert("isDeviceRegistered".into(), Value::Boolean(true));
    } else if !s.password.is_empty() {
        keychain.insert("appleIDPassword".into(), text(&s.password));
    } else {
        return None;
    }
    if !s.p12.is_empty() {
        keychain.insert("signingCertificate".into(), Value::Data(s.p12.clone()));
        keychain.insert("signingCertificatePassword".into(), text(&s.p12_password));
    }
    if s.team_type == 1 && (build == Build::AltStore || limits_active_apps(ios)) {
        defaults.insert("activeAppsLimit".into(), Value::Integer(3.into()));
    }
    let (identifier, first, last) = &s.developer;
    let or = |a: &str, b: &str| text(if a.is_empty() { b } else { a });
    Some(dictionary([
        ("format", Value::Integer(1.into())),
        ("services", Value::Array(services(build).iter().map(|n| text(n)).collect())),
        ("keychain", Value::Dictionary(keychain)),
        ("defaults", Value::Dictionary(defaults)),
        ("until", Value::Date((std::time::UNIX_EPOCH + std::time::Duration::from_secs(until)).into())),
        ("account", Value::Dictionary(dictionary([
            ("identifier", or(identifier, &s.team)), ("appleID", text(&s.email)),
            ("firstName", text(first)), ("lastName", text(last))]))),
        ("team", Value::Dictionary(dictionary([
            ("identifier", text(&s.team)), ("name", or(&s.team_name, &s.email)),
            ("type", Value::Integer(s.team_type.into()))]))),
    ]))
}

/// The note for a store that isn't handed a sign-in: its settings are kept,
/// and it asks for the Apple ID. It holds nothing secret, so it may wait for
/// long.
pub fn settings_note(now: u64) -> Dictionary {
    dictionary([("format", Value::Integer(1.into())), ("keeps", Value::Boolean(true)),
                ("until", Value::Date((std::time::UNIX_EPOCH + std::time::Duration::from_secs(now + 365 * 86400)).into()))])
}

/// What a store asks for to open signed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    Token,
    /// The password, and what to call the store.
    Password(&'static str),
}

/// What it's given; nothing when it's to ask for the Apple ID itself.
#[derive(Clone, Default)]
pub struct Given {
    /// The sign-in its token comes from.
    pub sign_in: Option<Arc<(GrandSlam, Account)>>,
    pub password: String,
}

pub type Giver = dyn Fn(Needs) -> Pin<Box<dyn Future<Output = Given>>>;

/// What a store being signed is given to open signed in. `on`: Settings has
/// it so. `giver` asks the user where it has to, once, though an app may be
/// signed again.
pub struct Choice {
    on: bool,
    giver: Box<Giver>,
    given: Mutex<Option<Given>>,
}

impl Choice {
    pub fn new(on: bool, giver: Box<Giver>) -> Choice {
        Choice { on, giver, given: Mutex::new(None) }
    }

    pub fn given(&self) -> Given {
        self.given.lock().unwrap().clone().unwrap_or_default()
    }

    /// Whether Settings has stores carry the library.
    pub fn on(&self) -> bool {
        self.on
    }

    /// (It opens signed in, the store takes the token.)
    pub async fn takes(&self, build: Build, binary_has_token: bool) -> (bool, bool) {
        let takes_token = build != Build::AltStore && binary_has_token;
        if self.on && self.given.lock().unwrap().is_none() {
            let needs = if takes_token { Needs::Token }
                        else { Needs::Password(if build == Build::AltStore { "AltStore" } else { "This SideStore" }) };
            let given = (self.giver)(needs).await;
            *self.given.lock().unwrap() = Some(given);
        }
        let given = self.given();
        (self.on && if takes_token { given.sign_in.is_some() } else { !given.password.is_empty() }, takes_token)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    pub fn sign_in(password: &str) -> SignIn {
        SignIn { email: "a@b.c".into(), adsid: "000123".into(), team: "ABCDE12345".into(), token: "tok".into(),
                 token_expires: 1_900_000_000, p12: vec![1, 2], p12_password: "MACHINE-ID".into(),
                 anisette_identifier: [7; 16], anisette_adi_pb: vec![9; 40],
                 anisette_servers: vec!["https://ani.example".into()], anisette_serial: String::new(), password: password.into(), team_name: "Ann".into(),
                 team_type: 1, developer: ("42".into(), "Ann".into(), "Bee".into()) }
    }

    fn part<'a>(d: &'a Dictionary, k: &str) -> &'a Dictionary {
        d[k].as_dictionary().unwrap()
    }

    #[test]
    fn the_library_is_where_the_store_looks() {
        for dir in ["Payload/SideStore.app", "Payload/LiveContainer.app/Frameworks/SideStoreApp.framework"] {
            assert_eq!(LOAD_PATH.replace("@loader_path", dir), library_path(dir));
        }
    }

    #[test]
    fn the_note_for_a_store_that_takes_the_token() {
        let n = note(Build::SideStore, true, &sign_in("secret"), "UDID", "26.1", NOW).unwrap();
        let k = part(&n, "keychain");
        for (key, want) in [("appleIDEmailAddress", "a@b.c"), ("appleIDAdsid", "000123"), ("appleIDXcodeToken", "tok"),
                            ("identifier", "BwcHBwcHBwcHBwcHBwcHBw=="), ("deviceUDID", "UDID"),
                            ("signingCertificatePassword", "MACHINE-ID")] {
            assert_eq!(k[key].as_string(), Some(want), "{key}");
        }
        assert_eq!(k["adiPb"].as_string().map(|t| B64.decode(t).unwrap()), Some(vec![9; 40]));
        assert_eq!(k["signingCertificate"].as_data(), Some(&[1u8, 2][..]));
        let whole = String::from_utf8(crate::pairing::record::plist_xml(&n)).unwrap();
        assert!(!whole.contains("secret"), "the password isn't needed, so it isn't there");
        assert!(whole.contains("<date>2027-01-22T08:00:00Z</date>"), "{whole}");
        let d = part(&n, "defaults");
        assert_eq!((d["isDeviceRegistered"].as_boolean(), d["activeAppsLimit"].as_signed_integer()), (Some(true), Some(3)));
        assert_eq!(part(&n, "account")["identifier"].as_string(), Some("42"));
        assert_eq!((part(&n, "team")["name"].as_string(), part(&n, "team")["type"].as_signed_integer()), (Some("Ann"), Some(1)));
        let mut lacking = sign_in("secret");
        lacking.anisette_adi_pb.clear();
        assert!(note(Build::SideStore, true, &lacking, "", "", NOW).is_none());
    }

    #[test]
    fn the_note_for_altstore() {
        assert!(note(Build::AltStore, false, &sign_in(""), "U", "26.1", NOW).is_none());
        let n = note(Build::AltStore, false, &sign_in("secret"), "U", "17.0", NOW).unwrap();
        let k = part(&n, "keychain");
        assert_eq!(k["appleIDPassword"].as_string(), Some("secret"));
        assert!(k.get("appleIDXcodeToken").is_none() && part(&n, "defaults").get("isDeviceRegistered").is_none());
        assert_eq!(part(&n, "defaults")["activeAppsLimit"].as_signed_integer(), Some(3));
    }

    #[test]
    fn ios_that_limits_a_free_apple_id() {
        for (ios, limited) in [("17.7", false), ("18.7.1", false), ("18.7.2", true), ("26.0", false), ("26.0.1", false),
                               ("26.0.2", true), ("27.0", true), ("", false)] {
            assert_eq!(limits_active_apps(ios), limited, "{ios}");
        }
    }

    #[test]
    fn what_an_install_may_do() {
        let _home = crate::state::test_home();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let choice = |on, token: bool, password: &'static str| {
            let asked = asked.clone();
            Choice::new(on, Box::new(move |needs| {
                asked.borrow_mut().push(needs);
                Box::pin(async move {
                    let sign_in = (token && needs == Needs::Token).then(|| Arc::new((GrandSlam::for_tests(), Account::default())));
                    Given { sign_in, password: if needs == Needs::Token { "" } else { password }.into() }
                })
            }))
        };
        crate::rt::block_on(async {
            let c = choice(true, true, "");
            for _ in 0..2 {
                assert_eq!(c.takes(Build::SideStore, true).await, (true, true), "signed again: not asked again");
            }
            assert_eq!(*asked.borrow(), [Needs::Token]);
            assert_eq!(choice(true, true, "").takes(Build::SideStore, false).await, (false, false));
            assert_eq!(choice(true, false, "pw").takes(Build::SideStore, true).await, (false, true));
            assert_eq!(choice(true, true, "pw").takes(Build::AltStore, true).await, (true, false));
            asked.borrow_mut().clear();
            assert!(!choice(false, true, "pw").takes(Build::SideStore, true).await.0 && asked.borrow().is_empty());
        });
        assert_eq!(note_path(Build::LiveContainer), "Documents/SideStore/Library/Preferences/signin-courier.plist");
        assert!(crate::sign::codesign::is_macho(BINARY) && services(Build::Madeira).is_empty());
    }
}
