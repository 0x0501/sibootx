"""Settings › Crash logs and the sound effects.

    python3 -I tests/test_crashes.py"""

import base64
import json
import os
import re
import sys
import time
import unittest
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from case import Case  # noqa: E402
from sibootx import app as app_mod, crashes, doctor, sounds, state  # noqa: E402
from sibootx.device import services  # noqa: E402


def ips(**more):
    """A report as iOS writes them: a line of JSON, then the rest."""
    head = {"app_name": "SideStore", "app_version": "0.6.2", "bug_type": "309", "os_version": "iPhone OS 26.3 (23D127)"}
    body = {"procName": "SideStore", "modelCode": "iPhone17,3", "crashReporterKey": "abc123",
            "exception": {"type": "EXC_CRASH", "signal": "SIGABRT"},
            "termination": {"namespace": "SIGNAL", "indicator": "Abort trap: 6"},
            "asi": {"libsystem_c.dylib": ["abort() called for me@example.com"]}, "faultingThread": 1,
            "usedImages": [{"name": "SideStore"}, {"name": "libsystem_kernel.dylib"}],
            "lastExceptionBacktrace": [{"imageIndex": 0, "imageOffset": 77}],
            "threads": [{"frames": []}, {"queue": "main", "frames": [
                {"imageIndex": 1, "imageOffset": 40, "symbol": "__pthread_kill", "symbolLocation": 8},
                {"imageIndex": 9, "imageOffset": 5}]}]}
    body.update(more)
    return (json.dumps(head) + "\n" + json.dumps(body, indent=2)).encode()


def name(process, days_ago, n=0):
    return "%s-%s.ips" % (process, time.strftime("%Y-%m-%d-%H%M%S", time.localtime(time.time() - days_ago * 86400 - n)))


class Crashes(Case):
    def test_which_are_read(self):
        new = [name("SideStore", 1, n) for n in range(5)]
        paths = new + ["Retired/" + new[0], name("SideStore", 40), name("Safari", 1), "junk.ips", "Retired/" + name("LiveProcess", 2),
                       name("a-Shell", 3), name("iLoaderX", 4), name("MyEmu", 5), "SideStore-2026-99-99-999999.ips"]
        self.assertEqual(crashes.pick(paths, ["My Emu"]), new[:3] + [paths[9], paths[10], paths[11], paths[12]])
        self.assertEqual(crashes.parse(new[0].replace(".ips", ".000.ips.synced"))[0], "SideStore")

    def test_what_one_says(self):
        c = crashes.kept(name("SideStore", 1), ips())
        self.assertEqual(c["why"], "EXC_CRASH (SIGABRT)")
        self.assertEqual(c["brief"].split("\n"), [
            "EXC_CRASH (SIGABRT)", "SideStore 0.6.2 · iPhone OS 26.3 (23D127) · iPhone17,3", "Ended: SIGNAL Abort trap: 6",
            "abort() called for m***@example.com", "Exception:", " 0  SideStore  + 77", "Thread 1 (main):",
            " 0  libsystem_kernel.dylib  __pthread_kill + 8", " 1  ?  + 5"])
        self.assertNotIn("abc123", c["text"])
        self.assertEqual(json.loads(c["text"].split("\n", 1)[1])["crashReporterKey"], "[hidden]")

    def test_one_in_another_form(self):
        for data in (b"Incident Identifier: 1\n\nHardware Model: iPhone\n", b"", b"{}\n[]", b"{}\n{\"threads\": 5, \"faultingThread\": 0}",
                     b"\xff\xfe{", ips(threads=[None], faultingThread=0, usedImages=None, exception="x", termination=None, asi=[1])):
            self.assertTrue(crashes.brief(crashes.kept(name("Madeira", 1), data)["text"]))

    def found(self):
        path = name("SideStore", 1)
        self.patch(app_mod.App, "device_for_tool", lambda a: "session")
        self.patch(services, "crash_reports", lambda s, pick, most: [(p, ips()) for p in pick([path, "other"])])
        self.siboot.spawn_task("crashes", "Looking", lambda a: a.find_crashes())
        self.assertEqual(self.ended()["error"], "")
        return path

    def test_found_shown_and_sent(self):
        path = self.found()
        self.assertEqual([(c["app"], c["name"], c["why"]) for c in self.siboot.snapshot()["crashes"]],
                         [("SideStore", path, "EXC_CRASH (SIGABRT)")])
        log = self.siboot.crash_log(path)
        self.assertEqual(log["file"]["name"], path + ".txt")
        self.assertIn(b"__pthread_kill", base64.b64decode(log["file"]["data"]))
        with self.assertRaises(app_mod.Failure):
            self.siboot.crash_log("../x")
        self.patch(doctor, "report", lambda app, checks: "siboot X\n--- last log lines ---\n" + "a line\n" * 900)
        for kind, there in (("bug", True), ("idea", False)):
            url, whole, cut = doctor.issue(self.siboot, kind, "", "It quit", True, self.siboot.crash_logs, words=[])
            self.assertLessEqual(len(url), doctor.URL_LIMIT)
            body = urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)["body"][0]
            self.assertEqual("SideStore crash" in body and "__pthread_kill" in body, there)
            self.assertEqual("SideStore crash" in whole, there)

    def test_forgotten_with_the_rest(self):
        self.found()
        self.siboot.reset()
        self.assertEqual((self.siboot.crash_logs, self.siboot.snapshot()["crashes"]), ([], None))


