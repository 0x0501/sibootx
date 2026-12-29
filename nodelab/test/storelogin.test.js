'use strict';
// The sign-in a store goes on with by itself (apple/storelogin.js), against an
// anisette server that reads an identifier as the public ones do: base64, of
// which it takes the first 16 bytes. The Python build's tests/test_storelogin.py.
require('./helpers');
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const { App } = require('../src/app');
const accounts = require('../src/apple/accounts');
const anisette = require('../src/apple/anisette');
const catalog = require('../src/catalog');
const courier = require('../src/courier');
const gsa = require('../src/apple/gsa');
const handoff = require('../src/handoff');
const http = require('../src/http');
const plist = require('../src/plist');
const services = require('../src/device/services');
const sources = require('../src/sources');
const state = require('../src/state');
const storelogin = require('../src/apple/storelogin');

const { SIDESTORE, MADEIRA } = storelogin;
const NEW = 'https://new.ani.sidestore.io', MAC = 'https://mac-ani.jkcoxson.com', OTHER = 'https://ani.iloader.app';
const ADV = { client_info: '<Mac14,2> <Mac OS X;15.1;24B83> <x>', user_agent: 'akd' };
const LONG = 9e9;
let undo = [], server, logins, tokens, refuse;
const patch = (owner, name, value) => { undo.push([owner, name, owner[name]]); owner[name] = value; };

/** Every anisette server at once, and SideStore's list of them. */
class Server {
  constructor() { this.down = new Set(); this.lost = false; }
  adi(identifier) { return Buffer.concat([Buffer.from('adi of '), Buffer.from(identifier, 'base64').subarray(0, 16)]); }
  async get(url) {
    const at = url.replace('/v3/client_info', '');
    if (url === gsa.SERVER_LIST) return { ok: true, status: 200, json: async () => ({ servers: [{ address: NEW, kind: 2 }, { address: MAC, kind: 2 }, { address: 'https://android', kind: 0 }] }) };
    if (at === url || this.down.has(at)) throw new http.HttpError('down');
    return { ok: true, status: 200, json: async () => ADV };
  }
  async post(url, { json }) {
    if (this.down.has(url.replace('/v3/get_headers', ''))) throw new http.HttpError('down');
    const d = this.lost || !Buffer.from(json.adi_pb, 'base64').equals(this.adi(json.identifier)) ? { result: 'GetHeadersError', message: 'ADI: -45061' }
      : { result: 'Headers', 'X-Apple-I-MD': 'otp', 'X-Apple-I-MD-M': this.adi(json.identifier).toString('hex') };
    return { ok: true, status: 200, json: async () => d, read: async () => Buffer.alloc(0) };
  }
  async websocket() {
    const said = [], steps = ['GiveIdentifier', 'GiveStartProvisioningData', 'GiveEndProvisioningData', 'ProvisioningSuccess'];
    return { nextText: async () => JSON.stringify({ result: steps[said.length], cpim: '', adi_pb: said.length ? this.adi(said[0].identifier).toString('base64') : '' }),
      sendText: async t => said.push(JSON.parse(t)), close() {} };
  }
}

test.beforeEach(() => {
  server = new Server(); logins = []; tokens = 0; refuse = [];
  patch(gsa.GrandSlam, 'open', async (address, adv, claim, identity = null) => {
    const gs = new gsa.GrandSlam();
    Object.assign(gs, { http: server, lock: { run: f => f() }, recent: null, url: k => k, plistPost: async () => ({}),
      anisette: identity || anisette.Anisette.forClaim(address, adv, claim) });
    gs.info = gs.anisette.info;
    return gs;
  });
  patch(gsa, 'loginOn', async (gs, email, password) => {
    if (refuse.length) throw refuse.shift();
    await gs.headers();
    logins.push([gs.anisette.server, email, password]);
    return new gsa.Account(email, 'adsid', 'idms', Buffer.from('sk'), Buffer.from('c'), 'Ann', 'Bee', 'token', Date.now() + LONG);
  });
  patch(gsa, 'appToken', async (gs, account) => {
    if (refuse.length) throw refuse.shift();
    await gs.headers();
    tokens += 1;
    account.xcodeToken = 'renewed'; account.xcodeExpiryMs = Date.now() + LONG;
  });
  patch(http, 'websocket', () => server.websocket());
  patch(http.Client.prototype, 'get', (...a) => server.get(...a));
  patch(sources, 'client', () => server);
});
test.afterEach(() => {
  for (const [owner, name, value] of undo.reverse()) owner[name] = value;
  undo = [];
  for (const kind of [SIDESTORE, MADEIRA]) storelogin.forget(kind);
  for (const f of ['account.plist', 'anisette-server', 'team']) { try { fs.unlinkSync(state.path(f)); } catch (e) { /* none */ } }
  accounts.forgetAll();
  state.saveSettings({ anisette: '', store_password: false, store_sign_in: true });
});

