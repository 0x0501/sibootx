"""The commands of commands.py, for the terminal and Shortcuts: each through a
running siboot X (its page's own address) and with none running.

    python3 -m unittest tests.test_commands"""

import base64
import contextlib
import io
import os
import sys
import threading
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from case import Case  # noqa: E402
from sibootx import app as app_mod, commands, location, main, maps, state, web  # noqa: E402

GPX = b"""<gpx><trk><trkseg><trkpt lat="45" lon="9"/><trkpt lat="45.001" lon="9"/></trkseg></trk></gpx>"""


class Commands(Case):
    def setUp(self):
        super().setUp()
        for name in ("places.json", "running"):
            with contextlib.suppress(OSError):
                os.remove(state.path(name))
        self.told = []

        def ask(x, r):
            self.told.append(r)
            x.at = tuple(r.get("at") or (45.0, 9.0))
            return "Location set."

        def reset(x):
            x.at = None
            return "Location reset."

        self.patch(location.Location, "ask", ask)
        self.patch(location.Location, "set", lambda x, at, name="", how=None: ask(x, {"at": at, "name": name}))
        self.patch(location.Location, "move", lambda x, at, name="": None)
        self.patch(location.Location, "reset", reset)
        self.patch(main, "loopback", lambda on: None)
        self.patch(main.held, "start", lambda: None)

    def serve(self):
        self.siboot = app_mod.App()
        running = main.Running(main.free_port(None), "k" * 32)
        server = web.Web(self.siboot, running.port, running.key, lambda: None)
        server.start()
        self.addCleanup(server.stop)
        running.save()

    def typed(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = main.main(list(argv))
        return code, out.getvalue().strip()

    def test_places(self):
        for running in (False, True):
            if running:
                self.serve()
            self.assertEqual(self.typed("places"), (0, "No saved places."))
            self.assertEqual(self.typed("places", "add", "Home", "45.5,", "9.25"), (0, "Saved Home."))
            self.assertIn("Home: 45.5", self.typed("places")[1])
            self.assertEqual(self.typed("places", "remove", "home"), (0, "Removed Home."))
            self.assertEqual(self.typed("places", "remove", "home"), (1, "There's no saved place called home."))
        self.assertEqual(self.typed("places", "add", "Home")[0], 2)

    def test_a_location_through_the_running_one(self):
        self.serve()
        self.assertEqual(self.typed("location"), (0, commands.OWN))
        self.typed("places", "add", "Home", "45.5, 9.25")
        self.assertEqual(self.typed("location", "home"), (0, "Location set."))
        self.assertIn("(Home)", self.typed("location")[1])
        self.assertEqual(self.typed("route", "to", "46,", "9"), (0, "Location set."))
        self.assertEqual((self.told[-1]["do"], self.told[-1]["mode"], self.told[-1]["at"]), ("travel", "walk", [46, 9]))
        self.assertEqual(self.typed("location", "reset"), (0, commands.OWN))
        code, said = self.typed("route", "to", "46, 9")
        self.assertEqual((code, "set a location first" in said), (1, True))

    def test_a_location_held_by_the_command(self):
        """With no siboot X running, until another command gives it back."""
        got = []
        t = threading.Thread(target=lambda: got.append(commands.run(["location", "45,", "9"], None)), daemon=True)
        with contextlib.redirect_stdout(io.StringIO()):
            t.start()
            there = self.until(lambda: (lambda r: r if r and r.answers() else None)(main.Running.load()), "its address")
            self.assertTrue(t.is_alive())
            self.assertEqual(commands.run(["location", "reset"], there), 0)
            t.join(5)
        self.assertEqual((got, t.is_alive()), ([0], False))
        self.assertFalse(there.answers())

    def test_a_place_the_map_finds(self):
        self.serve()
        self.patch(maps, "search", lambda text: [{"at": [48.0, 2.0], "name": "Paris", "where": "France"}]
                   if text == "paris" else [])
        self.assertEqual(self.typed("location", "paris")[0], 0)
        self.assertEqual((self.told[-1]["at"], self.told[-1]["name"]), ([48.0, 2.0], "Paris, France"))
        self.assertIn("the map knows none", self.typed("location", "nowhere")[1])

        def refuse(text):
            raise maps.MapError("The map didn't answer")
        self.patch(maps, "search", refuse)
        self.assertEqual(self.typed("location", "rome"), (1, "Can't set the location: the map didn't answer"))

    def test_a_route_in_a_file_named_from_where_it_was_typed(self):
        self.serve()
        with open(state.path("my way.gpx"), "wb") as f:
            f.write(GPX)
        before = os.getcwd()
        self.addCleanup(os.chdir, before)
        os.chdir(state.home())
        self.assertEqual(self.typed("route", "my way.gpx", "cycle")[0], 0)
        self.assertEqual((self.told[-1]["speed"], base64.b64decode(self.told[-1]["data"])), ("cycle", GPX))
        self.assertIn("There's no file", self.typed("route", "other.gpx")[1])
        for wrong in (["route"], ["route", "from", "a"], ["route", "from", "to", "b"], ["pairing"], ["devmode", "x"],
                      ["loopback", "x"]):
            self.assertEqual(self.typed(*wrong)[0], 2, wrong)

    def test_the_iphones(self):
        self.patch(app_mod.App, "developer_mode", lambda a, on: "Shown." if not on else self.fail("turned on"))
        self.patch(app_mod.App, "write_pairing", lambda a, only=None: "Written.")
        self.patch(app_mod.App, "check_loopback", lambda a: a.i["device"].update(vpn=True))
        self.patch(app_mod.App, "import_pairing", lambda a, data, name="", for_direct=False: (
            None, "%s: %s" % (name, base64.b64decode(data).decode())))
        self.patch(app_mod.App, "pairing_file", staticmethod(lambda: {"name": "rp.plist", "data": base64.b64encode(b"p").decode()}))
        with open(state.path("in.plist"), "w") as f:
            f.write("x")
        for running in (False, True):
            if running:
                self.serve()
            self.assertEqual(self.typed("devmode"), (0, "Shown."))
            self.assertEqual(self.typed("pairing", "apps"), (0, "Written."))
            self.assertEqual(self.typed("loopback"), (0, "on"))
            self.assertEqual(self.typed("pairing", "import", state.path("in.plist")), (0, "in.plist: x"))
            code, said = self.typed("pairing", "save", state.home())
            self.assertEqual((code, said.startswith("Saved rp.plist.")), (0, True), said)
            os.remove(state.path("rp.plist"))
        self.assertIn("There's no folder", self.typed("pairing", "save", "/nowhere/at/all")[1])

    def test_the_usage_fits_the_smallest_iphone(self):
        self.assertLessEqual(max(map(len, main.USAGE.splitlines())), main.COLUMNS)


if __name__ == "__main__":
    unittest.main()
