"""The commands besides `refresh`, `openjit`, `install` and `expiry` (main.py),
for the terminal and for Shortcuts: what iLoader X's Shortcuts actions do.

    sibootx location               where the location is set
    sibootx location PLACE | reset
    sibootx places                 the saved places
    sibootx places add NAME PLACE
    sibootx places remove NAME
    sibootx route FILE [SPEED]     moves along the way in a file
    sibootx route [from PLACE] to PLACE [walk | cycle | drive]
    sibootx route stop
    sibootx pairing save [FOLDER] | import FILE | apps
    sibootx devmode                shows Developer Mode in Settings
    sibootx loopback               on or off

A PLACE is a saved place's name, coordinates as maps copy them, or anything
the map's search finds. Each command is done by the siboot X that runs, or
else here, without the page, as `refresh` is. An iPhone keeps a location only
while siboot X goes on telling it: with none running, the command itself does,
until `sibootx location reset` in another window, or Ctrl-C in its own."""

import base64
import os
import threading

from . import held, location, main, maps, routes
from .log import line as log

OWN = "This iPhone is using its own location."


class Usage(Exception):
    """Not a command siboot X knows: its usage is shown."""


class Refused(Exception):
    """Why a command can't be done, before any siboot X was asked."""


def run(argv, there, folder=None):
    """The command's exit status. `there`: the siboot X that runs, if any.
    `folder`: where it was typed, for the files it names."""
    typed_in.folder = folder or os.getcwd()
    try:
        return KNOWN[argv[0]](argv[1:], there)
    except Usage:
        main.say(main.USAGE)
        return 2
    except Refused as why:
        main.say(main.one_line(why))
        return 1


typed_in = threading.local()


def _path(text):
    return os.path.abspath(os.path.join(typed_in.folder, os.path.expanduser(text)))


def _file(words):
    """The file a command names, its name in one word or, unquoted, in
    several."""
    path = _path(" ".join(words))
    if not os.path.isfile(path):
        raise Refused("There's no file %s." % path)
    return path


def _asked(there, request, failing, said=""):
    """What the running siboot X does at once."""
    reply = there.ask("api/action", request) or {}
    if reply.get("ok") is not True:
        raise Refused("%s: %s" % (failing, reply.get("message") or "siboot X didn't answer."))
    main.say(said or main.one_line(reply.get("message") or "Done."))
    return 0


def _here(tool, title, job, failing, then=None):
    """A task with no siboot X running, without the page, as a refresh. `then`
    goes on with the App once it went well."""
    from . import app as app_mod
    held.start()
    main.loopback(True)
    try:
        app = app_mod.App()
        app.headless = True               # no page: Mobile Data Mode isn't offered
        try:
            if not app.spawn_task(tool, title, job):
                main.say("%s: siboot X is busy." % failing)
                return 1
            code = main.follow_here(app, failing)
            if code == 0 and then is not None:
                then(app)
            return code
        finally:
            app.location.shut()
            app.drop_session()
    finally:
        main.loopback(False)


# ------------------------------------------------------------------- places

def place(text, failing):
    """(coordinates, its name) of what a command calls a place."""
    text = text.strip()
    at = routes.coordinate(text)
    if at:
        return list(at), ""
    for p in location.saved():
        if p["name"].casefold() == text.casefold():
            return p["at"], p["name"]
    try:
        found = maps.search(text)
    except maps.MapError as why:
        raise Refused("%s: %s" % (failing, str(why)[:1].lower() + str(why)[1:]))
    if not found:
        raise Refused("%s: there's no saved place called %s, and the map knows none." % (failing, text))
    return found[0]["at"], ", ".join(filter(None, (found[0]["name"], found[0]["where"])))


def _told(request, failing, there):
    """A location the iPhone has to be told again and again."""
    request = dict(request, action="location")
    if there:
        return main.follow_there(there, request, failing)
    return _here("location", location.TITLE, lambda x: x.location.ask(request), failing, _hold)


def _hold(app):
    """Goes on until the iPhone has its own location back. siboot X's address
    answers meanwhile, as if its page were open: the next command finds this
    one there, and so does the page when sibootx is typed."""
    from . import web
    main.say("Keep this window open. sibootx location reset, or Ctrl-C here, ends it.")
    saved, over = main.Running.load(), threading.Event()
    running = main.Running(main.free_port(saved.port if saved else None), saved.key if saved else os.urandom(16).hex())
    app.headless = False
    server = web.Web(app, running.port, running.key, over.set)
    try:
        server.start()
    except OSError as e:
        log("siboot X can't answer on port %d: %s" % (running.port, e))
        server = None
    else:
        running.save()
        threading.Thread(target=server.watch, daemon=True, name="watch").start()
    try:
        while app.location.at and not over.wait(1):
            pass
    except KeyboardInterrupt:
        pass
    finally:
        if server is not None:
            server.stop()
    task = app.snapshot()["task"]
    if task and task.get("error"):
        main.say(main.one_line(task["error"]))


def _held_at(there, failing):
    state = there.ask("api/state")
    if state is None:
        raise Refused("%s: siboot X didn't answer." % failing)
    return (state.get("location") or {}).get("at")