const login = (kind = SIDESTORE) => storelogin.login('a@b.c', 'pw', null, () => {}, server, kind);
async function own(address = NEW, claim = anisette.CURRENT_MAC) {
  const gs = await gsa.GrandSlam.open(address, ADV, claim);
  gs.anisette.forget();
  await gs.headers();
  return gs;
}

test('SideStore can show the identity it is given', async () => {
  const [gs] = await login(), a = gs.anisette;
  assert.deepStrictEqual(logins, [[NEW, 'a@b.c', 'pw']]);
  // As SideStore 0.7.0 asks (RemoteAnisetteDataProvider): the 16 bytes in hex, with the adi.pb from its Keychain.
  const shown = await (await server.post(NEW + '/v3/get_headers', { json: { identifier: a.keychainId.toString('hex'), adi_pb: a.adiPb.toString('base64') } })).json();
  assert.strictEqual(shown['X-Apple-I-MD-M'], (await gs.headers()).machineId);
  assert.strictEqual(gs.info.client_info, handoff.SIDESTORE_CLIENT_INFO);
  assert.strictEqual(gsa.savedRoute(), null, "siboot X's own sign-in is as it was");
  const m = (await login(MADEIRA))[0].anisette;
  assert.strictEqual(m.wire(), m.keychainId.toString('base64'));
});

test("siboot X's own sign-in doesn't fit where it's shown otherwise", async () => {
  assert.strictEqual(await storelogin.fits(await own(), SIDESTORE, server), false);
  assert.strictEqual(await storelogin.fits(await own(), MADEIRA, server), true);
  for (const kind of [SIDESTORE, MADEIRA]) assert.strictEqual(await storelogin.fits({ anisette: { server: anisette.ON_DEVICE } }, kind, server), false);
  // A server that takes an identifier as it's written, whatever its letters, would.
  server.adi = () => Buffer.from('one');
  assert.strictEqual(await storelogin.fits(await own(), SIDESTORE, server), true);
  assert.strictEqual(await storelogin.fits(await own(OTHER), SIDESTORE, server), false, 'not on its list');
  assert.strictEqual(await storelogin.fits(await own(NEW, anisette.ADVERTISED), SIDESTORE, server), false);
});

test('the next server when one is down', async () => {
  server.down.add(NEW);
  assert.strictEqual((await login())[0].anisette.server, MAC);
});

test('kept, and renewed without a password', async () => {
  const [gs] = await login();
  const [again, account] = await storelogin.resume('A@b.c', SIDESTORE);
  assert.deepStrictEqual([account.xcodeToken, tokens], ['token', 0]);
  assert.strictEqual((await again.headers()).machineId, (await gs.headers()).machineId);
  assert.strictEqual(await storelogin.resume('other@b.c', SIDESTORE), null);
  assert.strictEqual(await storelogin.resume('a@b.c', MADEIRA), null);
  account.xcodeExpiryMs = Date.now() + 3600000;
  storelogin.save(SIDESTORE, again, account);
  for (let i = 0; i < 2; i++) assert.strictEqual((await storelogin.resume('a@b.c', SIDESTORE))[1].xcodeToken, 'renewed');
  assert.deepStrictEqual([tokens, logins.length], [1, 1]);
});

test('one Apple ended is forgotten, one out of reach is not', async () => {
  const [gs, account] = await login(), there = () => fs.existsSync(state.path(storelogin.fileOf(SIDESTORE)));
  account.xcodeExpiryMs = 1;
  storelogin.save(SIDESTORE, gs, account);
  refuse = [new gsa.Other('no network')];
  assert.strictEqual(await storelogin.resume('a@b.c', SIDESTORE), null);
  server.lost = true;         // another identity in its place wouldn't go with its token
  assert.strictEqual(await storelogin.resume('a@b.c', SIDESTORE), null);
  assert.ok(there());
  server.lost = false;
  refuse = [new gsa.TokenRefused('no')];
  assert.strictEqual(await storelogin.resume('a@b.c', SIDESTORE), null);
  assert.ok(!there());
});

test('it goes with its Apple ID', async () => {
  new gsa.Account('a@b.c', '1', 't').save();
  await login();
  accounts.changeTo('other@b.c');
  assert.strictEqual(await storelogin.resume('a@b.c', SIDESTORE), null);
  accounts.changeTo('a@b.c');
  assert.ok(await storelogin.resume('a@b.c', SIDESTORE));
  accounts.forget('a@b.c');
  assert.strictEqual(await storelogin.resume('a@b.c', SIDESTORE), null);
});

