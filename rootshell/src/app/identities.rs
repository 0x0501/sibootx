//! Several Apple IDs (iLoader X's Settings › Account; apple/accounts.rs has
//! their files): one added, another used, and an app's own used while it's
//! signed. As the a-Shell build's app.py. And Settings › Crash logs and
//! Device IP.

use super::*;

/// Goes back to the Apple ID in use before when it's dropped, a cancelled
/// task's future included.
pub(super) struct Instead {
    app: App,
    /// The one to go back to; "" when it was in use all along.
    before: String,
    /// What's in siboot X's own folder was only tried: it isn't kept.
    tried: bool,
}

impl Drop for Instead {
    fn drop(&mut self) {
        if self.before.is_empty() {
            return;
        }
        if !self.tried {
            lock(&self.app.only).clear();
            // Held only by the one being signed in, which is dropped by now.
            if let Ok(mut apple) = self.app.apple.try_lock() {
                *apple = None;
            }
        }
        if let Err(e) = accounts::change_to(&self.before, !self.tried) {
            logf!("accounts: {e}");
        }
        if !self.tried {
            accounts::go_back("");
        }
        self.app.show_account();
    }
}

impl App {
    pub(super) fn show_account(&self) {
        let (account, all) = (account_at_rest(), accounts::saved());
        let mut i = lock(&self.inner);
        (i.account, i.accounts) = (account, all);
    }

    /// Asks for Apple's verification code.
    pub(super) fn code_asker(&self) -> Box<gsa::CodeAsker> {
        let app = self.clone();
        Box::new(move |prompt| {
            let app = app.clone();
            Box::pin(async move {
                let options: Vec<String> = prompt.options.iter().map(|(v, l)| format!("{v}\t{l}")).collect();
                app.ask(Question { kind: "code".into(), title: "Verification code".into(), message: prompt.message,
                                   options, ..Default::default() })
                    .await.and_then(|v| v.as_str().map(str::to_string))
            })
        })
    }

    /// Asks for a password and signs in as whichever Apple ID is typed, which
    /// is the one in use from then on (as `only`, where that one has to sign
    /// its apps). Another one's sign-in waits in its folder, and is back when
    /// this one fails. With `apple` locked.
    pub(super) async fn sign_in(&self, email: &str) -> Result<Arc<Apple>, String> {
        let only = lock(&self.only).clone();
        let answer = self.ask(Question {
            kind: "signin".into(), email: email.into(), only: !only.is_empty(),
            title: if only.is_empty() { "Sign in with your Apple ID" } else { "Sign in again" }.into(),
            message: "Your password goes only to Apple and is never saved.".into(),
            ..Default::default()
        }).await.ok_or("Sign-in cancelled.")?;
        let typed = answer["email"].as_str().unwrap_or("").trim().to_lowercase();
        let email = if only.is_empty() { typed } else { only };
        let password = answer["password"].as_str().unwrap_or("").to_string();
        if email.is_empty() || password.is_empty() {
            return Err("Sign-in cancelled.".into());
        }
        let ask = self.code_asker();
        let before = accounts::in_use();
        let other = email != before && (!before.is_empty() || accounts::known(&email));
        let mut back = None;
        if other {
            accounts::change_to(&email, true)?;
            back = Some(Instead { app: self.clone(), before, tried: true });
        }
        let app = self.clone();
        let status = move |t: String| app.status(t);
        let (gs, account) = log_in(&email, &password, ask.as_ref(), &status).await.map_err(|e| match e {
            gsa::LoginError::Cancelled => "Sign-in cancelled.".to_string(),
            e => e.to_string(),
        })?;
        account.save().map_err(|e| format!("Signed in, but the sign-in couldn't be kept: {e}"))?;
        if let Some(b) = back.as_mut() {
            b.before.clear();       // this one stays
        }
        *lock(&self.typed) = Some((account.email.clone(), password));
        if other {
            self.show_saved_account();
        } else {
            self.show_account();
        }
        Ok(Arc::new((gs, account)))
    }

