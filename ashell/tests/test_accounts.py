"""Several Apple IDs (iLoader X's Settings › Account): each one's sign-in,
team, key and anisette identities kept apart, one in use, and a refresh that
signs in with the one whose team signed the app.

    python3 -m unittest tests.test_accounts"""

import os
import sys
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from case import Case  # noqa: E402
from helpers import identity  # noqa: E402
from sibootx import app as app_mod, install, state  # noqa: E402
from sibootx.apple import accounts, anisette, gsa, portal  # noqa: E402
from sibootx.device import services  # noqa: E402

FRESH = int((time.time() + 86400) * 1000)
A, B = "ann@example.com", "bob@example.com"
ANN, BOB = portal.Team("TEAMANN111", "Ann", "", True), portal.Team("TEAMBOB222", "Bob", "", False)


def put(name, text):
    state.write_private(state.path(name), text)


def sign_in(email, token="t"):
    gsa.Account(email, xcode_token=token, xcode_expiry_ms=FRESH).save()


class Store(Case):
    def test_each_ones_files_go_and_come_back_with_it(self):
        sign_in(A, "ann's")
        put("team", "%s\nAnn\nfree" % ANN.id)
        put("signing-key.der", "key 1")
        put("anisette-server", "https://one.example\nadvertised")
        put("anisette-one.example-12345678.plist", "identity 1")
        put("settings.json", "{}")
        self.assertEqual(accounts.saved(), [{"email": A, "team": ANN.id, "team_name": "Ann", "free": True}])
        # Another starts with the key and the identities siboot X has, and with no team.
        accounts.change_to(B)
        self.assertEqual((accounts.in_use(), state.read_text("team"), state.read_text("signing-key.der"),
                          state.read_text("anisette-one.example-12345678.plist")), ("", "", "key 1", "identity 1"))
        sign_in(B, "bob's")
        put("signing-key.der", "key 2")
        os.remove(state.path("anisette-one.example-12345678.plist"))
        put("anisette-two.example-12345678.plist", "identity 2")
        self.assertEqual([a["email"] for a in accounts.saved()], [A, B])
        self.assertFalse(any("ann" in f or "bob" in f for f in os.listdir(state.path("accounts"))))
        accounts.change_to(A)
        self.assertEqual((gsa.Account.load().xcode_token, state.read_text("signing-key.der"), accounts.team_of()[0]),
                         ("ann's", "key 1", ANN.id))
        self.assertEqual(state.read_text("anisette-one.example-12345678.plist"), "identity 1")
        self.assertFalse(os.path.exists(state.path("anisette-two.example-12345678.plist")))
        self.assertTrue(os.path.exists(state.path("settings.json")))
        accounts.change_to(B)
        self.assertEqual((gsa.Account.load().xcode_token, state.read_text("signing-key.der")), ("bob's", "key 2"))

    def test_signed_out_and_back_in(self):
        sign_in(A)
        put("signing-key.der", "key 1")
        accounts.change_to(B)
        sign_in(B)
        put("signing-key.der", "key 2")
        accounts.forget(B)
        self.assertEqual((accounts.in_use(), [a["email"] for a in accounts.saved()]), (A, [A]))
        self.assertEqual(state.read_text("signing-key.der"), "key 1")
        accounts.change_to(B)
        self.assertEqual((accounts.in_use(), state.read_text("signing-key.der")), ("", "key 2"))
        accounts.change_to(A)
        accounts.forget(A)
        self.assertEqual((accounts.saved(), accounts.in_use()), ([], ""))

    def test_the_engine_changed_while_one_waited(self):
        sign_in(A, "servers'")
        accounts.change_to(B)
        sign_in(B)
        self.patch(anisette, "on_device", lambda: True)
        accounts.swap_engine()
        self.assertEqual((gsa.Account.load(), accounts.in_use()), (None, B))      # waits with the other engine
        accounts.change_to(A)
        self.assertEqual((gsa.Account.load(), accounts.in_use()), (None, A))
        self.patch(anisette, "on_device", lambda: False)
        accounts.swap_engine()
        self.assertEqual(gsa.Account.load().xcode_token, "servers'")

    def test_closed_halfway(self):
        sign_in(A)
        accounts.change_to(B)
        sign_in(B)
        accounts.change_to(A)
        accounts.go_back(A)         # and Bob signs his apps
        accounts.change_to(B)
        accounts.recover()
        self.assertEqual(accounts.in_use(), A)
        self.assertEqual(state.read_text(accounts.BACK), "")
        os.remove(state.path("account.plist"))
        accounts.recover()
        self.assertIn(accounts.in_use(), (A, B))
        self.assertEqual(len(accounts.saved()), 2)


