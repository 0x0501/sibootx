//! What a store is given to open signed in (courier.rs), asking the user where
//! it has to: a sign-in of its own (apple/storelogin.rs) for one that takes a
//! token, the password for one that signs in with nothing else.

use super::*;
use courier::{Given, Needs};
use storelogin::Kind;

/// How often a wrong password is asked for again.
const TRIES: usize = 3;

impl App {
    /// For an install signed with `apple`.
    pub(super) fn store_giver(&self, apple: Arc<Apple>) -> courier::Choice {
        let app = self.clone();
        courier::Choice::new(state::settings()["store_sign_in"] == true, Box::new(move |needs| {
            let (app, apple) = (app.clone(), apple.clone());
            Box::pin(async move {
                match needs {
                    Needs::Token => Given { sign_in: app.store_sign_in(&apple, Kind::SideStore, "SideStore").await, ..Default::default() },
                    Needs::Password(name) => Given { password: app.password_for(&apple, name).await, sign_in: None },
                }
            })
        }))
    }

    /// The password typed for `email` since siboot X opened, when a store may
    /// have it without asking (Settings).
    pub(super) fn store_password(&self, email: &str) -> String {
        if state::settings()["store_password"] == true { self.typed_password(email) } else { String::new() }
    }

    fn typed_password(&self, email: &str) -> String {
        lock(&self.typed).as_ref().filter(|(who, _)| who == email).map(|(_, p)| p.clone()).unwrap_or_default()
    }

    async fn agrees(&self, title: String, message: String, button: String, cancel: &str) -> bool {
        self.ask(Question { kind: "confirm".into(), title, message, button, cancel: cancel.into(), ..Default::default() })
            .await == Some(json!(true))
    }

    /// The password of `email`, typed; "" when it's cancelled.
    async fn ask_password(&self, email: &str, title: String, message: String) -> String {
        self.ask(Question { kind: "signin".into(), title, message, email: email.into(), only: true, ..Default::default() })
            .await.and_then(|a| a["password"].as_str().map(str::to_string)).unwrap_or_default()
    }

    /// The password for a store that signs in with nothing else, checked with
    /// Apple; "" when it's to ask for it itself.
    async fn password_for(&self, apple: &Apple, name: &str) -> String {
        let email = &apple.1.email;
        let ready = self.store_password(email);
        if !ready.is_empty() {
            return ready;
        }
        if !self.agrees("Open it signed in?".into(), format!("{name} signs in only with your Apple ID's password. siboot X can put \
                it in its Keychain, where {name} would keep it anyway. siboot X doesn't save it."), "Hand it over".into(),
                "It asks for it itself").await {
            return String::new();
        }
        let mut password = self.typed_password(email);
        let mut message = "It goes to Apple, to check it, and to the store you're installing.".to_string();
        for _ in 0..TRIES {
            if password.is_empty() {
                let title = format!("Your password, for {}", name.replace("This", "this"));
                password = self.ask_password(email, title, message.clone()).await;
            }
            if password.is_empty() {
                break;
            }
            self.status("Checking the password with Apple");
            match password_works(&apple.0, email, &password).await {
                Err(e @ gsa::LoginError::WrongPassword(_)) => {
                    logf!("store sign-in: {e}");
                    message = e.to_string();
                    password.clear();
                    continue;
                }
                Err(e) => logf!("store sign-in: the password couldn't be checked: {e}"),
                Ok(()) => {}
            }
            *lock(&self.typed) = Some((email.clone(), password.clone()));
            return password;
        }
        String::new()
    }

    /// The sign-in `name` goes on with by itself: siboot X's own where it fits,
    /// the one made for it before, or one made now; None when it's to ask for
    /// the Apple ID itself.
    pub(super) async fn store_sign_in(&self, apple: &Arc<Apple>, kind: Kind, name: &str) -> Option<Arc<Apple>> {
        let email = &apple.1.email;
        self.status(format!("Looking for a sign-in {name} can use"));
        if storelogin::fits(&apple.0, kind).await {
            return Some(apple.clone());
        }
        if let Some(kept) = kept(email, kind).await {
            return Some(Arc::new(kept));
        }
        let mut password = self.typed_password(email);
        let mut message = "Your password goes only to Apple and is never saved.".to_string();
        let first = if password.is_empty() { format!("{message} ") } else { String::new() };
        if !self.agrees(format!("Sign in for {name}?"), format!("{name} can't use siboot X's own sign-in, so it needs one of its own \
                to open signed in. {first}Apple sends a code, and it's asked for only this once. Without it, the app is installed \
                all the same and asks for your Apple ID when it opens."), format!("Sign in for {name}"), "Not now").await {
            return None;
        }
        let ask = self.code_asker();
        for _ in 0..TRIES {
            if password.is_empty() {
                password = self.ask_password(email, format!("Sign in for {name}"), message.clone()).await;
            }
            if password.is_empty() {
                return None;
            }
            let app = self.clone();
            match log_in(email, &password, ask.as_ref(), &move |t: String| app.status(t), kind).await {
                Ok(made) => {
                    *lock(&self.typed) = Some((email.clone(), password));
                    return Some(Arc::new(made));
                }
                Err(gsa::LoginError::Cancelled) => return None,
                Err(e @ gsa::LoginError::WrongPassword(_)) => {
                    logf!("store sign-in: {e}");
                    *lock(&self.typed) = None;
                    password.clear();
                    message = e.to_string();
                }
                Err(e) => {
                    logf!("store sign-in: {e}");
                    *lock(&self.store_note) = format!("Couldn't sign in for {name} ({e}), so it asks for your Apple ID when it opens. \
                                                       Install it again to try once more.");
                    return None;
                }
            }
        }
        None
    }
}