function asking(...answers) {
  const app = new App(), asked = [];
  app.ask = async (kind, title, more = {}) => { asked.push([kind, title, more.message]); return answers.shift(); };
  return [app, [{ anisette: { server: anisette.ON_DEVICE } }, new gsa.Account('a@b.c', 'adsid', 'idms')], asked];
}

test('asked once, and not the next time', async () => {
  let [app, apple, asked] = asking(true, { email: 'a@b.c', password: 'pw' });
  const choice = new courier.Choice(true, () => app.storeSignIn(apple, SIDESTORE, 'SideStore'), null);
  assert.deepStrictEqual(await choice.takes(catalog.SIDESTORE, true), [true, true]);
  assert.deepStrictEqual(await choice.takes(catalog.SIDESTORE, true), [true, true], 'signed again: not asked again');
  assert.deepStrictEqual(asked.map(a => a[0]), ['confirm', 'signin']);
  [app, apple, asked] = asking();
  assert.ok(await app.storeSignIn(apple, SIDESTORE, 'SideStore'));
  assert.deepStrictEqual(asked, []);
});

test('not now, a wrong password, and a sign-in that fails', async () => {
  let [app, apple, asked] = asking(null);
  assert.strictEqual(await app.storeSignIn(apple, SIDESTORE, 'SideStore'), null);
  assert.deepStrictEqual([logins, app.storeNote], [[], '']);
  [app, apple, asked] = asking(true, { password: 'bad' }, { password: 'pw' });
  refuse = [new gsa.WrongPassword('-20101 no')];
  assert.ok(await app.storeSignIn(apple, SIDESTORE, 'SideStore'));
  assert.match(asked[2][2], /-20101/);
  storelogin.forget(SIDESTORE);
  [app, apple] = asking(true, { password: 'pw' });
  refuse = [new gsa.Stop('locked')];
  assert.strictEqual(await app.storeSignIn(apple, SIDESTORE, 'SideStore'), null);
  assert.match(app.storeNote, /locked/);
});

test('AltStore gets the password only when told', async () => {
  const checked = [];
  patch(gsa, 'srpLogin', async (gs, email, password) => { checked.push(password); });
  let [app, apple] = asking(null);
  app.typed = ['a@b.c', 'pw'];
  assert.strictEqual(await app.passwordFor(apple, 'AltStore'), '');
  [app, apple] = asking(true, { password: 'pw' });
  assert.deepStrictEqual([await app.passwordFor(apple, 'AltStore'), checked], ['pw', ['pw']]);
  state.saveSettings({ store_password: true });
  [app, apple] = asking();
  app.typed = ['a@b.c', 'pw'];
  assert.strictEqual(await app.passwordFor(apple, 'AltStore'), 'pw');
});

test('SideStore asks the server of its identity', () => {
  const prefs = { menuAnisetteURL: MAC, customAnisetteClientInfo: '<iMac> <Mac OS X;12.0;1> <x>' };
  handoff.sidestoreAnisette(prefs, NEW, '');
  assert.deepStrictEqual(prefs, { menuAnisetteURL: NEW, customAnisetteClientInfo: handoff.SIDESTORE_CLIENT_INFO,
    customAnisetteUserAgent: handoff.SIDESTORE_USER_AGENT, useOnDeviceAnisette: false, disableAnisetteRotation: true });
  assert.deepStrictEqual(handoff.sidestoreAnisette(prefs, NEW, ''), []);
});

test("an Account.sideconf no password opens is deleted, the user's own export stays", async () => {
  const files = new Map([['/a', Buffer.from('{"version": "2.0"}')], ['/b', Buffer.from([200, 1, 2])]]);
  const afc = { remove: async p => files.delete(p), readFile: async p => { if (!files.has(p)) throw new services.ServiceError('8'); return files.get(p); } };
  assert.deepStrictEqual([await handoff.leftoverAccount(afc, '/a'), await handoff.leftoverAccount(afc, '/b'), await handoff.leftoverAccount(afc, '/c')], [false, true, false]);
  assert.deepStrictEqual([...files.keys()], ['/b']);
});

// ---- the serial number a new identity says, and what's done when Apple won't take it (SideInstaller 2.7.4)

/** Apple's side of provisioning: `no` (an error number, or an error's text) for requests that say a serial number. */
function numbers() {
  const n = { asked: [], no: null };
  n.gs = async (engine = null) => {
    const gs = await gsa.GrandSlam.open(NEW, ADV, anisette.CURRENT_MAC, engine);
    gs.plistPost = async (url, body, extra) => {
      const serial = extra['X-Apple-I-SRL-NO'];
      n.asked.push(serial || '-');
      if (n.no && serial) {
        if (typeof n.no === 'string') throw new Error(n.no);
        return { Status: { ec: n.no, em: 'no' } };
      }
      return { Status: { ec: 0 }, spim: 'c3BpbQ==', ptm: 'cHRt', tk: 'dGs=' };
    };
    gs.anisette.forget();
    return gs;
  };
  n.offer = async (gs, identities) => {
    n.asked.length = 0;
    for (let i = 0; i < identities; i++) { await gs.anisette.headers(server, gs); gs.anisette.refuse(); }
    return [...n.asked];
  };
  return n;
}
const OWN = 'C02000000000';

