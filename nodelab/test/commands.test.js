'use strict';
// The commands of commands.js: each through a running siboot X (its page's own
// address) and with none running (ashell/tests/test_commands.py).
const h = require('./helpers');
const { test, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert');
const fs = require('fs');

process.env.SIBOOTX_NO_STDIN = '1';
const appMod = require('../src/app');
const commands = require('../src/commands');
const location = require('../src/location');
const main = require('../src/main');
const maps = require('../src/maps');
const state = require('../src/state');
const web = require('../src/web');

const same = assert.deepStrictEqual;
const patch = h.patcher();
const GPX = Buffer.from('<gpx><trk><trkseg><trkpt lat="45" lon="9"/><trkpt lat="45.001" lon="9"/></trkseg></trk></gpx>');
let told, server, siboot, out;

beforeEach(() => {
  state.removeTree(state.home());
  fs.mkdirSync(state.home(), { recursive: true });
  told = []; server = null; out = '';
  const ask = async function (r) { told.push(r); this.at = r.at || [45, 9]; return 'Location set.'; };
  patch(location.Location.prototype, 'ask', ask);
  patch(location.Location.prototype, 'set', function (at, name = '') { return ask.call(this, { at, name }); });
  patch(location.Location.prototype, 'move', async () => null);
  patch(location.Location.prototype, 'reset', async function () { this.at = null; return 'Location reset.'; });
  patch(main, 'loopback', () => {});
  patch(main, 'write', t => { out += t; });
});
afterEach(async () => { if (server) server.stop(); if (siboot) await siboot.running; patch.restore(); });

async function serve() {
  siboot = new appMod.App();
  const running = new main.Running(await main.freePort(null), 'a'.repeat(32));
  server = new web.Web(siboot, running.port, running.key, () => {});
  await server.start();
  running.save();
}
async function typed(...argv) {
  out = '';
  const code = await main.main(argv);
  return [code, out.trim()];
}

test('places', async () => {
  for (const running of [false, true]) {
    if (running) await serve();
    same(await typed('places'), [0, 'No saved places.']);
    same(await typed('places', 'add', 'Home', '45.5,', '9.25'), [0, 'Saved Home.']);
    assert.match((await typed('places'))[1], /Home: 45\.5/);
    same(await typed('places', 'remove', 'home'), [0, 'Removed Home.']);
    same(await typed('places', 'remove', 'home'), [1, "There's no saved place called home."]);
  }
  assert.strictEqual((await typed('places', 'add', 'Home'))[0], 2);
});

test('a location through the running one', async () => {
  await serve();
  same(await typed('location'), [0, commands.OWN]);
  await typed('places', 'add', 'Home', '45.5, 9.25');
  same(await typed('location', 'home'), [0, 'Location set.']);
  assert.match((await typed('location'))[1], /\(Home\)/);
  same(await typed('route', 'to', '46,', '9'), [0, 'Location set.']);
  const last = told[told.length - 1];
  same([last.do, last.mode, last.at], ['travel', 'walk', [46, 9]]);
  same(await typed('location', 'reset'), [0, commands.OWN]);
  const [code, text] = await typed('route', 'to', '46, 9');
  same([code, text.includes('set a location first')], [1, true]);
});

test('a location held by the command, until another gives it back', async () => {
  let over = false;
  const held = commands.run(['location', '45,', '9'], null).then(code => { over = true; return code; });
  const there = await h.until(async () => { const r = main.Running.load(); return r && await r.answers() && r; }, 'its address');
  assert.ok(!over);
  assert.strictEqual(await commands.run(['location', 'reset'], there), 0);
  assert.strictEqual(await held, 0);
  assert.ok(!await there.answers());
});

test('a place the map finds', async () => {
  await serve();
  patch(maps, 'search', async text => (text === 'paris' ? [{ at: [48, 2], name: 'Paris', where: 'France' }] : []));
  assert.strictEqual((await typed('location', 'paris'))[0], 0);
  const last = told[told.length - 1];
  same([last.at, last.name], [[48, 2], 'Paris, France']);
  assert.match((await typed('location', 'nowhere'))[1], /the map knows none/);
  patch(maps, 'search', async () => { throw new maps.MapError("The map didn't answer"); });
  same(await typed('location', 'rome'), [1, "Can't set the location: the map didn't answer"]);
});

test('a route in a file named from where it was typed', async () => {
  await serve();
  fs.writeFileSync(state.path('my way.gpx'), GPX);
  const before = process.cwd();
  process.chdir(state.home());
  try {
    assert.strictEqual((await typed('route', 'my way.gpx', 'cycle'))[0], 0);
    const last = told[told.length - 1];
    same([last.speed, Buffer.from(last.data, 'base64')], ['cycle', GPX]);
    assert.match((await typed('route', 'other.gpx'))[1], /There's no file/);
  } finally { process.chdir(before); }
  for (const wrong of [['route'], ['route', 'from', 'a'], ['route', 'from', 'to', 'b'], ['pairing'], ['devmode', 'x'], ['loopback', 'x']]) {
    assert.strictEqual((await typed(...wrong))[0], 2, String(wrong));
  }
});

test("the iPhone's", async () => {
  const App = appMod.App.prototype;
  patch(App, 'developerMode', async on => { assert.ok(!on); return 'Shown.'; });
  patch(App, 'writePairing', async () => 'Written.');
  patch(App, 'checkLoopback', async function () { this.i.device.vpn = true; });
  patch(App, 'importPairing', (data, name) => [null, `${name}: ${Buffer.from(data, 'base64')}`]);
  patch(appMod.App, 'pairingFile', () => ({ name: 'rp.plist', data: Buffer.from('p').toString('base64') }));
  fs.writeFileSync(state.path('in.plist'), 'x');
  for (const running of [false, true]) {
    if (running) await serve();
    same(await typed('devmode'), [0, 'Shown.']);
    same(await typed('pairing', 'apps'), [0, 'Written.']);
    same(await typed('loopback'), [0, 'on']);
    same(await typed('pairing', 'import', state.path('in.plist')), [0, 'in.plist: x']);
    const [code, text] = await typed('pairing', 'save', state.home());
    same([code, text.startsWith('Saved rp.plist.')], [0, true], text);
    fs.unlinkSync(state.path('rp.plist'));
  }
  assert.match((await typed('pairing', 'save', '/nowhere/at/all'))[1], /There's no folder/);
});