#[cfg(not(test))]
use gsa::password_works;
#[cfg(not(test))]
use storelogin::{login as log_in, resume as kept};

/// Tests: Apple takes the password "right" from anyone, is out of reach with
/// "offline", and keeps one sign-in made.
#[cfg(test)]
async fn log_in(email: &str, password: &str, _: &gsa::CodeAsker, _: &dyn Fn(String), _: Kind) -> Result<Apple, gsa::LoginError> {
    password_works(&gsa::GrandSlam::for_tests(), email, password).await?;
    let account = gsa::Account { email: email.into(), xcode_token: "store's".into(), ..Default::default() };
    std::fs::write(state::path(storelogin::FILES[0]), "kept").unwrap();
    Ok((gsa::GrandSlam::for_tests(), account))
}

#[cfg(test)]
async fn password_works(_: &gsa::GrandSlam, _: &str, password: &str) -> Result<(), gsa::LoginError> {
    match password {
        "right" => Ok(()),
        "offline" => Err(gsa::LoginError::Other("no network".into())),
        _ => Err(gsa::LoginError::WrongPassword("-20101 no".into())),
    }
}

#[cfg(test)]
async fn kept(email: &str, _: Kind) -> Option<Apple> {
    let account = gsa::Account { email: email.into(), xcode_token: "kept".into(), ..Default::default() };
    state::path(storelogin::FILES[0]).exists().then(|| (gsa::GrandSlam::for_tests(), account))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Build::{AltStore, SideStore};

    /// What installing `build` asks when it's answered with `replies`, (kind,
    /// message) each, and what the store gets.
    fn installing(app: &App, build: Build, replies: &[Json]) -> (Vec<(String, String)>, Given) {
        let apple = Arc::new((gsa::GrandSlam::for_tests(), gsa::Account { email: "a@b.c".into(), ..Default::default() }));
        let choice = app.store_giver(apple);
        let (me, replies) = (app.clone(), replies.to_vec());
        rt::block_on(async move {
            let task = rt::spawn(async move { choice.takes(build, true).await; choice.given() });
            let mut asked = Vec::new();
            for reply in replies {
                let q = loop {
                    if let Some(q) = lock(&me.inner).question.clone() {
                        break q;
                    }
                    rt::time::sleep(Duration::from_millis(5)).await;
                };
                asked.push((q.kind, q.message));
                me.answer(q.id, Some(reply));
                while lock(&me.inner).question.as_ref().is_some_and(|now| now.id == q.id) {
                    rt::time::sleep(Duration::from_millis(1)).await;
                }
            }
            (asked, task.await.unwrap())
        })
    }

    fn fresh() -> App {
        let _ = std::fs::remove_file(state::path("settings.json"));
        let _ = std::fs::remove_file(state::path(storelogin::FILES[0]));
        App::new()
    }

    #[test]
    fn a_sign_in_of_its_own_asked_for_once() {
        let _home = crate::state::test_home();
        let app = fresh();
        // No: installed all the same.
        let (asked, given) = installing(&app, SideStore, &[json!(null)]);
        assert!(asked.len() == 1 && given.sign_in.is_none() && lock(&app.store_note).is_empty());
        // A wrong password is asked for again, with why.
        let (asked, given) = installing(&app, SideStore, &[json!(true), json!({"password": "bad"}), json!({"password": "right"})]);
        assert_eq!(asked.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["confirm", "signin", "signin"]);
        assert!(asked[2].1.contains("-20101"));
        assert_eq!(given.sign_in.unwrap().1.xcode_token, "store's");
        // The next time it's there.
        assert_eq!(installing(&app, SideStore, &[]).1.sign_in.unwrap().1.xcode_token, "kept");
        // Out of reach: the install goes on, and says why.
        let app = fresh();
        assert!(installing(&app, SideStore, &[json!(true), json!({"password": "offline"})]).1.sign_in.is_none());
        assert!(lock(&app.store_note).contains("no network"));
        // Turned off in Settings: nothing is asked.
        state::save_settings(&json!({"store_sign_in": false}));
        assert!(installing(&app, SideStore, &[]).1.sign_in.is_none());
        fresh();
    }

    #[test]
    fn altstore_gets_the_password_only_when_told() {
        let _home = crate::state::test_home();
        let app = fresh();
        *lock(&app.typed) = Some(("a@b.c".into(), "right".into()));
        assert_eq!(installing(&app, AltStore, &[json!(null)]).1.password, "");
        assert_eq!(installing(&app, AltStore, &[json!(true)]).1.password, "right");
        state::save_settings(&json!({"store_password": true}));
        assert_eq!(installing(&app, AltStore, &[]).1.password, "right");
        *lock(&app.typed) = None;
        let (asked, given) = installing(&app, AltStore, &[json!(true), json!({"password": "right"})]);
        assert!(asked.len() == 2 && given.password == "right" && !app.snapshot().to_string().contains("\"right\""));
        fresh();
    }
}