    /// `entries` by the Apple ID that signs them, (its address, entries): the
    /// one whose team signed the app, the one in use first; "" for that one,
    /// which also signs what no team here signed.
    pub(super) fn by_account(&self, entries: Vec<Installed>) -> Vec<(String, Vec<Installed>)> {
        let (now, mut teams) = (accounts::in_use(), HashMap::new());
        if crate::enterprise::load().is_none() {
            for a in accounts::saved().into_iter().filter(|a| !a.team.is_empty()) {
                if a.email == now {
                    teams.insert(a.team, String::new());
                } else {
                    teams.entry(a.team).or_insert(a.email);
                }
            }
        }
        let mut groups: Vec<(String, Vec<Installed>)> = vec![(String::new(), vec![])];
        for e in entries {
            let who = teams.get(&e.team).cloned().unwrap_or_default();
            match groups.iter_mut().find(|g| g.0 == who) {
                Some(g) => g.1.push(e),
                None => groups.push((who, vec![e])),
            }
        }
        if groups.len() > 1 {
            groups.retain(|g| !g.1.is_empty());
        }
        groups
    }

    /// Another saved Apple ID is in use until what this gives is dropped ("":
    /// the same one).
    pub(super) async fn signed_in_as(&self, email: &str) -> Result<Instead, String> {
        let now = accounts::in_use();
        if email.is_empty() || email == now {
            return Ok(Instead { app: self.clone(), before: String::new(), tried: false });
        }
        logf!("accounts: the Apple ID whose team signed it goes on with these apps");
        accounts::go_back(&now);
        let back = Instead { app: self.clone(), before: now, tried: false };
        let mut apple = self.apple.lock().await;
        *apple = None;
        accounts::change_to(email, true)?;
        *lock(&self.only) = email.to_string();
        self.show_account();
        Ok(back)
    }

    /// The Apple ID that signs `bundle_id` in use meanwhile.
    pub(super) async fn signed_in_for(&self, bundle_id: &str) -> Result<Instead, String> {
        let entry = install::installed().into_iter().filter(|e| e.bundle_id == bundle_id).collect();
        let who = self.by_account(entry).remove(0).0;
        self.signed_in_as(&who).await
    }

    /// Settings › Apple ID › Add an Apple ID. Its team is asked for now: a
    /// refresh finds the Apple ID an app was signed with by it.
    pub async fn add_account(&self) -> Result<String, String> {
        self.require_internet(Need::Apple).await?;
        let pair = {
            let mut guard = self.apple.lock().await;
            let pair = self.sign_in("").await?;
            *guard = Some(pair.clone());
            pair
        };
        self.team(&pair).await?;
        Ok(format!("Signed in as {}.", pair.1.email))
    }

    /// Settings › Apple ID: what installs and the tools sign in with.
    pub async fn use_account(&self, email: &str) -> Result<(), String> {
        let email = email.trim().to_lowercase();
        let _busy = self.busy.try_lock().map_err(|_| BUSY)?;
        if !accounts::saved().iter().any(|a| a.email == email) {
            return Err("That Apple ID is signed out.".into());
        }
        if email != accounts::in_use() {
            let mut apple = self.apple.lock().await;
            *apple = None;
            accounts::change_to(&email, true)?;
            self.show_saved_account();
        }
        Ok(())
    }

    /// Signs `email` out (the one in use when it isn't said). Another one
    /// signed in here is in use then.
    pub async fn sign_out(&self, email: &str) -> Result<(), String> {
        let _busy = self.busy.try_lock().map_err(|_| BUSY)?;
        let mut apple = self.apple.lock().await;
        let email = Some(email.trim().to_lowercase()).filter(|e| !e.is_empty()).unwrap_or_else(accounts::in_use);
        if email == accounts::in_use() {
            *apple = None;
            *lock(&self.typed) = None;
        }
        accounts::forget(&email)?;
        self.show_saved_account();
        Ok(())
    }

    /// Settings' Device IP, for a LocalDevVPN whose addresses were changed;
    /// empty, or the default, for `session::LOOPBACK`.
    pub fn set_loopback_ip(&self, typed: &str) -> Result<(), String> {
        let ip = state::ipv4(typed);
        if ip.is_empty() && !typed.trim().is_empty() {
            return Err(format!("That isn't an IP address. Loopback's is {}.", session::LOOPBACK));
        }
        if !ip.is_empty() && ip != session::LOOPBACK && crate::netlinks::is_own(&ip) {
            return Err(format!("{ip} is this iPhone's own address. Type the one the loopback hands back to it."));
        }
        state::save_settings(&json!({"device_ip": if ip == session::LOOPBACK { "" } else { &ip }}));
        lock(&self.inner).device.vpn = None;
        Ok(())
    }

    /// Whether the loopback answers now (`sibootx loopback`).
    pub async fn loopback_on(&self) -> bool {
        let up = session::vpn_up(2, true).await;
        lock(&self.inner).device.vpn = Some(up);
        up
    }