class ObjC:
    def __init__(self, category):
        self.category, self.pools = category, 0

    def pool(self):
        self.pools += 1

    def drain(self, pool):
        self.pools -= 1

    def cls(self, name):
        return name

    def call(self, restype, obj, selector, *args):
        return self.category if selector == "category" else obj

    def text(self, string):
        return string


class Libc:
    """notify(3) with the ringer's state (None: it can't be asked)."""

    def __init__(self, ringer):
        self.ringer = ringer

    def notify_register_check(self, name, token):
        return 1 if self.ringer is None else 0

    def notify_get_state(self, token, state):
        state._obj.value = self.ringer
        return 0


class Box:
    def __init__(self):
        self.played = []

    def AudioServicesPlaySystemSound(self, number):
        self.played.append(number)


class Sounds(Case):
    def player(self, category, ringer=0):
        p = sounds.Player.__new__(sounds.Player)
        p.o, p.box, p.libc, p.ringer, p.ids = ObjC(category), Box(), Libc(ringer), None, {"tap": 7}
        self.patch(sounds, "_player", p)
        return p

    def test_silent_mode_mutes_them(self):
        for category, ringer, played in (("AVAudioSessionCategorySoloAmbient", 0, [7]), ("AVAudioSessionCategoryPlayback", 1, [7]),
                                         ("AVAudioSessionCategoryPlayback", 0, []), ("AVAudioSessionCategoryPlayback", None, [])):
            p = self.player(category, ringer)
            sounds.play("tap")
            sounds.play("nothing")
            self.assertEqual((p.box.played, p.o.pools), (played, 0))

    def test_turned_off(self):
        p = self.player("AVAudioSessionCategoryAmbient")
        self.assertTrue(self.siboot.snapshot()["sounds"])
        state.save_settings({"sounds": False})
        sounds.play("tap")
        self.assertEqual(p.box.played, [])

    def test_elsewhere_the_page_plays_them(self):
        sounds.prepare()
        self.assertFalse(self.siboot.snapshot()["sounds"])
        with open(os.path.join(os.path.dirname(sounds.__file__), "web.html"), encoding="utf-8") as f:
            page = f.read()
        drawn = page[page.index("const SOUNDS = "):page.index("function drawSound")]
        self.assertEqual(re.findall(r"^    (\w+): \[", drawn, re.M), list(sounds.SOUNDS))
        for notes, _, length, peak in sounds.SOUNDS.values():
            self.assertIn("%s, %s]" % (("%g" % length).lstrip("0"), ("%g" % peak).lstrip("0")), drawn)

    def test_the_files(self):
        self.patch(sounds, "SOUNDS", {k: sounds.SOUNDS[k] for k in ("tap", "press")})
        kept = sounds.files()
        with open(kept["tap"], "rb") as f:
            self.assertEqual(f.read(4), b"RIFF")
        self.patch(sounds, "drawn", None)
        self.assertEqual(sounds.files(), kept)


if __name__ == "__main__":
    unittest.main()
