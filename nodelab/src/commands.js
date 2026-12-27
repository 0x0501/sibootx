'use strict';
// The commands besides `refresh`, `openjit`, `install` and `expiry` (main.js):
// what iLoader X's Shortcuts actions do. Port of ashell/sibootx/commands.py.
//
//     node sibootx.js location               where the location is set
//     node sibootx.js location PLACE | reset
//     node sibootx.js places                 the saved places
//     node sibootx.js places add NAME PLACE
//     node sibootx.js places remove NAME
//     node sibootx.js route FILE [SPEED]     moves along the way in a file
//     node sibootx.js route [from PLACE] to PLACE [walk | cycle | drive]
//     node sibootx.js route stop
//     node sibootx.js pairing save [FOLDER] | import FILE | apps
//     node sibootx.js devmode                shows Developer Mode in Settings
//     node sibootx.js loopback               on or off
//
// A PLACE is a saved place's name, coordinates as maps copy them, or anything
// the map's search finds. Each command is done by the siboot X that runs (they
// can be typed in its console too, without `node sibootx.js`), or else here,
// without the page, as `refresh` is. An iPhone keeps a location only while
// siboot X goes on telling it: with none running, the command itself does,
// with its page open for the Picture in Picture that keeps Node.js Lab running.

const fs = require('fs');
const os = require('os');
const path = require('path');
const nodeCrypto = require('crypto');

const held = require('./held');
const location = require('./location');
const main = require('./main');
const maps = require('./maps');
const routes = require('./routes');
const { line: log } = require('./log');
const { Event } = require('./util');

const OWN = 'This iPhone is using its own location.';

class Usage extends Error {}         // not a command siboot X knows: its usage is shown
class Refused extends Error {}       // why a command can't be done, before any siboot X was asked

const lower = s => s.slice(0, 1).toLowerCase() + s.slice(1);
const same = (a, b) => a.toLowerCase() === b.toLowerCase();

/** The command's exit status. `there`: the siboot X that runs, if any. */
async function run(argv, there) {
  try { return await KNOWN[argv[0]](argv.slice(1), there); } catch (e) {
    if (e instanceof Usage) { main.say(main.USAGE); return 2; }
    if (e instanceof Refused) { main.say(main.oneLine(e.message)); return 1; }
    throw e;
  }
}

const pathOf = text => path.resolve(text === '~' || text.startsWith('~/') ? path.join(os.homedir(), text.slice(1)) : text);
const isA = (p, what) => { try { return fs.statSync(p)[what](); } catch (e) { return false; } };

/** The file a command names, its name in one word or, unquoted, in several. */
function fileOf(words) {
  const p = pathOf(words.join(' '));
  if (!isA(p, 'isFile')) throw new Refused(`There's no file ${p}.`);
  return p;
}

/** What the running siboot X does at once. */
async function asked(there, request, failing, said = '') {
  const reply = (await there.ask('api/action', request)) || {};
  if (reply.ok !== true) throw new Refused(`${failing}: ${reply.message || "siboot X didn't answer."}`);
  main.say(said || main.oneLine(reply.message || 'Done.'));
  return 0;
}

/** A task with no siboot X running, without the page, as a refresh. `then` goes on with the App once it went well. */
async function here(tool, title, job, failing, then = null) {
  const { App } = require('./app');
  held.start();
  main.loopback(true);
  try {
    const app = new App();
    app.headless = true;               // no page: Mobile Data Mode isn't offered
    try {
      if (!app.spawnTask(tool, title, job)) { main.say(failing + ': siboot X is busy.'); return 1; }
      const code = await main.followHere(app, failing);
      if (code === 0 && then !== null) await then(app);
      return code;
    } finally {
      await app.location.shut();
      await app.dropSession();
    }
  } finally {
    main.loopback(false);
    held.stop();
  }
}

// ------------------------------------------------------------------- places