class SignedIn(Case):
    """Ann, on her free team, and Apple stood in for."""

    def setUp(self):
        super().setUp()
        sign_in(A)
        put("team", "%s\nAnn\nfree" % ANN.id)
        self.siboot = app_mod.App()
        self.logins = []

        def login(email, password, ask, status, client):
            if password != "right":
                raise gsa.WrongPassword("Apple rejected the email or password")
            self.logins.append(email)
            return None, gsa.Account(email, xcode_token="t", xcode_expiry_ms=FRESH)

        self.patch(gsa, "login", login)
        self.patch(gsa, "resume", lambda: (None, gsa.Account.load()))
        self.patch(app_mod.App, "portal", lambda a, apple: mock.Mock(
            teams=lambda: [ANN if apple[1].email == A else BOB]))

    def answer(self, reply):
        q = self.until(lambda: self.siboot.snapshot()["question"], "the question")
        self.siboot.answer(q["id"], reply)
        return q

    def shown(self):
        s = self.siboot.snapshot()
        return s["account"]["email"], [(a["email"], a["team"]) for a in s["accounts"]]

    def add(self, email="Bob@example.com ", password="right"):
        self.assertEqual(self.act("account_add"), {"ok": True})
        q = self.answer({"email": email, "password": password})
        self.assertEqual((q["kind"], q["email"], q["only"]), ("signin", "", False))
        return self.ended()


class Page(SignedIn):
    def test_add_switch_and_sign_out(self):
        both = [(A, ANN.id), (B, BOB.id)]
        self.assertEqual(self.shown(), (A, both[:1]))
        self.assertEqual(self.add()["result"], "Signed in as bob@example.com.")
        self.assertEqual((self.shown(), self.siboot.snapshot()["account"]["free"]), ((B, both), False))
        self.siboot.i["certs"] = ["Bob's"]
        self.assertEqual(self.act("account_use", email=A), {"ok": True})
        self.assertEqual(self.shown(), (A, both))
        self.assertIsNone(self.siboot.snapshot()["certs"], "that was the other one's list")
        self.assertEqual(self.siboot.apple()[1].email, A)
        self.act("account_use", email=B)
        self.assertEqual(self.siboot.apple()[1].email, B)
        self.siboot = app_mod.App()
        self.assertEqual(self.shown(), (B, both))
        self.act("sign_out", email=B)
        self.assertEqual(self.shown(), (A, both[:1]))
        self.assertFalse(self.act("account_use", email=B)["ok"])
        self.act("sign_out")
        self.assertEqual(self.shown(), ("", []))

    def test_one_that_isnt_in_use_is_signed_out(self):
        self.add()
        self.act("sign_out", email=A)
        self.assertEqual(self.shown(), (B, [(B, BOB.id)]))

    def test_a_wrong_password_changes_nothing(self):
        self.assertIn("rejected", self.add(password="wrong")["error"])
        self.assertEqual(self.shown(), (A, [(A, ANN.id)]))
        self.assertEqual(self.siboot.apple()[1].email, A)

    def test_another_one_typed_at_a_sign_in_is_added(self):
        """Before, it took over the first one's files, and its team."""
        def expired():
            raise RuntimeError("the sign-in expired")

        self.patch(gsa, "resume", expired)
        self.siboot.spawn_task("certs", "Loading", lambda a: a.apple()[1].email)
        self.assertEqual(self.answer({"email": B, "password": "right"})["email"], A)
        self.assertEqual(self.ended()["result"], B)
        self.assertEqual(self.shown(), (B, [(A, ANN.id), (B, "")]))
        # A refresh asks for the one that signed the app, whatever is typed.
        def job(a):
            with a.signed_in_as(A):
                return a.apple()[1].email
        self.siboot.spawn_task("certs", "Loading", job)
        self.assertTrue(self.answer({"email": "x@example.com", "password": "right"})["only"])
        self.assertEqual((self.ended()["result"], self.logins[-1]), (A, A))
        self.assertEqual(self.shown()[0], B, "still the one in use")

    def test_a_new_identity_leaves_nothing_of_the_old_sign_in(self):
        self.add()
        put("signing-key.der", "key 2")
        put("anisette-one.example-12345678.plist", "identity")
        self.act("account_use", email=A)
        self.act("account_use", email=B)
        self.siboot.reset_anisette_identity(True)
        self.assertEqual(self.shown(), ("", [(A, ANN.id)]))
        self.act("account_use", email=A)
        accounts.change_to(B)
        self.assertEqual((accounts.in_use(), state.read_text("signing-key.der"),
                          state.read_text("anisette-one.example-12345678.plist")), ("", "key 2", ""))

    def test_a_reset_forgets_them_all(self):
        self.add()
        self.siboot.reset()
        self.assertEqual((self.shown(), accounts.saved()), (("", []), []))


