"""SideStore and AltStore opening signed in, with the Apple ID that signs them.

Neither has a way to be told an account that doesn't end in a question, so
siboot X does as iLoader X does (`StoreSignIn.swift`): it adds a small library,
SignInCourier (iLoader X's signin-courier/, assets/SignInCourier.bin here), to
the store it signs, and leaves a note in the store's container once it's
installed. The first time the store opens, the library moves the note into the
store's Keychain, marks the account active in its database and deletes it.

SideStore takes a developer-portal token in place of the password, with the
anisette identity it was issued to: this sign-in's where SideStore can show
that identity, else one made for it (apple/storelogin.py). AltStore, and
SideStore builds from before it kept tokens, sign in with the password only:
siboot X asks whether it may hand it over, and never saves it.

A SideStore that asks for the Apple ID itself may still carry the library.
SideStore 0.7.0 cleans up at its first launch, and with it goes what
handoff.sidestore_anisette has just set for its sign-in. The note then holds no
account, only that those settings are to be put back (`settings_note`)."""

import base64
import datetime
import pkgutil
import re

from . import catalog
from .device import services
from .log import line as log

LIBRARY = "SignInCourier.dylib"
# From the store's own binary: LiveContainer has dyld take SideStore's for the app's executable before it opens it, so
# @executable_path isn't the app's folder there.
LOAD_PATH = "@loader_path/Frameworks/" + LIBRARY
# In every SideStore build that signs in with a token: the Keychain name it keeps it under.
TOKEN_MARKER = b"appleIDXcodeToken"
# In every SideStore build that resets its anisette settings at its first launch: the file that says it has.
RESET_MARKER = b".maintenance_counter"
# How long a store that isn't opened keeps its note: the library throws away an older one unread.
LIFETIME = 7 * 86400
BUILDS = (catalog.SIDESTORE, catalog.LIVECONTAINER, catalog.ALTSTORE)
# The Keychain services each may keep its sign-in under: SideStore uses LiveContainer's bundle ID inside it, and its own
# in older builds.
SERVICES = {catalog.SIDESTORE: ["com.SideStore.SideStore"],
            catalog.LIVECONTAINER: ["com.kdt.livecontainer", "com.SideStore.SideStore"],
            catalog.ALTSTORE: ["com.rileytestut.AltStore"]}


def library():
    return pkgutil.get_data(__package__, "assets/SignInCourier.bin")


def library_path(store_dir):
    """Where LOAD_PATH looks for it, for the store whose binary is in `store_dir`."""
    return "%s/Frameworks/%s" % (store_dir, LIBRARY)


def note_path(build):
    """Where the note goes in the container: the store's own Library, which
    the Files app doesn't show (in LiveContainer it's inside Documents, which
    it does)."""
    return ("Documents/SideStore/" if build == catalog.LIVECONTAINER else "") + \
        "Library/Preferences/signin-courier.plist"


def limits_active_apps(ios):
    """Whether SideStore keeps to iOS's 3 apps for a free Apple ID on `ios`:
    it doesn't where the limit could be lifted, before 18.7.2 and on 26.0 and
    26.0.1."""
    v = [int(n) for n in re.findall(r"\d+", ios or "")[:3]]
    if not v:
        return False
    return v >= ([18, 7, 2] if v[0] == 18 else [26, 0, 2])


def note(build, takes_token, sign_in, udid, ios, now):
    """The note for `build`, just installed (its format is in iLoader X's
    SignInCourier.m); None when the sign-in lacks what that store needs."""
    if not sign_in.email or not sign_in.team:
        return None
    keychain, until = {"appleIDEmailAddress": sign_in.email}, now + LIFETIME
    if takes_token:
        if not (sign_in.adsid and sign_in.token and sign_in.anisette_adi_pb):
            return None
        # The token goes with the identity it was issued to.
        keychain.update(appleIDAdsid=sign_in.adsid, appleIDXcodeToken=sign_in.token,
                        identifier=base64.b64encode(sign_in.anisette_identifier).decode(),
                        adiPb=base64.b64encode(sign_in.anisette_adi_pb).decode())
        if udid:
            keychain["deviceUDID"] = udid
        if sign_in.token_expires > 0:
            until = min(until, sign_in.token_expires)
    elif sign_in.password:
        keychain["appleIDPassword"] = sign_in.password
    else:
        return None
    if sign_in.p12:
        keychain.update(signingCertificate=bytes(sign_in.p12), signingCertificatePassword=sign_in.p12_password)
    # Signing has just registered the device with this team.
    defaults = {"isDeviceRegistered": True} if takes_token else {}
    if sign_in.team_type == 1 and (build == catalog.ALTSTORE or limits_active_apps(ios)):
        defaults["activeAppsLimit"] = 3
    identifier, first, last = sign_in.developer
    return {"format": 1, "services": SERVICES[build], "keychain": keychain, "defaults": defaults,
            "until": datetime.datetime.fromtimestamp(until, datetime.timezone.utc).replace(tzinfo=None),
            "account": {"identifier": identifier or sign_in.team, "appleID": sign_in.email,
                        "firstName": first, "lastName": last},
            "team": {"identifier": sign_in.team, "name": sign_in.team_name or sign_in.email,
                     "type": sign_in.team_type}}


def settings_note(now):
    """The note for a store that isn't handed a sign-in: its settings are kept,
    and it asks for the Apple ID. It holds nothing secret, so it may wait for
    long."""
    return {"format": 1, "keeps": True,
            "until": datetime.datetime.fromtimestamp(now + 365 * 86400, datetime.timezone.utc).replace(tzinfo=None)}


class Choice:
    """What a store being signed is given to open signed in. `on`: Settings
    has it so. `token()` gets the sign-in its token comes from and
    `password(name)` the password, each asking the user where it has to; None
    or "" when the store is to ask for the Apple ID itself. Each is asked
    once, though an app may be signed again."""

    def __init__(self, on, token, password):
        self.on, self._token, self._password = on, token, password
        self.asked = False
        self.sign_in, self.password = None, ""

    def takes(self, build, binary_has_token):
        """(it opens signed in, the store takes the token)."""
        takes_token = build != catalog.ALTSTORE and binary_has_token
        if self.on and not self.asked:
            self.asked = True
            if takes_token:
                self.sign_in = self._token()
            else:
                self.password = self._password("AltStore" if build == catalog.ALTSTORE else "This SideStore")
        return self.on and bool(self.sign_in if takes_token else self.password), takes_token


def leave(write, name, build, takes_token, sign_in, udid, ios, now):
    """Leaves the note through `write(path, plist)`; what to tell the user,
    "" when it went well. Only the kind of what is in it is logged."""
    d = note(build, takes_token, sign_in, udid, ios, now) if sign_in is not None else None
    if d is None:
        return "%s asks for the Apple ID when it opens: the sign-in to give it was incomplete." % name
    try:
        write(note_path(build), d)
    except services.ServiceError as e:
        return "Couldn't give %s the sign-in (%s). It asks for the Apple ID when it opens." % (name, e)
    log("handoff: %s opens signed in, with %s" % (name, "a developer-portal token" if takes_token else "the password"))
    return ""


def leave_settings(write, name, build, now):
    """Leaves the note that has the store's first launch keep the settings it was just given. Failures only log."""
    try:
        write(note_path(build), settings_note(now))
        log("handoff: %s keeps these settings through its first launch, which would reset them" % name)
    except services.ServiceError as e:
        log("handoff: %s may reset its anisette settings at its first launch (%s)" % (name, e))
