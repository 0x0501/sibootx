"""What the tests of the page's tools share."""

import os
import time
import unittest
from unittest import mock

from helpers import rmtree
from sibootx import app as app_mod, state, web


class Case(unittest.TestCase):
    """One siboot X with nothing kept, its log in `lines`."""

    def setUp(self):
        rmtree(state.home())
        os.makedirs(state.home())
        self.lines = []
        self.patch(app_mod, "log", self.lines.append)
        self.siboot = app_mod.App()

    def patch(self, owner, name, value):
        p = mock.patch.object(owner, name, value)
        p.start()
        self.addCleanup(p.stop)

    def act(self, action, **r):
        return web.action(self.siboot, dict(r, action=action), None)

    def until(self, cond, what="it"):
        for _ in range(500):
            v = cond()
            if v:
                return v
            time.sleep(0.01)
        self.fail("timed out waiting for " + what)

    def ended(self):
        self.until(lambda: not self.siboot.busy(), "the task's end")
        return self.siboot.snapshot()["task"]

    def said(self, text):
        return any(text in line for line in self.lines)
