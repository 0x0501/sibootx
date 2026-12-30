"""Lockdown-style services reached through RSD ("*.shim.remote"): u32 BE
length + XML plist, opened with the RSDCheckin exchange. On top: AFC,
installation_proxy, house_arrest, misagent, heartbeat and lockdown GetValue."""

import os
import plistlib
import struct
import time
import uuid

from ..log import line as log
from .tcp import TcpError

LOCKDOWN = ("com.apple.mobile.lockdown.remote.trusted", "com.apple.mobile.lockdown.remote.untrusted")
AFC = ("com.apple.afc.shim.remote",)
INSTALL = ("com.apple.mobile.installation_proxy.shim.remote",)
HOUSE_ARREST = ("com.apple.mobile.house_arrest.shim.remote",)
MISAGENT = ("com.apple.misagent.shim.remote",)
HEARTBEAT = ("com.apple.mobile.heartbeat.shim.remote",)
CRASHES = ("com.apple.crashreportcopymobile.shim.remote",)
AMFI = ("com.apple.amfi.lockdown.shim.remote",)


class ServiceError(Exception):
    pass


class InstallUnconfirmed(ServiceError):
    """The install was sent, but its final answer was lost: iOS may still be at it, reading the package, which is
    left where it is (`clear_staging` once that is known)."""


class ServiceConn:
    def __init__(self, conn):
        self.conn = conn

    @classmethod
    def open(cls, session, names):
        s = cls(session.connect(names))
        try:
            s.send({"Label": "sibootx", "ProtocolVersion": "2", "Request": "RSDCheckin"})
            first = s.recv()
            if first.get("Request") != "RSDCheckin":
                raise ServiceError("unexpected RSDCheckin answer: %r" % first)
            second = s.recv()
            if "Error" in second:
                raise ServiceError("the device refused %s: %r" % (names[0], second["Error"]))
            if second.get("Request") != "StartService":
                raise ServiceError("unexpected StartService answer: %r" % second)
        except BaseException:
            s.close()
            raise
        return s

    def close(self):
        self.conn.close()

    def send(self, value):
        body = plistlib.dumps(value, fmt=plistlib.FMT_XML)
        self.conn.write_all(struct.pack(">I", len(body)) + body)

    def recv(self, timeout=60):
        n = struct.unpack(">I", self.conn.read_exact(4, timeout))[0]
        if n == 0 or n > 64 << 20:
            raise ServiceError("bad plist length %d" % n)
        try:
            d = plistlib.loads(self.conn.read_exact(n, timeout))
        except plistlib.InvalidFileException as e:
            raise ServiceError(str(e)) from e
        if not isinstance(d, dict):
            raise ServiceError("service answered with a non-dictionary")
        return d

    def request(self, value):
        self.send(value)
        return self.recv()


# --- heartbeat -------------------------------------------------------------------

def heartbeat(session, done):
    """Answers the iPhone's heartbeat ("Marco", then "Polo") until `done` is
    set or the iPhone goes to sleep: iOS closes the service connections of a
    host that stops answering it (jkcoxson/idevice heartbeat.rs), and
    StikDebug keeps it answered for as long as a debug session lasts."""
    s = ServiceConn.open(session, HEARTBEAT)
    try:
        while not done.is_set():
            try:
                d = s.recv(3)
            except TimeoutError:
                continue
            if d.get("Command") == "SleepyTime":
                log("heartbeat: the iPhone goes to sleep")
                return
            if "Interval" in d:
                s.send({"Command": "Polo"})
    finally:
        s.close()


# --- lockdown ------------------------------------------------------------------

def developer_mode(session):
    """True/False for Developer Mode, None when the device does not say."""
    s = ServiceConn.open(session, LOCKDOWN)
    try:
        reply = s.request({"Label": "sibootx", "Request": "GetValue", "Domain": "com.apple.security.mac.amfi",
                           "Key": "DeveloperModeStatus"})
    finally:
        s.close()
    v = reply.get("Value")
    return v if isinstance(v, bool) else None


def device_values(session):
    """Every value lockdownd has in its main domain (DeviceName, ProductType,
    ProductVersion, UniqueDeviceID…), as GetValue without a key gives them."""
    s = ServiceConn.open(session, LOCKDOWN)
    try:
        reply = s.request({"Label": "sibootx", "Request": "GetValue"})
    finally:
        s.close()
    if "Error" in reply:
        raise ServiceError("lockdownd refused GetValue: %r" % reply["Error"])
    v = reply.get("Value")
    return v if isinstance(v, dict) else {}


# --- AFC -----------------------------------------------------------------------