/** [coordinates, its name] of what a command calls a place. */
async function place(text, failing) {
  text = text.trim();
  const at = routes.coordinate(text);
  if (at) return [at, ''];
  const kept = location.saved().find(p => same(p.name, text));
  if (kept) return [kept.at, kept.name];
  let found;
  try { found = await maps.search(text); } catch (e) {
    if (!(e instanceof maps.MapError)) throw e;
    throw new Refused(`${failing}: ${lower(e.message)}`);
  }
  if (!found.length) throw new Refused(`${failing}: there's no saved place called ${text}, and the map knows none.`);
  return [found[0].at, [found[0].name, found[0].where].filter(Boolean).join(', ')];
}

/** A location the iPhone has to be told again and again. */
function told(request, failing, there) {
  if (there) return main.followThere(there, { ...request, action: 'location' }, failing);
  return here('location', location.TITLE, x => x.location.ask(request), failing, holdOn);
}

/** Goes on until the iPhone has its own location back. siboot X's page is open meanwhile: it starts the Picture in
 *  Picture, and the next command finds this one there. */
async function holdOn(app) {
  const web = require('./web');
  const saved = main.Running.load(), over = new Event();
  const running = new main.Running(await main.freePort(saved ? saved.port : null), saved ? saved.key : nodeCrypto.randomBytes(16).toString('hex'));
  app.headless = false;
  const server = new web.Web(app, running.port, running.key, () => over.set());
  let open = true;
  try { await server.start(); } catch (e) {
    log(`siboot X can't answer on port ${running.port}: ${e.message}`);
    open = false;
  }
  if (open) { running.save(); server.watch(); }
  main.say(`The location is held while ${require('./host').appName()} runs this. ` +
    (open ? 'Open siboot X for the Picture in Picture that keeps it running behind other apps:' : 'Keep it in front.'));
  if (open) main.say('  ' + running.url());
  main.say('location reset or quit, typed here, ends it.');
  const lines = main.typedLines({});
  const typed = raw => {
    const words = main.shellWords(raw.trim()) || [];
    if (words[0] === 'sibootx') words.shift();
    if (['q', 'quit', 'exit'].includes(words[0])) over.set();
    else if (KNOWN[words[0]] && open) run(words, running).catch(e => main.say(e.message));
  };
  lines.listeners.add(typed);
  try { while (app.location.at && !await over.wait(1000)); } finally {
    lines.stop();
    server.stop();
  }
  const { task } = app.snapshot();
  if (task && task.error) main.say(main.oneLine(task.error));
}

async function heldAt(there, failing) {
  const state = await there.ask('api/state');
  if (state === null) throw new Refused(failing + ": siboot X didn't answer.");
  return (state.location || {}).at;
}

async function where(words, there) {
  const failing = "Can't set the location";
  if (!words.length) {
    const at = there ? await heldAt(there, "Can't tell") : null;
    const named = at && location.saved().find(p => p.at[0] === at[0] && p.at[1] === at[1]);
    main.say(at ? routes.shown(at) + (named ? ` (${named.name})` : '') : OWN);
    return 0;
  }
  if (words.length === 1 && words[0] === 'reset') {
    if (there) return asked(there, { action: 'location', do: 'reset' }, "Can't reset the location", OWN);
    main.say(OWN);
    return 0;
  }
  const [at, name] = await place(words.join(' '), failing);
  return told({ do: 'set', at, name }, failing, there);
}

async function places(words, there) {
  const failing = "Can't save the place";
  if (!words.length) {
    const all = location.saved();
    for (const p of all) main.say(`${p.name}: ${routes.shown(p.at)}`);
    if (!all.length) main.say('No saved places.');
    return 0;
  }
  if (words[0] === 'add' && words.length > 2) {
    const [at] = await place(words.slice(2).join(' '), failing), said = `Saved ${words[1]}.`;
    if (there) return asked(there, { action: 'location', do: 'place_save', name: words[1], at }, failing, said);
    new location.Location(null).savePlace(words[1], at);
    main.say(said);
    return 0;
  }
  if (words[0] === 'remove' && words.length > 1) {
    const name = words.slice(1).join(' '), found = location.saved().find(p => same(p.name, name));
    if (!found) throw new Refused(`There's no saved place called ${name}.`);
    const said = `Removed ${found.name}.`;
    if (there) return asked(there, { action: 'location', do: 'place_delete', id: found.id }, "Can't remove the place", said);
    new location.Location(null).deletePlace(found.id);
    main.say(said);
    return 0;
  }
  throw new Usage();
}