    /// Settings › Crash logs: the newest ones of the apps siboot X installs,
    /// and of the app it runs in.
    pub async fn find_crashes(&self) -> Result<String, String> {
        let s = self.device_for_tool().await?;
        self.status("Looking for crash logs");
        let installed: Vec<String> = install::installed().into_iter().map(|e| e.name).collect();
        let now = install::now() as i64;
        let read = services::crash_reports(&s, |paths| crashes::pick(&paths, &installed, now), crashes::MOST).await?;
        let found: Vec<crashes::Report> = read.iter().filter_map(|(p, data)| crashes::kept(p, data, &installed)).collect();
        logf!("crashes: {} on this iPhone from the last {} days", found.len(), crashes::DAYS);
        let listed: Vec<Json> = found.iter()
            .map(|c| json!({"name": c.name, "app": c.app, "date": c.date, "when": c.when(), "why": c.why()})).collect();
        lock(&self.inner).crashes = Some(json!(listed));
        let none = found.is_empty();
        *lock(&self.crash_logs) = found;
        Ok(if none { format!("No crash logs from the last {} days.", crashes::DAYS) } else { String::new() })
    }

    /// One of those found, to read and to save.
    pub fn crash_log(&self, name: &str) -> Result<Json, String> {
        use base64::Engine;
        let logs = lock(&self.crash_logs);
        let c = logs.iter().find(|c| c.name == name).ok_or("That crash log isn't here any more. Look again.")?;
        Ok(json!({"brief": c.brief, "file": {"name": format!("{}.txt", c.name), "type": "text/plain",
                                              "data": base64::engine::general_purpose::STANDARD.encode(&c.text)}}))
    }

    pub fn crash_logs(&self) -> Vec<crashes::Report> {
        lock(&self.crash_logs).clone()
    }
}

#[cfg(not(test))]
async fn log_in(email: &str, password: &str, ask: &gsa::CodeAsker, status: &dyn Fn(String))
                -> Result<(gsa::GrandSlam, gsa::Account), gsa::LoginError> {
    gsa::login(email, password, ask, status).await
}

#[cfg(not(test))]
pub(super) async fn resume() -> Result<Apple, String> {
    gsa::resume().await
}

#[cfg(not(test))]
pub(super) async fn teams(apple: &Apple) -> Result<Vec<portal::Team>, String> {
    portal::Portal { gs: &apple.0, account: &apple.1 }.teams().await.map_err(|e| e.to_string())
}

/// Tests: a sign-in goes on until its token says it's over.
#[cfg(test)]
pub(super) async fn resume() -> Result<Apple, String> {
    let account = gsa::Account::load().filter(|a| a.xcode_token == "t").ok_or("the sign-in expired")?;
    Ok((gsa::GrandSlam::for_tests(), account))
}

/// Tests: each Apple ID has a team named as it is.
#[cfg(test)]
pub(super) async fn teams(apple: &Apple) -> Result<Vec<portal::Team>, String> {
    let name = apple.1.email.split('@').next().unwrap_or("");
    Ok(vec![portal::Team { id: format!("TEAM{name}"), name: name.into(), free: name == "ann", kind: String::new() }])
}