AFC_MAGIC = b"CFA6LPAA"
OP_STATUS, OP_DATA, OP_READ_DIR, OP_REMOVE, OP_MKDIR = 0x01, 0x02, 0x03, 0x08, 0x09
OP_OPEN, OP_OPEN_RESULT, OP_READ, OP_WRITE, OP_CLOSE = 0x0D, 0x0E, 0x0F, 0x10, 0x14
OP_FILE_INFO = 0x0A
READ, WRITE_TRUNCATE, APPEND = 1, 3, 5


class Afc:
    def __init__(self, service):
        self.s, self.packet = service, 0

    @classmethod
    def open(cls, session):
        return cls(ServiceConn.open(session, AFC))

    def close(self):
        self.s.close()

    def resent(self):
        """How many segments had to go again."""
        return self.s.conn.resent

    def _op(self, op, header_payload, data=b""):
        this = 40 + len(header_payload)
        self.s.conn.write_all(AFC_MAGIC + struct.pack("<QQQQ", this + len(data), this, self.packet, op)
                              + header_payload + data)
        self.packet += 1
        head = self.s.conn.read_exact(40)
        if head[:8] != AFC_MAGIC:
            raise ServiceError("bad AFC reply")
        entire, _, _, rop = struct.unpack_from("<QQQQ", head, 8)
        if not 40 <= entire <= 64 << 20:
            raise ServiceError("bad AFC length %d" % entire)
        body = self.s.conn.read_exact(entire - 40) if entire > 40 else b""
        if rop == OP_STATUS:
            code = struct.unpack_from("<Q", body)[0] if len(body) >= 8 else 0
            if code:
                raise ServiceError("AFC error %d (operation 0x%X)" % (code, op))
            return b""
        if rop in (OP_DATA, OP_OPEN_RESULT):
            return body
        raise ServiceError("unexpected AFC reply 0x%X" % rop)

    @staticmethod
    def _path(p):
        return p.encode() + b"\0"

    def mkdir(self, path):
        self._op(OP_MKDIR, self._path(path))

    def read_dir(self, path):
        """The names in a folder, without . and .."""
        body = self._op(OP_READ_DIR, self._path(path))
        return [n for n in body.decode("utf-8", "replace").split("\0") if n and n not in (".", "..")]

    def remove(self, path):
        self._op(OP_REMOVE, self._path(path))

    def size(self, path):
        """How long the file is, 0 when there's none."""
        try:
            fields = self._op(OP_FILE_INFO, self._path(path)).split(b"\0")
            return int(dict(zip(fields[::2], fields[1::2])).get(b"st_size", 0))
        except (ServiceError, ValueError):
            return 0

    def _fopen(self, path, mode):
        body = self._op(OP_OPEN, struct.pack("<Q", mode) + self._path(path))
        if len(body) < 8:
            raise ServiceError("AFC open without handle")
        return struct.unpack_from("<Q", body)[0]

    def _fclose(self, handle):
        self._op(OP_CLOSE, struct.pack("<Q", handle))

    def write_file(self, path, f, total, progress=lambda done, total: None, there=0):
        """Writes `total` bytes from the file object `f` to `path`, after the
        `there` of them it has already, 1 MiB per write, as libimobiledevice's afcclient and idevice use (each write is
        a round trip to the device)."""
        f.seek(there)           # before the open, which empties the file on the iPhone
        handle = self._fopen(path, APPEND if there else WRITE_TRUNCATE)
        sent = there
        try:
            while True:
                chunk = f.read(1 << 20)
                if not chunk:
                    break
                self._op(OP_WRITE, struct.pack("<Q", handle), chunk)
                sent += len(chunk)
                progress(sent, total)
        except BaseException:
            try:
                self._fclose(handle)
            except Exception:
                pass
            raise
        self._fclose(handle)

    def read_file(self, path, limit):
        handle = self._fopen(path, READ)
        out = bytearray()
        try:
            while len(out) < limit:
                block = self._op(OP_READ, struct.pack("<QQ", handle, 256 * 1024))
                if not block:
                    break
                out += block
        finally:
            try:
                self._fclose(handle)
            except Exception:
                pass
        return bytes(out)


def crash_reports(session, pick, most):
    """The crash reports iOS keeps for Analytics Data that `pick` chooses from
    their paths: [(path, bytes)], `most` bytes of each. Nothing is removed
    from the iPhone."""
    afc = Afc(ServiceConn.open(session, CRASHES))
    try:
        paths = afc.read_dir("/")
        try:
            paths += ["Retired/" + name for name in afc.read_dir("/Retired")]
        except ServiceError:
            pass                # nothing retired yet
        return [(path, afc.read_file("/" + path, most)) for path in pick(paths)]
    finally:
        afc.close()


