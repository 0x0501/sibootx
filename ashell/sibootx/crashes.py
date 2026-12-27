"""Settings › Crash logs: the crash reports iOS keeps (Settings › Privacy &
Security › Analytics Data) of the app siboot X runs in and of the apps it
installs, read through the tunnel. siboot reads them for its Report a problem
(report.py); siboot X shows what each one says in a few lines (`brief`), which
fit in a GitHub issue, and saves the whole one as a file. Nothing is removed
from the iPhone."""

import json
import re
import time

from .log import scrub

# The processes whose reports are read, and the app each belongs to: LiveProcess is LiveContainer's multitasking
# extension, MadeiraJITHelper Madeira's JIT extension.
PROCESSES = {"iLoaderX": "iLoader X", "SideInstaller": "SideInstaller", "SideStore": "SideStore", "AltStore": "AltStore",
             "LiveContainer": "LiveContainer", "LiveProcess": "LiveContainer", "Madeira": "Madeira",
             "MadeiraJITHelper": "Madeira", "iSH": "iSH"}
DAYS, PER_APP = 30, 3
MOST = 4 << 20                  # of one report
FRAMES = 12                     # of the thread that crashed
_NAME = re.compile(r"(.+)-(\d{4}-\d{2}-\d{2}-\d{6})\.(?:\d+\.)?ips(?:\.synced)?")


def parse(name, installed=()):
    """`SideStore-2026-10-17-101010.ips`: (its app, when), or None. `installed`:
    the names of the apps siboot X installed."""
    m = _NAME.fullmatch(name)
    if not m:
        return None
    process = m[1]
    app = "a-Shell" if process.lower().startswith("a-shell") else PROCESSES.get(process) or \
        next((n for n in installed if n.replace(" ", "").lower() == process.replace(" ", "").lower()), None)
    if not app:
        return None
    try:
        return app, time.mktime(time.strptime(m[2], "%Y-%m-%d-%H%M%S"))
    except (ValueError, OverflowError):
        return None


def pick(paths, installed=(), now=None):
    """The paths of each app's newest reports, the newest first."""
    since, found, seen = (time.time() if now is None else now) - DAYS * 86400, {}, set()
    for path in paths:
        name = path.rsplit("/", 1)[-1]
        parsed = parse(name, installed)
        if parsed and parsed[1] >= since and name not in seen:
            seen.add(name)
            found.setdefault(parsed[0], []).append((parsed[1], path))
    newest = sorted((c for reports in found.values() for c in sorted(reports, reverse=True)[:PER_APP]), reverse=True)
    return [path for _, path in newest]


def kept(path, data, installed=()):
    """A report as siboot X keeps it: without the device's stable keys and
    what no log line shows, still the JSON it was (it symbolicates)."""
    name = path.rsplit("/", 1)[-1]
    app, at = parse(name, installed)
    text = re.sub(r'"(crashReporterKey|deviceIdentifierForVendor|sleepWakeUUID|bootSessionUUID)"\s*:\s*"[^"]*"', r'"\1":"[hidden]"',
                  data.decode("utf-8", "replace"))
    text = "\n".join(map(scrub, text.split("\n")))
    lines = brief(text)
    return {"name": name, "app": app, "date": int(at), "text": text, "brief": lines, "why": lines.split("\n")[0]}


def _dict(v):
    return v if isinstance(v, dict) else {}


def _list(v):
    return v if isinstance(v, list) else []


def _frames(frames, images):
    out = []
    for n, f in enumerate(_list(frames)[:FRAMES]):
        f = _dict(f)
        i = f.get("imageIndex")
        image = _dict(images[i]).get("name") if isinstance(i, int) and 0 <= i < len(images) else None
        where = "%s + %s" % (f["symbol"], f.get("symbolLocation", 0)) if f.get("symbol") else "+ %s" % f.get("imageOffset", "?")
        out.append("%2d  %s  %s" % (n, image or "?", where))
    return out


def brief(text):
    """What a report says, in a few lines: why the app ended first, then its
    version and iOS, what it said itself, and the frames of the thread that
    crashed. A report that isn't in the form iOS 15 and later write gives its
    first lines."""
    head, _, body = text.partition("\n")
    try:
        head, body = _dict(json.loads(head)), _dict(json.loads(body))
    except ValueError:
        return "\n".join(line[:200] for line in text.split("\n")[:FRAMES] if line.strip()) or "an empty report"
    said, ended = _dict(body.get("exception")), _dict(body.get("termination"))
    first = " ".join(str(x) for x in (said.get("type"), "(%s)" % said["signal"] if said.get("signal") else "", said.get("subtype"))
                     if x)
    if not first:
        first = " ".join(str(x) for x in (ended.get("namespace"), ended.get("indicator") or ended.get("code")) if x is not None and x != "")
    out = [first or "ended by iOS"]
    version = _dict(body.get("bundleInfo")).get("CFBundleShortVersionString") or head.get("app_version")
    system = head.get("os_version") or _dict(body.get("osVersion")).get("train")
    out.append(" · ".join(str(x) for x in (" ".join(str(x) for x in (body.get("procName") or head.get("app_name"), version) if x),
                                            system, body.get("modelCode")) if x))
    if first and ended.get("indicator") and str(ended["indicator"]) not in first:
        out.append("Ended: %s %s" % (ended.get("namespace", ""), ended["indicator"]))
    out += [str(d)[:300] for d in _list(ended.get("details"))[:2]]
    for messages in _dict(body.get("asi")).values():
        out += [str(m)[:300] for m in _list(messages)[:2]]
    images = _list(body.get("usedImages"))
    if _list(body.get("lastExceptionBacktrace")):
        out += ["Exception:"] + _frames(body["lastExceptionBacktrace"], images)
    threads = _list(body.get("threads"))
    at = body.get("faultingThread")
    if isinstance(at, int) and 0 <= at < len(threads):
        t = _dict(threads[at])
        name = t.get("name") or t.get("queue")
        out += ["Thread %d%s:" % (at, " (%s)" % name if name else "")] + _frames(t.get("frames"), images)
    return "\n".join(line for line in out if line)
