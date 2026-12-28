"""The Apple IDs siboot X keeps (iLoader X's Settings › Account): what each
sign-in left, never a password.

The one in use has its files in siboot X's own folder, where they always were.
Each of the others waits in a folder of its own, with everything a sign-in
goes on with: its tokens, its team, the signing key its certificate was made
from, and the anisette identities its tokens belong to. Another certificate
taken over for one Apple ID, or an identity Apple refuses for it, changes
nothing for the others.

Changing over copies the one in use to its folder first, so a siboot X closed
halfway has lost none."""

import hashlib
import os
import plistlib

from .. import state
from ..log import line as log
from . import anisette

SIGN_IN = ("account.plist", "team", "anisette-server")
STORES = ("store-sign-in-sidestore.plist", "store-sign-in-madeira.plist")      # storelogin.FILES: theirs, with either engine
AWAY = "anisette-away-"         # before the names of the sign-in made with the other anisette engine (`swap_engine`)
KEYS = ("signing-key.der", "signing-key.previous.der")
FOLDER = "accounts"
ENGINE = "engine"               # in a folder: which engine was in use when it was put there
BACK = os.path.join(FOLDER, "back")     # the one to go back to, while another signs its apps


def _home(email):
    return os.path.join(FOLDER, hashlib.sha256(email.strip().lower().encode()).hexdigest()[:16])


def _email(folder=""):
    """Whose files `folder` has: signed in, or its sign-in set aside with the
    other anisette engine."""
    for name in ("account.plist", AWAY + "account.plist"):
        try:
            with open(state.path(os.path.join(folder, name)), "rb") as f:
                email = plistlib.load(f).get("email")
            if isinstance(email, str) and email:
                return email.lower()
        except Exception:
            continue
    return ""


def in_use():
    """The Apple ID installs and the tools sign in with, or ""."""
    return _email()


def team_of(folder=""):
    """(id, name, free or None) of the team saved in `folder`, or None."""
    lines = [l.strip() for l in state.read_text(os.path.join(folder, "team")).splitlines()]
    if not lines or not lines[0]:
        return None
    kind = lines[2] if len(lines) > 2 else ""
    return lines[0], lines[1] if len(lines) > 1 else "", True if kind == "free" else False if kind == "paid" else None


def saved():
    """Every Apple ID signed in here: [{"email", "team", "team_name",
    "free"}], by its address. The one in use is as siboot X's own folder says:
    its own has an older copy."""
    now, out = in_use(), {}
    if now:
        out[now] = team_of()
    try:
        folders = os.listdir(state.path(FOLDER))
    except OSError:
        folders = []
    for f in folders:
        email = _email(os.path.join(FOLDER, f)) if os.path.isdir(state.path(os.path.join(FOLDER, f))) else ""
        if email and email != now:
            out[email] = team_of(os.path.join(FOLDER, f))
    return [dict(zip(("team", "team_name", "free"), out[e] or ("", "", None)), email=e) for e in sorted(out)]


def known(email):
    """Whether this Apple ID has a folder here, signed in or not."""
    return os.path.isdir(state.path(_home(email)))


def _names(folder=""):
    """The files of an Apple ID in `folder`."""
    try:
        listed = os.listdir(state.path(folder) if folder else state.home())
    except OSError:
        return []
    own = SIGN_IN + tuple(AWAY + n for n in SIGN_IN) + KEYS + STORES
    return [n for n in listed if n in own or (n.startswith("anisette-") and n.endswith(".plist"))]


def _read(path):
    with open(state.path(path), "rb") as f:
        return f.read()


def park(email=""):
    """Copies the one in use to its folder (as `email`'s, when siboot X's own
    files no longer say whose they are)."""
    email = email or in_use()
    if not email:
        return
    home, new = _home(email), _home(email) + ".new"
    state.remove_tree(state.path(new))
    for name in _names():
        state.write_private(state.path(os.path.join(new, name)), _read(name))
    state.write_private(state.path(os.path.join(new, ENGINE)), "phone" if anisette.on_device() else "servers")
    state.remove_tree(state.path(home))
    os.replace(state.path(new), state.path(home))


def _clear(names):
    for name in names:
        try:
            os.remove(state.path(name))
        except OSError:
            pass


def _load(email):
    """Puts the files of `email` in siboot X's own folder. One that has none
    here starts with the key and the identities siboot X has, so a certificate
    made from that key is found again; one signed out goes on with its own."""
    _clear(SIGN_IN + tuple(AWAY + n for n in SIGN_IN) + STORES)
    if not known(email):
        return
    home = _home(email)
    names = _names(home)
    _clear(n for n in _names() if n not in names)
    for name in sorted(names, key=lambda n: n == "account.plist"):      # signed in once all of it is there
        state.write_private(state.path(name), _read(os.path.join(home, name)))
    engine = state.read_text(os.path.join(home, ENGINE)).strip()
    if engine and (engine == "phone") != anisette.on_device():
        swap_engine()


def change_to(email, park_first=True):
    """Makes `email` the one in use, signed in here or not. `park_first`:
    False where what's in siboot X's own folder was only tried."""
    if park_first:
        park()
    _load(email)
    log("accounts: another Apple ID is in use")


def forget(email):
    """Signs `email` out. Its key and identities stay in its folder: signed
    in again, it goes on with the certificate it has. The first of the others
    is in use then."""
    mine = email.lower() == in_use()
    if mine:
        park()
    home = _home(email)
    _clear([os.path.join(home, p + n) for n in SIGN_IN for p in ("", AWAY)] + [os.path.join(home, n) for n in STORES])
    if mine:
        _clear([p + n for n in SIGN_IN for p in ("", AWAY)] + list(STORES))
        others = saved()
        if others:
            _load(others[0]["email"])


def swap_engine():
    """A sign-in belongs to the identity it was made with, so the one made
    with the servers waits aside while this iPhone makes the anisette, and the
    other way round."""
    for name in SIGN_IN:
        here, away = name, AWAY + name
        kept = {}
        for path in (here, away):
            try:
                kept[path] = _read(path)
            except OSError:
                pass
        for path, other in ((here, away), (away, here)):
            if other in kept:
                state.write_private(state.path(path), kept[other])
            elif path in kept:
                os.remove(state.path(path))


def go_back(email):
    """Remembers which one is in use while another signs its apps ("": no
    other does any more)."""
    if email:
        state.write_private(state.path(BACK), email)
    else:
        _clear([BACK])


def recover():
    """After a siboot X closed while another Apple ID signed its apps, or
    halfway through changing over."""
    back = state.read_text(BACK).strip()
    if back:
        go_back("")
        if back != in_use() and any(a["email"] == back for a in saved()):
            change_to(back)
            return
    others = saved()
    if not in_use() and others:
        _load(others[0]["email"])


def forget_all():
    state.remove_tree(state.path(FOLDER))