# --- installation_proxy -----------------------------------------------------------

STAGING = "/PublicStaging"


def clear_staging(session):
    """Deletes the packages siboot X left in the iPhone's staging folder: the one just installed, and those of an
    install that was stopped in the middle, which took their whole size for good."""
    try:
        afc = Afc.open(session)
        try:
            for name in afc.read_dir(STAGING):
                if name.startswith("sibootx-") and name.endswith(".ipa"):
                    afc.remove(STAGING + "/" + name)
        finally:
            afc.close()
    except Exception as e:
        log("install: staging folder not cleared: %s" % e)


# How many times an upload whose connection went is made again, over a new tunnel.
LOST_TRIES = 8


def install(session, ipa, progress, reopen=None):
    """Uploads the IPA at `ipa` (read from the file a piece at a time) to
    /PublicStaging and installs it as a developer package. InstallUnconfirmed
    when iOS's answer to the install was lost. `reopen` gives a new tunnel
    when this one goes, or falls silent, before iOS has the package: the
    upload goes on there from what the iPhone has."""
    remote, tries = STAGING + "/sibootx-%s.ipa" % uuid.uuid4().hex[:12], 0
    clear_staging(session)
    while True:
        try:
            _upload(session, ipa, remote, progress)
            break
        except (TcpError, TimeoutError) as e:
            tries += 1
            if reopen is None or tries > LOST_TRIES:
                raise
            log("install: the connection went (%s); a new tunnel, try %d of %d" % (e, tries, LOST_TRIES))
            session = reopen(tries)
    _install_staged(session, remote, progress)


