"""The sign-in a store goes on with by itself (apple/storelogin.py), against
an anisette server that reads an identifier as the public ones do: base64, of
which it takes the first 16 bytes.

    python3 -I tests/test_storelogin.py"""

import base64
import json
import os
import plistlib
import sys
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import helpers  # noqa: E402,F401

from sibootx import app as app_mod, catalog, courier, handoff, http, state  # noqa: E402
from sibootx.apple import accounts, anisette, gsa, storelogin  # noqa: E402

NEW, MAC, OTHER = "https://new.ani.sidestore.io", "https://mac-ani.jkcoxson.com", "https://ani.iloader.app"
ADV = {"client_info": "<Mac14,2> <Mac OS X;15.1;24B83> <x>", "user_agent": "akd"}


class Server:
    """Every anisette server at once, and SideStore's list of them."""

    def __init__(self, listed=(NEW, MAC)):
        self.listed, self.down, self.asked, self.lost = listed, set(), [], False

    @staticmethod
    def adi(identifier):
        return b"adi of " + base64.b64decode(identifier)[:16]

    def get(self, url, timeout=None):
        if url == gsa.SERVER_LIST:
            d = {"servers": [{"address": s, "kind": 2} for s in self.listed] + [{"address": "https://android", "kind": 0}]}
        elif url.endswith("/v3/client_info") and url[:-len("/v3/client_info")] not in self.down:
            d = ADV
        else:
            raise http.HttpError("down")
        return mock.Mock(status=200, ok=True, json=lambda: d)

    def post(self, url, json=None, timeout=None):
        server = url[:-len("/v3/get_headers")]
        self.asked.append((server, json["identifier"]))
        if server in self.down:
            raise http.HttpError("down")
        if self.lost or base64.b64decode(json["adi_pb"]) != self.adi(json["identifier"]):
            d = {"result": "GetHeadersError", "message": "ADI: -45061"}
        else:
            d = {"result": "Headers", "X-Apple-I-MD": "otp", "X-Apple-I-MD-M": self.adi(json["identifier"]).hex()}
        return mock.Mock(status=200, ok=True, json=lambda: d)

    def websocket(self, url, timeout=None):
        server, said = self, []

        class Socket:
            def next_text(self, timeout):
                step = ["GiveIdentifier", "GiveStartProvisioningData", "GiveEndProvisioningData", "ProvisioningSuccess"][
                    len(said)]
                adi = base64.b64encode(server.adi(said[0]["identifier"])).decode() if said else ""
                return json.dumps({"result": step, "cpim": "", "adi_pb": adi})

            def send_text(self, text):
                said.append(json.loads(text))

            def close(self):
                pass
        return Socket()


class Case(unittest.TestCase):
    def setUp(self):
        self.server, self.logins, self.tokens, self.refuse = Server(), [], 0, []

        def bag(gs, server, adv, claim, identity=None):
            gs.http, gs.anisette_lock, gs.recent, gs.bag = self.server, mock.MagicMock(), None, {}
            gs.anisette = identity or anisette.Anisette.for_claim(server, adv, claim)
            gs.info = gs.anisette.info

        def login_on(gs, email, password, ask):
            if self.refuse:
                raise self.refuse.pop(0)
            gs.headers()
            self.logins.append((gs.anisette.server, email, password))
            return gsa.Account(email, "adsid", "idms", b"sk", b"c", "Ann", "Bee", "token", int((time.time() + 9e6) * 1000))

        def app_token(gs, account):
            if self.refuse:
                raise self.refuse.pop(0)
            gs.headers()
            self.tokens += 1
            account.xcode_token, account.xcode_expiry_ms = "renewed", int((time.time() + 9e6) * 1000)

        for p in (mock.patch.object(gsa.GrandSlam, "__init__", bag), mock.patch.object(gsa, "login_on", login_on),
                  mock.patch.object(gsa, "app_token", app_token), mock.patch.object(gsa, "http_client", lambda: self.server),
                  mock.patch.object(gsa.GrandSlam, "plist_post", lambda *a: {}),
                  mock.patch.object(gsa.GrandSlam, "url", lambda gs, key: key),
                  mock.patch.object(http, "websocket", self.server.websocket),
                  mock.patch.object(app_mod.sources, "client", lambda: self.server)):
            p.start()
            self.addCleanup(p.stop)
        self.addCleanup(accounts._clear, storelogin.FILES + ("account.plist", "anisette-server", "team"))
        self.addCleanup(state.save_settings, {"anisette": "", "store_password": False, "store_sign_in": True})
        state.save_settings({"anisette": "", "store_password": False, "store_sign_in": True})

    def login(self, kind=storelogin.SIDESTORE):
        return storelogin.login("a@b.c", "pw", None, lambda s: None, self.server, kind)

    def main(self, server=NEW, claim=anisette.CURRENT_MAC):
        gs = gsa.GrandSlam(server, ADV, claim)
        gs.anisette.forget()
        gs.headers()
        return gs


