"""The sign-in a store goes on with by itself.

A developer-portal token works only with the anisette identity it was issued
to, so an app that takes the token over has to be able to show that identity
too. The one siboot X signs in with isn't always one it can show:

* made on this iPhone (Settings > Anisette server), it works in no other app;
* made with a server, SideStore 0.7.0 shows it as another one: it sends the
  16 bytes of the identifier as hexadecimal digits (SideSign's
  RemoteAnisetteDataProvider) where siboot X, Madeira and every client before
  it send them in base64, and the server reads both as base64;
* it may come from a server that isn't on SideStore's list, or have been made
  for another Mac than the one SideStore says it is.

Where the sign-in in use doesn't fit (`fits`), the store gets one of its own:
the same Apple ID, signed in once more through a server of SideStore's list,
with an identity made as that app shows it. It's kept beside the other, so
the password and the code are asked for once, and renewed without them."""

import os
import plistlib
import time

from .. import http, state
from ..log import line as log
from . import anisette, gsa

SIDESTORE, MADEIRA = "sidestore", "madeira"     # which app shows the identity
# SideStore's list, for when it doesn't answer: its macOS-library servers, the ones Apple takes a sign-in from.
SERVERS = ("https://new.ani.sidestore.io", "https://mac-ani.jkcoxson.com", "https://ani.sidestore.io",
           "https://ani.sidestore.app", "https://ani.sidestore.zip")
FIRST = SERVERS[:2]
# A store can't renew its token: one with less left than this is renewed before it's handed over.
LEFT = 24 * 60 * 60


def file_of(kind):
    return "store-sign-in-%s.plist" % kind


FILES = tuple(file_of(k) for k in (SIDESTORE, MADEIRA))


class Identity(anisette.Anisette):
    """An identity for one app, with one server: the app asks no other."""

    def __init__(self, kind, server, info, keychain_id=None, adi_pb=None, made_with=None):
        self.kind, self.server, self.via, self.info = kind, server, server, info
        self.kept = adi_pb is not None          # its token is made: another identity in its place wouldn't do
        self.keychain_id, self.adi_pb, self.made_with = keychain_id or os.urandom(16), adi_pb, made_with

    def wire(self):
        return self.keychain_id.hex() if self.kind == SIDESTORE else super().wire()

    def device_id(self):
        return super().device_id().upper() if self.kind == SIDESTORE else super().device_id()

    def forget(self):
        if self.kept:
            raise RuntimeError("%s no longer knows the store's anisette identity" % self.server)
        self.keychain_id, self.adi_pb = os.urandom(16), None

    def _save(self):
        pass                                    # with the sign-in (`save`)

    def _ask(self, client, body):
        return self._get_headers(client, self.server, body, 3)


class Way:
    """How `gsa.login` signs in for an app, rather than for siboot X."""

    def __init__(self, kind):
        self.kind = kind

    def servers(self, client):
        return listed(client)

    def identity(self, server, adv):
        return Identity(self.kind, server, anisette.claim_info(anisette.CURRENT_MAC, adv)) \
            if anisette.mac_version(adv["client_info"]) is not None else None


def listed(client):
    """The macOS-library servers on SideStore's own list, the only ones it
    asks, those that answer best first."""
    try:
        servers = client.get(gsa.SERVER_LIST, timeout=10).json().get("servers") or []
        out = [s["address"].rstrip("/") for s in servers if isinstance(s, dict) and s.get("kind") == 2
               and isinstance(s.get("address"), str) and s["address"].startswith("https://")]
    except (http.HttpError, AttributeError, ValueError, TypeError):
        out = []
    out = out or list(SERVERS)
    return [s for s in FIRST if s in out] + [s for s in out if s not in FIRST]