def where(words, there):
    failing = "Can't set the location"
    if not words:
        at = _held_at(there, "Can't tell") if there else None
        named = next((p["name"] for p in location.saved() if at and tuple(p["at"]) == tuple(at)), "")
        main.say(OWN if not at else routes.shown(tuple(at)) + (" (%s)" % named if named else ""))
        return 0
    if words == ["reset"]:
        if there:
            return _asked(there, {"action": "location", "do": "reset"}, "Can't reset the location", OWN)
        main.say(OWN)
        return 0
    at, name = place(" ".join(words), failing)
    return _told({"do": "set", "at": at, "name": name}, failing, there)


def places(words, there):
    failing = "Can't save the place"
    if not words:
        for p in location.saved():
            main.say("%s: %s" % (p["name"], routes.shown(tuple(p["at"]))))
        if not location.saved():
            main.say("No saved places.")
        return 0
    if words[0] == "add" and len(words) > 2:
        at, _ = place(" ".join(words[2:]), failing)
        said = "Saved %s." % words[1]
        if there:
            return _asked(there, {"action": "location", "do": "place_save", "name": words[1], "at": at}, failing, said)
        location.Location(None).save_place(words[1], at)
        main.say(said)
        return 0
    if words[0] == "remove" and len(words) > 1:
        name = " ".join(words[1:])
        found = next((p for p in location.saved() if p["name"].casefold() == name.casefold()), None)
        if found is None:
            raise Refused("There's no saved place called %s." % name)
        said = "Removed %s." % found["name"]
        if there:
            return _asked(there, {"action": "location", "do": "place_delete", "id": found["id"]},
                          "Can't remove the place", said)
        location.Location(None).delete_place(found["id"])
        main.say(said)
        return 0
    raise Usage


def route(words, there):
    failing = "Can't play the route"
    if words == ["stop"]:
        if there:
            return _asked(there, {"action": "location", "do": "stop"}, "Can't stop the route",
                          "Route stopped. This iPhone stays where it got to.")
        raise Refused("No route is playing.")
    pace = words[-1].lower() if len(words) > 1 and words[-1].lower() in (*routes.PACES, routes.RECORDED) else ""
    words = words[:-1] if pace else words
    if not words:
        raise Usage
    if words[0] in ("from", "to"):
        if "to" not in words[:-1] or pace == routes.RECORDED:
            raise Usage
        i = words.index("to")
        if i == 1:
            raise Usage
        if i == 0 and not (there and _held_at(there, failing)):
            raise Refused("%s: set a location first, or say where it starts: sibootx route from PLACE to PLACE." % failing)
        to, name = place(" ".join(words[i + 1:]), failing)
        request = {"do": "travel", "at": to, "name": name, "mode": pace or routes.WALK}
        if i:
            request["start"], request["start_name"] = place(" ".join(words[1:i]), failing)
        return _told(request, failing, there)
    path = _file(words)
    with open(path, "rb") as f:
        data = f.read()
    return _told({"do": "file", "name": os.path.basename(path), "data": base64.b64encode(data).decode(), "speed": pace},
                 failing, there)


# --------------------------------------------------------------- the iPhone

def pairing(words, there):
    from . import app as app_mod
    if words == ["apps"]:
        failing = "Can't write the pairing file into your apps"
        if there:
            return main.follow_there(there, {"action": "write_pairing"}, failing)
        return _here("pairing", "Writing the pairing", lambda x: x.write_pairing(), failing)
    if words[:1] == ["save"]:
        folder = _path(" ".join(words[1:]) or ".")
        if not os.path.isdir(folder):
            raise Refused("There's no folder %s." % folder)
        try:
            file = app_mod.App().export_pairing()
            path = os.path.join(folder, file["name"])
            with open(path, "wb") as f:
                f.write(base64.b64decode(file["data"]))
        except (app_mod.Failure, OSError) as why:
            raise Refused("Can't save the pairing file: %s" % app_mod.words(why))
        log("pairing: saved by a command")
        main.say("Saved %s. Whoever has it can install apps on this iPhone and read their data: delete it once "
                 "you've used it." % file["name"])
        return 0
    if words[:1] == ["import"] and len(words) > 1:
        failing, path = "Can't import the pairing file", _file(words[1:])
        with open(path, "rb") as f:
            data, name = base64.b64encode(f.read()).decode(), os.path.basename(path)
        if there:
            return _asked(there, {"action": "import_pairing", "name": name, "data": data}, failing)
        try:
            main.say(main.one_line(app_mod.App().import_pairing(data, name)[1]))
        except (app_mod.Failure, OSError, ValueError) as why:
            raise Refused("%s: %s" % (failing, app_mod.words(why)))
        return 0
    raise Usage


def devmode(words, there):
    if words:
        raise Usage
    failing = "Can't show Developer Mode"
    if there:
        return main.follow_there(there, {"action": "devmode_show"}, failing)
    return _here("pairing", "Developer Mode", lambda x: x.developer_mode(False), failing)


def loopback(words, there):
    if words:
        raise Usage
    if there:
        # Answered at once, with no task to follow.
        reply = there.ask("api/action", {"action": "check", "now": True}, timeout=15) or {}
        main.say("on" if reply.get("on") is True else "off")
        return 0

    def check(app):
        app.check_loopback()
        return "on" if app.snapshot_device()["vpn"] is True else "off"
    return _here("pairing", "Loopback", check, "Can't tell")


KNOWN = {"location": where, "places": places, "route": route, "pairing": pairing, "devmode": devmode,
         "loopback": loopback}