class Refresh(SignedIn):
    """Each app with the Apple ID whose team signed it."""

    def setUp(self):
        super().setUp()
        self.add()
        self.act("account_use", email=A)
        self.done, self.shared = [], []
        self.patch(app_mod.App, "device_for_tool", lambda a: mock.Mock())
        self.patch(app_mod.App, "load_apps", lambda a: "")
        self.patch(services, "installed_apps", lambda s: [])
        ident, _, _ = identity()
        sh = mock.Mock(cert=portal.DevCert(ident.leaf, ident.key, "S", "M"))
        self.patch(install, "shared", lambda ctx: self.shared.append(ctx.team.id) or sh)
        self.patch(install, "quick_plans", lambda sh, todo, ent: [mock.Mock(entry=e, why="") for e in todo])
        self.patch(install, "fetch_quick", lambda ctx, sh, plans: ctx.team.id)
        self.patch(install, "install_quick", lambda s, plans, team, status: [
            self.done.append((p.entry.name, team)) or ("ok", 1900000000) for p in plans])
        install.save([install.Installed(bundle_id="com.a.%s" % n, original_id="com.a", name=n, team=team)
                      for n, team in (("One", ANN.id), ("Two", BOB.id), ("Three", ANN.id), ("Old", ""))])

    def refresh(self, only=None):
        self.siboot.spawn_task("apps", "Refreshing", lambda a: a.refresh(only))
        return self.ended()

    def test_each_with_its_own(self):
        self.assertEqual(self.refresh()["error"], "")
        self.assertEqual(sorted(self.done), [("Old", ANN.id), ("One", ANN.id), ("Three", ANN.id), ("Two", BOB.id)])
        self.assertEqual(sorted(self.shared), [ANN.id, BOB.id], "one sign-in for each")
        self.assertEqual(self.shown()[0], A)
        self.assertEqual(self.siboot.only, "")
        self.done.clear()
        self.refresh("com.a.Two")
        self.assertEqual((self.done, self.shown()[0]), ([("Two", BOB.id)], A))

    def test_one_that_cant_sign_in_doesnt_stop_the_others(self):
        def resume():
            if accounts.in_use() == B:
                raise gsa.Other("no answer")
            return None, gsa.Account.load()

        self.siboot.apple_pair = None
        self.patch(gsa, "resume", resume)
        self.siboot.spawn_task("apps", "Refreshing", lambda a: a.refresh())
        self.assertTrue(self.answer({"password": "wrong"})["only"])
        error = self.ended()["error"]
        self.assertTrue(error.startswith("Refreshed 3 of 4. Two: "), error)
        self.assertEqual({n for n, _ in self.done}, {"One", "Three", "Old"})
        self.assertEqual(self.shown()[0], A)

    def test_an_app_is_signed_again_by_its_own(self):
        entry = install.installed()[1]
        entry.ipa = state.path("two.ipa")
        put("two.ipa", "PK")
        install.save([entry])
        used = []
        self.patch(app_mod.App, "_sign_again", lambda a, e: used.append(a.team(a.apple()).id) or "ok")
        self.siboot.spawn_task("apps", "Signing", lambda a: a.sign_again(entry.bundle_id))
        self.assertEqual((self.ended()["error"], used, self.shown()[0]), ("", [BOB.id], A))


if __name__ == "__main__":
    unittest.main()