def fits(gs, kind, client):
    """Whether the app can go on with siboot X's own sign-in `gs`: asked of
    its server, as the app would ask it."""
    a = gs.anisette
    if a.server == anisette.ON_DEVICE:
        return False
    if kind == MADEIRA:
        return a.server.startswith("https://")
    if a.info["client_info"] != anisette.CURRENT_MAC_CLIENT_INFO or a.server not in listed(client):
        return False
    try:
        with gs.anisette_lock:
            ours = a.headers(gs.http, gs).machine_id
            shown = Identity(kind, a.server, a.info, a.keychain_id, a.adi_pb)
            theirs = shown.headers(gs.http, gs).machine_id
    except (RuntimeError, http.HttpError) as e:
        log("store sign-in: SideStore can't show this identity (%s)" % e)
        return False
    return bool(ours) and ours == theirs


def save(kind, gs, account):
    a = gs.anisette
    d = {"server": a.server, "client_info": gs.info["client_info"], "user_agent": gs.info["user_agent"],
         "identifier": a.keychain_id, "adi_pb": a.adi_pb, "email": account.email, "adsid": account.adsid,
         "GsIdmsToken": account.idms_token, "sk": account.session_key, "c": account.c,
         "serial": anisette.SERIAL if a.made_with is None else a.made_with,
         "firstName": account.first_name, "lastName": account.last_name, "xcodeToken": account.xcode_token,
         "xcodeExpiry": int(account.xcode_expiry_ms)}
    try:
        state.write_private(state.path(file_of(kind)), plistlib.dumps(d, fmt=plistlib.FMT_XML))
    except OSError as e:
        log("store sign-in: it couldn't be kept: %s" % e)


def forget(kind):
    try:
        os.remove(state.path(file_of(kind)))
    except OSError:
        pass


def _load(kind):
    try:
        with open(state.path(file_of(kind)), "rb") as f:
            d = plistlib.load(f)
        d.setdefault("serial", anisette.SERIAL)     # the first ones didn't say: all had this one
        text = {k: d[k] for k in ("server", "client_info", "user_agent", "email", "adsid", "GsIdmsToken", "firstName",
                                  "lastName", "xcodeToken", "serial")}
        data = {k: bytes(d[k]) for k in ("identifier", "adi_pb", "sk")}
        c = d["c"]
        if not all(isinstance(v, str) for v in text.values()) or len(data["identifier"]) != 16 or not data["adi_pb"]:
            return None
        return text, data, c, int(d["xcodeExpiry"])
    except (OSError, ValueError, KeyError, TypeError, plistlib.InvalidFileException):
        return None


def resume(email, kind):
    """(GrandSlam, Account) of the sign-in kept for `email`, its token renewed
    when it's about to end; None when there's none, or Apple ended it."""
    kept = _load(kind)
    if kept is None or kept[0]["email"].lower() != email.lower():
        return None
    text, data, c, expiry = kept
    info = {"client_info": text["client_info"], "user_agent": text["user_agent"]}
    account = gsa.Account(text["email"], text["adsid"], text["GsIdmsToken"], data["sk"], c, text["firstName"],
                          text["lastName"], text["xcodeToken"], expiry)
    try:
        gs = gsa.GrandSlam(text["server"], info, anisette.CURRENT_MAC,
                           Identity(kind, text["server"], info, data["identifier"], data["adi_pb"], text["serial"]))
        if not account.xcode_token or expiry < (time.time() + LEFT) * 1000:
            gsa.app_token(gs, account)
            save(kind, gs, account)
        return gs, account
    except (gsa.WrongPassword, gsa.IdentityRefused, gsa.TokenRefused) as e:
        log("store sign-in: Apple ended the one kept (%s)" % e.args[0])
        forget(kind)
    except (gsa.LoginError, RuntimeError, http.HttpError) as e:
        log("store sign-in: the one kept can't be used now (%s)" % e)
    return None


def login(email, password, ask, status, client, kind):
    gs, account = gsa.login(email, password, ask, status, client, Way(kind))
    save(kind, gs, account)
    log("store sign-in: made with %s, for %s" % (gs.anisette.server, kind))
    return gs, account