test('a serial number is said until Apple refuses two identities made with it', async () => {
  const n = numbers();
  assert.deepStrictEqual(await n.offer(await n.gs(), 4), [OWN, OWN, OWN, OWN, '-', '-', '-', '-']);
  const gs = await n.gs();
  assert.deepStrictEqual(await n.offer(gs, 1), [OWN, OWN], 'the next sign-in starts with it again');
  // One from before says nothing about the number; neither does one the server lost.
  await gs.anisette.headers(server, gs);
  const kept = anisette.Anisette.forClaim(NEW, ADV, anisette.CURRENT_MAC);
  assert.ok(kept.adiPb);
  kept.refuse();
  assert.strictEqual(kept.serialRefusals, 0);
  await kept.headers(server, gs);
  kept.forget();
  assert.strictEqual(kept.serialRefusals, 0);
});

test('an identity says what it was made with', async () => {
  const n = numbers();
  const read = () => anisette.Anisette.forClaim(NEW, ADV, anisette.CURRENT_MAC);
  for (const [no, madeWith] of [[null, OWN], [-20101, '']]) {
    n.no = no;
    const gs = await n.gs();
    await gs.anisette.headers(server, gs);
    assert.deepStrictEqual([gs.anisette.madeWith, read().madeWith], [madeWith, madeWith]);
  }
  await login();
  const kept = async () => (await storelogin.resume('a@b.c', SIDESTORE))[0].anisette.madeWith;
  assert.strictEqual(await kept(), OWN);
  // From before it was kept: a store's had the one number, siboot X's own doesn't say.
  const store = state.path(storelogin.fileOf(SIDESTORE)), own = read().statePath();
  const change = (path, serial) => {
    const d = plist.loads(fs.readFileSync(path));
    if (serial === undefined) delete d.serial; else d.serial = serial;
    state.writePrivate(path, plist.dumps(d));
  };
  change(store, '');
  assert.strictEqual(await kept(), '');
  change(store); change(own);
  assert.deepStrictEqual([await kept(), read().madeWith], [OWN, null]);
  read().forget();
});

test("an identity Apple won't set up with a serial number is made without", async () => {
  const n = numbers();
  for (n.no of [-20101, 'HTTP 503 from Apple: x']) {
    // It may have been a passing error: the second is tried with it again, the third isn't.
    assert.deepStrictEqual(await n.offer(await n.gs(), 3), [OWN, '-', '-', OWN, '-', '-', '-', '-']);
  }
  for (n.no of ['HTTP 429 from Apple: x', "couldn't connect"]) {
    n.asked.length = 0;
    const gs = await n.gs();
    await assert.rejects(gs.anisette.headers(server, gs), e => e.message === n.no);
    assert.deepStrictEqual(n.asked, [OWN], n.no);
  }
});

test("this iPhone's engine does the same, and a number set by hand is never dropped", async () => {
  const macadi = require('../src/macadi');
  patch(macadi, 'withAdi', async (options, f) => f({ startProvisioning: () => ({ cpim: Buffer.from('c'), session: 1 }),
    finishProvisioning() {}, passwords: () => ({ machine: Buffer.from('m'), otp: Buffer.from('o') }), state: () => Buffer.from('s') }));
  const n = numbers(), engine = () => new anisette.OnDevice();
  // The daemon itself isn't run: `make` is handed none.
  const offer = async (gs, identities) => {
    n.asked.length = 0;
    for (let i = 0; i < identities; i++) { await gs.anisette.provision(gs, Buffer.alloc(0)); gs.anisette.refuse(); }
    return [...n.asked];
  };
  assert.deepStrictEqual(await offer(await n.gs(engine()), 3), [OWN, OWN, OWN, OWN, '-', '-']);
  n.no = -20101;
  const gs = await n.gs(engine()), host = gs.anisette.host;
  assert.deepStrictEqual(await offer(gs, 1), [OWN, '-', '-']);
  assert.ok(!gs.anisette.host.equals(host));
  const own = await n.gs(engine());
  own.anisette.config = { customSerialNumber: 'C02ABCDEFGHJ' };
  await assert.rejects(offer(own, 1), e => e.message === 'Apple turned down a new anisette identity (-20101 no)');
  n.no = null;
  assert.deepStrictEqual(await offer(own, 3), Array(6).fill('C02ABCDEFGHJ'));
});