def _upload(session, ipa, remote, progress):
    """Puts the IPA at `remote`, going on from what is there already."""
    started = time.monotonic()
    size = os.path.getsize(ipa)
    afc = Afc.open(session)
    try:
        try:
            afc.mkdir(STAGING)
        except ServiceError:
            pass
        there = afc.size(remote)
        if not 0 < there <= size:
            there = 0
        if there:
            log("install: %d of %d MB on the iPhone already: going on from there" % (there // 1000000, size // 1000000))
        with open(ipa, "rb") as f:
            told = [started]

            def went(done, total):
                now = time.monotonic()
                if now - told[0] >= 10:
                    told[0] = now
                    log("install: %d of %d MB there after %d s, %d segments sent again" % (
                        done // 1000000, total // 1000000, now - started, afc.resent()))
                progress("Sending", done * 100 // max(total, 1))
            afc.write_file(remote, f, size, went, there)
    finally:
        afc.close()
    secs = max(time.monotonic() - started, 0.001)
    log("install: sent %d MB in %.1f s (%.1f MB/s)" % ((size - there) // 1000000, secs, (size - there) / 1e6 / secs))


def _install_staged(session, remote, progress):
    unconfirmed = False
    try:
        s = ServiceConn.open(session, INSTALL)
        try:
            s.send({"Command": "Install", "ClientOptions": {"PackageType": "Developer"}, "PackagePath": remote})
            while True:
                try:
                    reply = s.recv(timeout=300)
                except (TcpError, TimeoutError) as e:
                    unconfirmed = True
                    log("install: iOS's answer was lost: %s" % e)
                    raise InstallUnconfirmed("iOS's answer to the install was lost: check whether the app is on the "
                                             "iPhone before you try again") from e
                if "Error" in reply:
                    raise ServiceError("install failed: %s %s" % (reply.get("Error") or "error",
                                                                   reply.get("ErrorDescription") or ""))
                status = reply.get("Status") or ""
                if status == "Complete":
                    return
                pct = reply.get("PercentComplete")
                progress(status, pct if isinstance(pct, int) else 0)
        finally:
            s.close()
    finally:
        if not unconfirmed:
            clear_staging(session)


def uninstall(session, bundle_id):
    s = ServiceConn.open(session, INSTALL)
    try:
        s.send({"Command": "Uninstall", "ApplicationIdentifier": bundle_id})
        while True:
            reply = s.recv(timeout=120)
            if "Error" in reply:
                raise ServiceError("uninstall failed: %r" % reply["Error"])
            if reply.get("Status") == "Complete":
                return
    finally:
        s.close()


def install_profile(session, profile):
    """Installs a provisioning profile (misagent, as idevice's MIT client and
    AltServer/SideStore's refresh use it): an installed app signed with a
    certificate the profile lists runs until the new profile expires."""
    s = ServiceConn.open(session, MISAGENT)
    try:
        reply = s.request({"MessageType": "Install", "Profile": profile, "ProfileType": "Provisioning"})
    finally:
        s.close()
    status = reply.get("Status")
    if status != 0:
        raise ServiceError("the iPhone refused the profile (status %r)" % (status,))


def install_profiles(session, blobs):
    """Installs several provisioning profiles through one misagent connection (the quick refresh's), each
    request on it after the other; a connection that ends is opened again once, for the rest. Per profile, in
    order: "" when the iPhone took it, else why not."""
    out, s = [], None
    try:
        for profile in blobs:
            for attempt in (0, 1):
                try:
                    if s is None:
                        s = ServiceConn.open(session, MISAGENT)
                    reply = s.request({"MessageType": "Install", "Profile": profile, "ProfileType": "Provisioning"})
                    status = reply.get("Status")
                    out.append("" if status == 0 else "the iPhone refused the profile (status %r)" % (status,))
                    break
                except Exception as e:      # the tunnel's own errors too (TcpError, a timeout)
                    if s is not None:
                        s.close()
                        s = None
                    if attempt:
                        out.append(str(e) or type(e).__name__)
    finally:
        if s is not None:
            s.close()
    return out


def profiles(session):
    """Every provisioning profile on the iPhone (misagent CopyAll), as the
    signed blobs installd keeps."""
    s = ServiceConn.open(session, MISAGENT)
    try:
        reply = s.request({"MessageType": "CopyAll", "ProfileType": "Provisioning"})
    finally:
        s.close()
    status = reply.get("Status")
    if isinstance(status, int) and status != 0:
        raise ServiceError("the iPhone didn't list its profiles (status %d)" % status)
    payload = reply.get("Payload")
    return [bytes(p) for p in payload if isinstance(p, bytes)] if isinstance(payload, list) else []


def remove_profile(session, uuid):
    """Removes the provisioning profile `uuid` (misagent Remove, as
    pymobiledevice3's and idevice's clients send it): the apps it covers stop
    opening unless another profile covers them."""
    s = ServiceConn.open(session, MISAGENT)
    try:
        reply = s.request({"MessageType": "Remove", "ProfileID": uuid, "ProfileType": "Provisioning"})
    finally:
        s.close()
    status = reply.get("Status")
    if status != 0:
        raise ServiceError("the iPhone didn't remove the profile (status %r)" % (status,))


def installed_apps(session):
    """User apps: bundle id, names, version, signer, entitlements."""
    s = ServiceConn.open(session, INSTALL)
    try:
        s.send({"Command": "Browse", "ClientOptions": {"ApplicationType": "User", "ReturnAttributes": [
            "CFBundleIdentifier", "CFBundleDisplayName", "CFBundleName", "CFBundleExecutable",
            "CFBundleShortVersionString", "CFBundleVersion", "SignerIdentity", "ProfileValidated", "Path",
            "Entitlements", "MadeiraSigningAccountVersion"]}})
        apps = []
        while True:
            reply = s.recv()
            listed = reply.get("CurrentList")
            if isinstance(listed, list):
                apps += [a for a in listed if isinstance(a, dict)]
            if "Error" in reply:
                raise ServiceError("listing apps failed: %r" % reply["Error"])
            if reply.get("Status") == "Complete":
                return apps
    finally:
        s.close()


# --- AMFI ------------------------------------------------------------------------

SHOW_DEVELOPER_MODE, TURN_ON_DEVELOPER_MODE = 0, 1


def developer_mode_request(session, action):
    """Asks AMFI to show Developer Mode's switch under Settings › Privacy &
    Security (SHOW_DEVELOPER_MODE) or to turn it on, which restarts the
    iPhone and which iOS allows only without a passcode (TURN_ON_…). AMFI
    answers one request per connection."""
    s = ServiceConn.open(session, AMFI)
    try:
        reply = s.request({"action": action})
    finally:
        s.close()
    if "success" not in reply:
        raise ServiceError("AMFI refused: %r" % (reply.get("Error") or reply.get("error") or reply))


# --- house_arrest ------------------------------------------------------------------

def app_container(session, bundle_id, documents_only):
    """AFC rooted in an app's container (VendContainer) or Documents (VendDocuments)."""
    s = ServiceConn.open(session, HOUSE_ARREST)
    try:
        reply = s.request({"Command": "VendDocuments" if documents_only else "VendContainer",
                           "Identifier": bundle_id})
        if "Error" in reply:
            raise ServiceError("cannot open the container of %s: %r" % (bundle_id, reply["Error"]))
    except BaseException:
        s.close()
        raise
    return Afc(s)