class Numbers(Case):
    """Which serial number a new identity says, and what's done when Apple won't take it (SideInstaller 2.7.4)."""

    def setUp(self):
        super().setUp()
        self.asked, self.no = [], None

        def post(gs, url, body, extra=None):
            serial = extra.get("X-Apple-I-SRL-NO")
            self.asked.append(serial or "-")
            if self.no and serial:
                if isinstance(self.no, str):
                    raise RuntimeError(self.no)
                return {"Status": {"ec": self.no, "em": "no"}}
            return {"Status": {"ec": 0}, "spim": "c3BpbQ==", "ptm": "cHRt", "tk": "dGs="}
        p = mock.patch.object(gsa.GrandSlam, "plist_post", post)
        p.start()
        self.addCleanup(p.stop)

    def signed_in(self):
        gs = gsa.GrandSlam(NEW, ADV, anisette.CURRENT_MAC)
        gs.anisette.forget()
        self.addCleanup(gs.anisette.forget)
        return gs

    def offer(self, gs, identities):
        self.asked.clear()
        for _ in range(identities):
            gs.headers()
            gs.anisette.refuse()
        return self.asked[:]

    def test_none_is_said_once_apple_refuses_two_identities_with_it(self):
        own = anisette.SERIAL
        self.assertEqual(self.offer(self.signed_in(), 4), [own] * 4 + ["-"] * 4)
        self.assertEqual(self.offer(self.signed_in(), 1), [own] * 2, "the next sign-in starts with it again")
        # One from before says nothing about the number; neither does one the server lost.
        gs = self.signed_in()
        gs.headers()
        kept = gsa.GrandSlam(NEW, ADV, anisette.CURRENT_MAC)
        self.assertIsNotNone(kept.anisette.adi_pb)
        kept.anisette.refuse()
        self.assertEqual(kept.anisette.serial_refusals, 0)
        kept.headers()
        kept.anisette.forget()
        self.assertEqual(kept.anisette.serial_refusals, 0)

    def test_an_identity_says_what_it_was_made_with(self):
        for self.no, made_with in ((None, anisette.SERIAL), (-20101, "")):
            gs = self.signed_in()
            gs.headers()
            kept = gsa.GrandSlam(NEW, ADV, anisette.CURRENT_MAC)
            self.assertEqual((gs.anisette.made_with, kept.anisette.made_with), (made_with, made_with))
            store, _ = self.login()
            self.assertEqual(store.anisette.made_with, made_with)
            self.assertEqual(storelogin.resume("a@b.c", storelogin.SIDESTORE)[0].anisette.made_with, made_with)
        # From before it was kept: a store's had the one number, siboot X's own doesn't say.
        for path, key in ((state.path(storelogin.file_of(storelogin.SIDESTORE)), "serial"), (gs.anisette.state_path(), "serial")):
            with open(path, "rb") as f:
                d = plistlib.load(f)
            del d[key]
            state.write_private(path, plistlib.dumps(d))
        self.assertEqual(storelogin.resume("a@b.c", storelogin.SIDESTORE)[0].anisette.made_with, anisette.SERIAL)
        self.assertIsNone(gsa.GrandSlam(NEW, ADV, anisette.CURRENT_MAC).anisette.made_with)

    def test_an_identity_apple_wont_set_up_with_it_is_made_without(self):
        own = anisette.SERIAL
        for self.no in (-20101, "HTTP 503 from Apple: x"):
            # It may have been a passing error: the second is tried with it again, the third isn't.
            self.assertEqual(self.offer(self.signed_in(), 3), [own, "-", "-", own, "-", "-", "-", "-"])
        for self.no in ("HTTP 429 from Apple: x", "couldn't connect"):
            self.asked.clear()
            with self.assertRaisesRegex(RuntimeError, self.no):
                self.signed_in().headers()
            self.assertEqual(self.asked, [own], self.no)

    def test_what_apple_says_is_reported_and_not_blamed_on_the_server(self):
        self.no = -20101
        gs = self.signed_in()
        with mock.patch.object(anisette.Anisette, "own_serial", lambda a: "C02ABCDEFGHJ"):    # set by hand: never dropped
            with self.assertRaisesRegex(anisette.TurnedDown, r"^Apple turned down a new anisette identity \(-20101 no\)$"):
                gs.headers()
        self.assertEqual((self.asked, gs.anisette.serial_refusals), (["C02ABCDEFGHJ"], 0))

    def test_this_iphones_engine_does_the_same(self):
        class Adi:
            def __init__(self, daemon, host, pb=None):
                pass
            __enter__ = lambda self: self
            __exit__ = lambda self, *a: None
            start_provisioning = lambda self, spim: (b"cpim", 1)
            finish_provisioning = lambda self, *a: None
            passwords = lambda self: (b"machine", b"password")
            state = lambda self: b"state"
        own = anisette.SERIAL
        for name, value in (("Adi", Adi),):
            p = mock.patch.object(anisette.macadi, name, value)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch.object(anisette, "apple_daemon", lambda: b"")
        p.start()
        self.addCleanup(p.stop)
        a, gs = anisette.OnDevice(), gsa.GrandSlam(NEW, ADV, anisette.CURRENT_MAC)
        gs.anisette = a
        self.addCleanup(anisette.forget_identities, True)
        self.assertEqual(self.offer(gs, 3), [own] * 4 + ["-"] * 2)
        gs.anisette = anisette.OnDevice()
        self.no = -20101
        host = gs.anisette.host
        self.assertEqual(self.offer(gs, 1), [own, "-", "-"])
        self.assertNotEqual(gs.anisette.host, host)
        gs.anisette = anisette.OnDevice()
        gs.anisette.config = {"customSerialNumber": "C02ABCDEFGHJ"}
        with self.assertRaises(anisette.TurnedDown):
            gs.headers()
        self.no = None
        self.assertEqual(self.offer(gs, 3), ["C02ABCDEFGHJ"] * 6)