/// Tests: Apple takes the password "right" from anyone.
#[cfg(test)]
async fn log_in(email: &str, password: &str, _: &gsa::CodeAsker, _: &dyn Fn(String))
                -> Result<(gsa::GrandSlam, gsa::Account), gsa::LoginError> {
    if password != "right" {
        return Err(gsa::LoginError::WrongPassword("Apple rejected the email or password".into()));
    }
    let account = gsa::Account { email: email.into(), xcode_token: "t".into(), xcode_expiry_ms: u64::MAX / 2, ..Default::default() };
    Ok((gsa::GrandSlam::for_tests(), account))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "ann@example.com";
    const B: &str = "bob@example.com";

    /// Ann, on her free team, and Apple stood in for.
    fn ann() -> App {
        accounts::forget_all();
        for name in accounts::SIGN_IN {
            let _ = std::fs::remove_file(state::path(name));
            let _ = std::fs::remove_file(state::path(&format!("anisette-away-{name}")));
        }
        let _ = std::fs::remove_file(state::path("settings.json"));
        install::save(&[]);
        signed_in(A, "t");
        std::fs::write(state::path("team"), "TEAMann\nann\nfree").unwrap();
        App::new()
    }

    fn signed_in(email: &str, token: &str) {
        gsa::Account { email: email.into(), xcode_token: token.into(), xcode_expiry_ms: u64::MAX / 2, ..Default::default() }.save().unwrap();
    }

    fn over(app: App) {
        rt::block_on(app.reset());
    }

    async fn answer(app: &App, reply: Json) -> Json {
        for _ in 0..400 {
            let q = app.snapshot()["question"].clone();
            if q.is_object() {
                app.answer(q["id"].as_u64().unwrap(), Some(reply));
                return q;
            }
            rt::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no question: {}", app.snapshot()["task"]);
    }

    async fn ended(app: &App) -> (String, String) {
        for _ in 0..400 {
            let t = app.snapshot()["task"].clone();
            if t["running"] == json!(false) && !app.busy() {
                return (t["result"].as_str().unwrap().into(), t["error"].as_str().unwrap().into());
            }
            rt::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("still running");
    }

    async fn add(app: &App, email: &str, password: &str) -> (String, String) {
        app.spawn_task("settings", "Add an Apple ID", |a| async move { a.add_account().await }).unwrap();
        let q = answer(app, json!({"email": email, "password": password})).await;
        assert_eq!((&q["kind"], &q["email"], &q["only"]), (&json!("signin"), &json!(""), &json!(false)));
        ended(app).await
    }

    /// The one in use, and all of them with their teams.
    fn shown(app: &App) -> (String, Vec<(String, String)>) {
        let s = app.snapshot();
        let t = |v: &Json| v.as_str().unwrap().to_string();
        (t(&s["account"]["email"]), s["accounts"].as_array().unwrap().iter().map(|a| (t(&a["email"]), t(&a["team"]))).collect())
    }

    fn all(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    const BOTH: [(&str, &str); 2] = [(A, "TEAMann"), (B, "TEAMbob")];

    #[test]
    fn add_switch_and_sign_out() {
        let _home = state::test_home();
        let app = ann();
        rt::block_on(async {
            assert_eq!(shown(&app), (A.into(), all(&BOTH[..1])));
            assert_eq!(add(&app, "Bob@example.com ", "right").await, ("Signed in as bob@example.com.".into(), String::new()));
            assert_eq!(shown(&app), (B.into(), all(&BOTH)));
            assert_eq!(app.snapshot()["account"]["free"], false);
            lock(&app.inner).certs_xcode = 3;
            app.use_account(A).await.unwrap();
            assert_eq!((shown(&app), lock(&app.inner).certs_xcode), ((A.into(), all(&BOTH)), 0));
            assert_eq!(app.apple().await.unwrap().1.email, A);
            app.use_account(B).await.unwrap();
            assert_eq!(app.apple().await.unwrap().1.email, B);
            assert_eq!(shown(&App::new()).0, B);
            app.sign_out(B).await.unwrap();
            assert_eq!(shown(&app), (A.into(), all(&BOTH[..1])));
            assert!(app.use_account(B).await.is_err());
            // One that isn't in use.
            add(&app, B, "right").await;
            app.sign_out(A).await.unwrap();
            assert_eq!(shown(&app), (B.into(), all(&BOTH[1..])));
            app.sign_out("").await.unwrap();
            assert_eq!(shown(&app), (String::new(), vec![]));
        });
        over(app);
    }

    #[test]
    fn a_wrong_password_and_a_cancel_change_nothing() {
        let _home = state::test_home();
        let app = ann();
        rt::block_on(async {
            assert!(add(&app, B, "wrong").await.1.contains("rejected"));
            assert_eq!(shown(&app), (A.into(), all(&BOTH[..1])));
            assert_eq!(app.apple().await.unwrap().1.email, A);
            app.spawn_task("settings", "Add an Apple ID", |a| async move { a.add_account().await }).unwrap();
            for _ in 0..400 {
                rt::time::sleep(Duration::from_millis(5)).await;
                if app.snapshot()["question"].is_object() {
                    break;
                }
            }
            app.cancel_task();
            ended(&app).await;
            assert_eq!(shown(&app), (A.into(), all(&BOTH[..1])));
        });
        over(app);
    }

    #[test]
    fn another_one_typed_at_a_sign_in_is_added() {
        let _home = state::test_home();
        let app = ann();
        rt::block_on(async {
            signed_in(A, "over");
            let who = |a: App| async move { a.apple().await.map(|p| p.1.email.clone()) };
            app.spawn_task("certs", "Loading", who).unwrap();
            assert_eq!(answer(&app, json!({"email": B, "password": "right"})).await["email"], A);
            assert_eq!(ended(&app).await.0, B);
            assert_eq!(shown(&app), (B.into(), all(&[(A, "TEAMann"), (B, "")])));
            // A refresh asks for the one that signed the app, whatever is typed.
            app.spawn_task("certs", "Loading", |a| async move {
                let _as = a.signed_in_as(A).await?;
                a.apple().await.map(|p| p.1.email.clone())
            }).unwrap();
            assert_eq!(answer(&app, json!({"email": "x@example.com", "password": "right"})).await["only"], true);
            assert_eq!(ended(&app).await, (A.into(), String::new()));
            assert_eq!((shown(&app).0, lock(&app.only).clone(), state::path("accounts/back").exists()), (B.into(), String::new(), false));
        });
        over(app);
    }

    #[test]
    fn each_app_with_the_one_that_signed_it() {
        let _home = state::test_home();
        let app = ann();
        rt::block_on(async {
            add(&app, B, "right").await;
            app.use_account(A).await.unwrap();
            let entries: Vec<Installed> = [("One", "TEAMann"), ("Two", "TEAMbob"), ("Three", "TEAMann"), ("Old", "")].into_iter()
                .map(|(name, team)| Installed { bundle_id: format!("com.a.{name}"), name: name.into(), team: team.into(), ..Default::default() }).collect();
            install::save(&entries);
            let groups = |l: Vec<Installed>| app.by_account(l).into_iter()
                .map(|(who, l)| format!("{who}: {}", l.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(" "))).collect::<Vec<_>>();
            assert_eq!(groups(entries.clone()), [": One Three Old".to_string(), format!("{B}: Two")]);
            assert_eq!(groups(entries[1..2].to_vec()), [format!("{B}: Two")]);
            assert_eq!(groups(vec![]), [": "]);
            // Its own signs it, and the one in use is back after, on a cancel too.
            let team = |a: App| async move { let p = a.apple().await?; a.team(&p).await.map(|t| t.id) };
            {
                let _as = app.signed_in_for("com.a.Two").await.unwrap();
                assert_eq!((team(app.clone()).await.unwrap(), shown(&app).0), ("TEAMbob".into(), B.into()));
            }
            assert_eq!((team(app.clone()).await.unwrap(), shown(&app).0), ("TEAMann".into(), A.into()));
            app.spawn_task("apps", "Signing", |a| async move {
                let _as = a.signed_in_for("com.a.Two").await?;
                rt::time::sleep(Duration::from_secs(60)).await;
                Ok(String::new())
            }).unwrap();
            rt::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(shown(&app).0, B);
            app.cancel_task();
            ended(&app).await;
            assert_eq!((shown(&app).0, team(app.clone()).await.unwrap()), (A.into(), "TEAMann".into()));
        });
        over(app);
    }

    /// Closed while another one signed: the one in use is back at the next start.
    #[test]
    fn closed_halfway() {
        let _home = state::test_home();
        let app = ann();
        rt::block_on(async {
            add(&app, B, "right").await;
            app.use_account(A).await.unwrap();
            accounts::go_back(A);
            accounts::change_to(B, true).unwrap();
            // A command that only reads leaves it as it is.
            let _ = App::pairing_file("");
            assert_eq!(accounts::in_use(), B);
            assert_eq!(shown(&App::new()), (A.into(), all(&BOTH)));
            // All that a reset forgets.
            assert_eq!(app.location.act(&app, &json!({"do": "place_save", "name": "Home", "at": [45.0, 9.0]})).await["ok"], true);
            for folder in ["customize", "map"] {
                std::fs::create_dir_all(state::path(folder)).unwrap();
            }
            app.reset().await;
            assert_eq!((shown(&app), &app.location.shown()["places"]), ((String::new(), vec![]), &json!([])));
            for gone in ["places.json", "customize", "map", "accounts", "account.plist"] {
                assert!(!state::path(gone).exists(), "{gone}");
            }
        });
        over(app);
    }

    #[test]
    fn a_device_ip() {
        let _home = state::test_home();
        let app = ann();
        assert!(app.set_loopback_ip("10.7").unwrap_err().starts_with("That isn't an IP address. Loopback's is 10.7.0.1"));
        assert!(app.set_loopback_ip("127.0.0.1").unwrap_err().contains("own address"));
        app.set_loopback_ip(" 10.8.0.1 ").unwrap();
        assert_eq!((session::loopback_ip(), state::setting_text("device_ip")), ("10.8.0.1".into(), "10.8.0.1".into()));
        app.set_loopback_ip("10.7.0.1").unwrap();
        assert_eq!((session::loopback_ip(), state::setting_text("device_ip")), ("10.7.0.1".into(), String::new()));
        over(app);
    }
}