async function route(words, there) {
  const failing = "Can't play the route";
  if (words.length === 1 && words[0] === 'stop') {
    if (there) {
      return asked(there, { action: 'location', do: 'stop' }, "Can't stop the route",
        'Route stopped. This iPhone stays where it got to.');
    }
    throw new Refused('No route is playing.');
  }
  const last = words.length > 1 ? words[words.length - 1].toLowerCase() : '';
  const pace = [...Object.keys(routes.PACES), routes.RECORDED].includes(last) ? last : '';
  if (pace) words = words.slice(0, -1);
  if (!words.length) throw new Usage();
  if (words[0] === 'from' || words[0] === 'to') {
    const i = words.slice(0, -1).indexOf('to');
    if (i < 0 || i === 1 || pace === routes.RECORDED) throw new Usage();
    if (i === 0 && !(there && await heldAt(there, failing))) {
      throw new Refused(`${failing}: set a location first, or say where it starts: route from PLACE to PLACE.`);
    }
    const [at, name] = await place(words.slice(i + 1).join(' '), failing);
    const request = { do: 'travel', at, name, mode: pace || routes.WALK };
    if (i) [request.start, request.start_name] = await place(words.slice(1, i).join(' '), failing);
    return told(request, failing, there);
  }
  const p = fileOf(words);
  return told({ do: 'file', name: path.basename(p), data: fs.readFileSync(p).toString('base64'), speed: pace }, failing, there);
}

// --------------------------------------------------------------- the iPhone

async function pairing(words, there) {
  const appMod = require('./app');
  if (words.length === 1 && words[0] === 'apps') {
    const failing = "Can't write the pairing file into your apps";
    if (there) return main.followThere(there, { action: 'write_pairing' }, failing);
    return here('pairing', 'Writing the pairing', x => x.writePairing(), failing);
  }
  if (words[0] === 'save') {
    const folder = pathOf(words.slice(1).join(' ') || '.');
    if (!isA(folder, 'isDirectory')) throw new Refused(`There's no folder ${folder}.`);
    let file;
    try {
      file = new appMod.App().exportPairing();
      fs.writeFileSync(path.join(folder, file.name), Buffer.from(file.data, 'base64'));
    } catch (e) { throw new Refused("Can't save the pairing file: " + appMod.words(e)); }
    log('pairing: saved by a command');
    main.say(`Saved ${file.name}. Whoever has it can install apps on this iPhone and read their data: delete it once you've used it.`);
    return 0;
  }
  if (words[0] === 'import' && words.length > 1) {
    const failing = "Can't import the pairing file", p = fileOf(words.slice(1));
    const data = fs.readFileSync(p).toString('base64'), name = path.basename(p);
    if (there) return asked(there, { action: 'import_pairing', name, data }, failing);
    try { main.say(main.oneLine(new appMod.App().importPairing(data, name)[1])); } catch (e) {
      throw new Refused(`${failing}: ${appMod.words(e)}`);
    }
    return 0;
  }
  throw new Usage();
}

async function devmode(words, there) {
  if (words.length) throw new Usage();
  const failing = "Can't show Developer Mode";
  if (there) return main.followThere(there, { action: 'devmode_show' }, failing);
  return here('pairing', 'Developer Mode', x => x.developerMode(false), failing);
}

async function loopback(words, there) {
  if (words.length) throw new Usage();
  if (there) {
    // Answered at once, with no task to follow.
    const reply = (await there.ask('api/action', { action: 'check', now: true }, 15)) || {};
    main.say(reply.on === true ? 'on' : 'off');
    return 0;
  }
  return here('pairing', 'Loopback', async app => {
    await app.checkLoopback();
    return app.snapshotDevice().vpn === true ? 'on' : 'off';
  }, "Can't tell");
}

const KNOWN = { location: where, places, route, pairing, devmode, loopback };

module.exports = { OWN, run };
