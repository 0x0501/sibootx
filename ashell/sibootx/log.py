"""One log for everything: timestamped lines in ~/.sibootx/sibootx.log
(its newest part only, see `trim`), and the last lines in memory for the
page and `sibootx log`."""

import collections
import os
import re
import sys
import threading
import time

from . import state

KEEP = 400
MAX_FILE = 2 << 20          # a log file longer than this ...
TRIMMED = 512 << 10         # ... is cut to its last this many bytes

_lock = threading.Lock()
_recent = collections.deque(maxlen=KEEP)
_file = None
_written = 0


def trim(path):
    """Cuts a log that grew past MAX_FILE to its last lines: it is only
    ever appended to."""
    try:
        size = os.path.getsize(path)
        if size <= MAX_FILE:
            return
        with open(path, "rb") as f:
            f.seek(size - TRIMMED)
            tail = f.read()
    except OSError:
        return
    start = tail.find(b"\n") + 1
    try:
        state.write_private(path, tail[start:])
    except OSError:
        pass


def stamp():
    now = time.time()
    return time.strftime("%H:%M:%S", time.gmtime(now)) + ".%03dZ" % int(now % 1 * 1000)


# What no line shows, though the page may: the names of imported pairing files (people name them after themselves),
# and what a link carries besides its host and path (SideInstaller 2.7.0).
PAIRING_FILE = "the pairing file"
_hidden = set()
_FRAGMENT = re.compile(r"(https?://[^\s#]+)#[^\s\"')]+")
_QUERY = re.compile(r"\?[^\s?=\"']*=[^\s\"')]*")
_USER = re.compile(r"(\b[a-z][a-z0-9+.-]*://)[^/\s@\"']+@", re.I)




def mask_apple_id(text):
    """`a***z@example.com`."""
    local, _, domain = text.rpartition("@")
    return "%s***%s@%s" % (local[:1], local[-1:] if len(local) > 2 else "", domain)


# What nobody debugging needs and a shared log shouldn't carry (iLoader X's LogRedactor): UDIDs, Apple IDs, and the
# names in a team or a certificate. A UDID keeps its chip's prefix and its last four, so two logs can still be matched
# to one device; a team its ID, which bundle identifiers carry too.
_PERSONAL = (
    (re.compile(r"\b([0-9A-Fa-f]{8}-)[0-9A-Fa-f]{12}([0-9A-Fa-f]{4})\b"), r"\1…\2"),
    (re.compile(r"(?<![A-Za-z0-9._%+*-])[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"), lambda m: mask_apple_id(m[0])),
    (re.compile(r"\b(team:? )[^\n]+ (\([A-Z0-9]{10}\))"), r"\1[name] \2"),
    (re.compile(r"\b((?:Apple|iPhone|Mac) (?:Develop\w+|Distribution): )[^\n(]+( \()"), r"\1[name]\2"),
)


def hide(name):
    """Keeps an imported pairing file's `name` out of every line from now on."""
    name = os.path.basename(name or "").strip()
    if len(name) >= 3 and name != "pairing file":
        _hidden.add(name)


def scrub(text):
    """`text` without what no log line shows."""
    for name in sorted(_hidden, key=len, reverse=True):
        text = text.replace(name, PAIRING_FILE)
    if "://" in text or "?" in text:
        text = _QUERY.sub("", _FRAGMENT.sub(r"\1", _USER.sub(r"\1", text)))
    for pattern, put in _PERSONAL:
        text = pattern.sub(put, text)
    return text


def line(text):
    """One line, written whole (two threads' lines never run into each
    other)."""
    global _file, _written
    entry = "%s %s" % (stamp(), scrub(str(text)))
    if os.environ.get("SIBOOTX_ECHO"):
        print(entry, file=sys.stderr, flush=True)
    with _lock:
        path = state.path("sibootx.log")
        if _written % 1000 == 0:
            if _file is not None:
                _file.close()
                _file = None
            trim(path)
        _written += 1
        try:
            if _file is None:
                os.makedirs(state.home(), exist_ok=True)
                _file = open(path, "a", encoding="utf-8")
            _file.write(entry + "\n")
            _file.flush()
        except OSError:
            _file = None
        _recent.append(entry)


def recent():
    with _lock:
        return list(_recent)