class StoreSignIn(Case):
    def test_sidestore_can_show_the_identity_it_is_given(self):
        gs, account = self.login()
        a = gs.anisette
        self.assertEqual(self.logins, [(NEW, "a@b.c", "pw")])
        # As SideStore 0.7.0 asks (RemoteAnisetteDataProvider): the 16 bytes in hex, with the adi.pb from its Keychain.
        shown = self.server.post(NEW + "/v3/get_headers", json={
            "identifier": a.keychain_id.hex(), "adi_pb": base64.b64encode(a.adi_pb).decode()}).json()
        self.assertEqual(shown["X-Apple-I-MD-M"], gs.headers().machine_id)
        self.assertEqual(gs.info["client_info"], handoff.SIDESTORE_CLIENT_INFO)
        self.assertIsNone(gsa.saved_route(), "siboot X's own sign-in is as it was")

    def test_madeira_shows_it_in_base64(self):
        gs, _ = self.login(storelogin.MADEIRA)
        self.assertEqual(gs.anisette.wire(), base64.b64encode(gs.anisette.keychain_id).decode())

    def test_siboot_xs_own_sign_in_does_not_fit_one_shown_otherwise(self):
        self.assertFalse(storelogin.fits(self.main(), storelogin.SIDESTORE, self.server))
        self.assertTrue(storelogin.fits(self.main(), storelogin.MADEIRA, self.server))
        # A server that takes an identifier as it's written, whatever its letters, would.
        with mock.patch.object(Server, "adi", staticmethod(lambda i: b"one")):
            self.assertTrue(storelogin.fits(self.main(), storelogin.SIDESTORE, self.server))
            self.assertFalse(storelogin.fits(self.main(OTHER), storelogin.SIDESTORE, self.server), "not on its list")
            self.assertFalse(storelogin.fits(self.main(claim=anisette.ADVERTISED), storelogin.SIDESTORE, self.server))
        phone = mock.Mock()
        phone.anisette.server = anisette.ON_DEVICE
        for kind in (storelogin.SIDESTORE, storelogin.MADEIRA):
            self.assertFalse(storelogin.fits(phone, kind, self.server))

    def test_the_next_server_when_one_is_down(self):
        self.server.down.add(NEW)
        self.assertEqual(self.login()[0].anisette.server, MAC)

    def test_kept_and_renewed_without_a_password(self):
        gs, _ = self.login()
        again, account = storelogin.resume("A@b.c", storelogin.SIDESTORE)
        self.assertEqual((account.xcode_token, self.tokens), ("token", 0))
        self.assertEqual(again.anisette.keychain_id, gs.anisette.keychain_id)
        self.assertEqual(again.headers().machine_id, gs.headers().machine_id)
        self.assertIsNone(storelogin.resume("other@b.c", storelogin.SIDESTORE))
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.MADEIRA))
        account.xcode_expiry_ms = int((time.time() + 3600) * 1000)
        storelogin.save(storelogin.SIDESTORE, again, account)
        self.assertEqual(storelogin.resume("a@b.c", storelogin.SIDESTORE)[1].xcode_token, "renewed")
        self.assertEqual(storelogin.resume("a@b.c", storelogin.SIDESTORE)[1].xcode_token, "renewed")
        self.assertEqual((self.tokens, len(self.logins)), (1, 1))

    def ending(self):
        gs, account = self.login()
        account.xcode_expiry_ms = 1
        storelogin.save(storelogin.SIDESTORE, gs, account)

    def test_one_apple_ended_is_forgotten_and_one_out_of_reach_is_not(self):
        there = lambda: os.path.exists(state.path(storelogin.file_of(storelogin.SIDESTORE)))
        self.ending()
        self.refuse = [gsa.Other("no network")]
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        self.assertTrue(there())
        self.server.lost = True         # another identity in its place wouldn't go with its token
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        self.server.lost = False
        self.refuse = [gsa.TokenRefused("no")]
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        self.assertFalse(there())

    def test_it_goes_with_its_apple_id(self):
        self.main()
        gsa.Account("a@b.c", "1", "t").save()
        self.login()
        accounts.change_to("other@b.c")
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        accounts.change_to("a@b.c")
        self.assertIsNotNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        accounts.forget("a@b.c")
        self.assertIsNone(storelogin.resume("a@b.c", storelogin.SIDESTORE))
        accounts.forget_all()


class Asking(Case):
    def app(self, *answers):
        app, self.asked, answers = app_mod.App(), [], list(answers)

        def ask(kind, title, message="", *a, **more):
            self.asked.append((kind, title, message))
            return answers.pop(0)
        app.ask = ask
        phone = mock.Mock()
        phone.anisette.server = anisette.ON_DEVICE
        return app, (phone, gsa.Account("a@b.c", "adsid", "idms"))

    def test_asked_once_and_not_the_next_time(self):
        app, apple = self.app(True, {"email": "a@b.c", "password": "pw"})
        choice = courier.Choice(True, lambda: app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"), None)
        self.assertEqual(choice.takes(catalog.SIDESTORE, True), (True, True))
        self.assertEqual(choice.takes(catalog.SIDESTORE, True), (True, True), "signed again: not asked again")
        self.assertEqual([k for k, _, _ in self.asked], ["confirm", "signin"])
        team, cert = mock.Mock(id="T"), mock.Mock(machine_id="M")
        with mock.patch.object(app_mod.p12, "pkcs12", lambda *a: b"p12"), mock.patch.object(app, "portal"):
            s = app.sign_in_handoff(apple, team, cert, True, choice)
        self.assertEqual((s.token, s.anisette_servers[0], s.password, s.anisette_serial),
                         ("token", NEW, "", anisette.SERIAL))
        self.assertEqual(s.anisette_adi_pb, choice.sign_in[0].anisette.adi_pb)
        app, apple = self.app()
        self.assertIsNotNone(app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"))

    def test_a_password_typed_already_is_not_asked_again(self):
        app, apple = self.app(True)
        app.typed = ("a@b.c", "pw")
        self.assertIsNotNone(app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"))

    def test_not_now_leaves_the_store_to_ask(self):
        app, apple = self.app(None)
        choice = courier.Choice(True, lambda: app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"), None)
        self.assertEqual(choice.takes(catalog.SIDESTORE, True), (False, True))
        self.assertEqual((self.logins, app.store_note), ([], ""))

    def test_a_wrong_password_and_a_sign_in_that_fails(self):
        app, apple = self.app(True, {"password": "bad"}, {"password": "pw"})
        self.refuse = [gsa.WrongPassword("-20101 no")]
        self.assertIsNotNone(app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"))
        self.assertIn("-20101", self.asked[-1][2])
        storelogin.forget(storelogin.SIDESTORE)
        app, apple = self.app(True, {"password": "pw"})
        self.refuse = [gsa.Stop("locked")]
        self.assertIsNone(app.store_sign_in(apple, storelogin.SIDESTORE, "SideStore"))
        self.assertIn("locked", app.store_note)

    def test_altstore_gets_the_password_only_when_told(self):
        checked = []
        with mock.patch.object(gsa, "srp_login", lambda gs, email, password: checked.append(password)):
            app, apple = self.app(None)
            app.typed = ("a@b.c", "pw")
            self.assertEqual(app.password_for(apple, "AltStore"), "")
            app, apple = self.app(True, {"password": "pw"})
            self.assertEqual((app.password_for(apple, "AltStore"), checked), ("pw", ["pw"]))
            state.save_settings({"store_password": True})
            app, apple = self.app()
            app.typed = ("a@b.c", "pw")
            self.assertEqual(app.password_for(apple, "AltStore"), "pw")


class Settings(unittest.TestCase):
    def test_sidestore_asks_the_server_of_its_identity(self):
        prefs = {"menuAnisetteURL": MAC, "customAnisetteClientInfo": "<iMac> <Mac OS X;12.0;1> <x>"}
        handoff.sidestore_anisette(prefs, NEW, "")
        self.assertEqual(prefs, {"menuAnisetteURL": NEW, "customAnisetteClientInfo": handoff.SIDESTORE_CLIENT_INFO,
                                 "customAnisetteUserAgent": handoff.SIDESTORE_USER_AGENT, "useOnDeviceAnisette": False,
                                 "disableAnisetteRotation": True})
        self.assertEqual(handoff.sidestore_anisette(prefs, NEW, ""), [])
        self.assertEqual(handoff.SIDESTORE_CLIENT_INFO, anisette.CURRENT_MAC_CLIENT_INFO)


if __name__ == "__main__":
    unittest.main()
