'use strict';
// The sign-in a store goes on with by itself. Port of
// ashell/sibootx/apple/storelogin.py.
//
// A developer-portal token works only with the anisette identity it was issued
// to, so an app that takes the token over has to be able to show that identity
// too. The one siboot X signs in with isn't always one it can show:
//
// * made on this iPhone (Settings › Anisette server), it works in no other app;
// * made with a server, SideStore 0.7.0 shows it as another one: it sends the
//   16 bytes of the identifier as hexadecimal digits (SideSign's
//   RemoteAnisetteDataProvider) where siboot X, Madeira and every client before
//   it send them in base64, and the server reads both as base64;
// * it may come from a server that isn't on SideStore's list, or have been made
//   for another Mac than the one SideStore says it is.
//
// Where the sign-in in use doesn't fit (`fits`), the store gets one of its own:
// the same Apple ID, signed in once more through a server of SideStore's list,
// with an identity made as that app shows it. It's kept beside the other, so
// the password and the code are asked for once, and renewed without them.

const fs = require('fs');
const nodeCrypto = require('crypto');
const plist = require('../plist');
const state = require('../state');
const { line: log } = require('../log');
const anisette = require('./anisette');
const gsa = require('./gsa');

const SIDESTORE = 'sidestore', MADEIRA = 'madeira';     // which app shows the identity
// SideStore's list, for when it doesn't answer: its macOS-library servers, the ones Apple takes a sign-in from.
const SERVERS = ['https://new.ani.sidestore.io', 'https://mac-ani.jkcoxson.com', 'https://ani.sidestore.io',
  'https://ani.sidestore.app', 'https://ani.sidestore.zip'];
const FIRST = SERVERS.slice(0, 2);
// A store can't renew its token: one with less left than this is renewed before it's handed over.
const LEFT = 24 * 60 * 60 * 1000;

const fileOf = kind => `store-sign-in-${kind}.plist`;
const FILES = [SIDESTORE, MADEIRA].map(fileOf);

/** An identity for one app, with one server: the app asks no other. */
class Identity extends anisette.Anisette {
  constructor(kind, server, info, keychainId = null, adiPb = null, madeWith = null) {
    super(anisette.ON_DEVICE);          // reads no file
    this.kind = kind; this.server = this.via = server; this.info = info;
    this.kept = adiPb !== null;         // its token is made: another identity in its place wouldn't do
    this.keychainId = keychainId || nodeCrypto.randomBytes(16); this.adiPb = adiPb; this.madeWith = madeWith;
  }
  wire() { return this.kind === SIDESTORE ? this.keychainId.toString('hex') : super.wire(); }
  deviceId() { return this.kind === SIDESTORE ? super.deviceId().toUpperCase() : super.deviceId(); }
  forget() {
    if (this.kept) throw new Error(this.server + " no longer knows the store's anisette identity");
    this.keychainId = nodeCrypto.randomBytes(16); this.adiPb = null;
  }
  save() { /* with the sign-in (`save`) */ }
  askHeaders(client, body) { return anisette.Anisette.getHeaders(client, this.server, body, 3); }
}

/** How `gsa.login` signs in for an app, rather than for siboot X. */
class Way {
  constructor(kind) { this.kind = kind; }
  servers(client) { return listed(client); }
  identity(server, adv) {
    return anisette.macVersion(adv.client_info) === null ? null
      : new Identity(this.kind, server, anisette.claimInfo(anisette.CURRENT_MAC, adv));
  }
}

/** The macOS-library servers on SideStore's own list, the only ones it asks, those that answer best first. */
async function listed(client) {
  let out = [];
  try {
    const v = await (await client.get(gsa.SERVER_LIST, { timeout: 10000 })).json();
    out = v.servers.filter(s => s && s.kind === 2 && typeof s.address === 'string' && s.address.startsWith('https://'))
      .map(s => s.address.replace(/\/+$/, ''));
  } catch (e) { /* the ones known */ }
  if (!out.length) out = [...SERVERS];
  return [...FIRST.filter(s => out.includes(s)), ...out.filter(s => !FIRST.includes(s))];
}

/** Whether the app can go on with siboot X's own sign-in `gs`: asked of its server, as the app would ask it. */
async function fits(gs, kind, client) {
  const a = gs.anisette;
  if (a.server === anisette.ON_DEVICE) return false;
  if (kind === MADEIRA) return a.server.startsWith('https://');
  if (a.info.client_info !== anisette.CURRENT_MAC_CLIENT_INFO || !(await listed(client)).includes(a.server)) return false;
  try {
    return await gs.lock.run(async () => {
      const ours = (await a.headers(gs.http, gs)).machineId;
      const shown = new Identity(kind, a.server, a.info, a.keychainId, a.adiPb);
      return Boolean(ours) && ours === (await shown.headers(gs.http, gs)).machineId;
    });
  } catch (e) {
    log(`store sign-in: SideStore can't show this identity (${e.message})`);
    return false;
  }
}

function save(kind, gs, account) {
  const a = gs.anisette;
  const d = { server: a.server, client_info: gs.info.client_info, user_agent: gs.info.user_agent, identifier: a.keychainId,
    adi_pb: a.adiPb, email: account.email, adsid: account.adsid, GsIdmsToken: account.idmsToken, sk: account.sessionKey,
    serial: a.madeWith === null ? anisette.SERIAL : a.madeWith,
    c: account.c, firstName: account.firstName, lastName: account.lastName, xcodeToken: account.xcodeToken,
    xcodeExpiry: Math.trunc(Number(account.xcodeExpiryMs)) };
  try { state.writePrivate(state.path(fileOf(kind)), plist.dumpsXml(d)); } catch (e) { log("store sign-in: it couldn't be kept: " + e.message); }
}

function forget(kind) { try { fs.unlinkSync(state.path(fileOf(kind))); } catch (e) { /* none */ } }

function load(kind) {
  try {
    const d = plist.loads(fs.readFileSync(state.path(fileOf(kind))));
    const text = ['server', 'client_info', 'user_agent', 'email', 'adsid', 'GsIdmsToken', 'firstName', 'lastName', 'xcodeToken'];
    if (!text.every(k => typeof d[k] === 'string') || !['identifier', 'adi_pb', 'sk'].every(k => Buffer.isBuffer(d[k]))) return null;
    return d.identifier.length === 16 && d.adi_pb.length && d.c !== undefined ? d : null;
  } catch (e) { return null; }
}

/** [GrandSlam, Account] of the sign-in kept for `email`, its token renewed when it's about to end; null when there's
 *  none, or Apple ended it. */
async function resume(email, kind) {
  const d = load(kind);
  if (d === null || d.email.toLowerCase() !== email.toLowerCase()) return null;
  const info = { client_info: d.client_info, user_agent: d.user_agent };
  const account = new gsa.Account(d.email, d.adsid, d.GsIdmsToken, d.sk, d.c, d.firstName, d.lastName, d.xcodeToken,
    Number(d.xcodeExpiry) || 0);
  try {
    const gs = await gsa.GrandSlam.open(d.server, info, anisette.CURRENT_MAC,
      new Identity(kind, d.server, info, Buffer.from(d.identifier), Buffer.from(d.adi_pb),
        // The first ones didn't say: all had this one.
        typeof d.serial === 'string' ? d.serial : anisette.SERIAL));
    if (!account.xcodeToken || account.xcodeExpiryMs < Date.now() + LEFT) {
      await gsa.appToken(gs, account);
      save(kind, gs, account);
    }
    return [gs, account];
  } catch (e) {
    if (e instanceof gsa.WrongPassword || e instanceof gsa.IdentityRefused || e instanceof gsa.TokenRefused) {
      log(`store sign-in: Apple ended the one kept (${e.detail || e.message})`);
      forget(kind);
    } else log(`store sign-in: the one kept can't be used now (${e.message})`);
    return null;
  }
}

async function login(email, password, ask, status, client, kind) {
  const [gs, account] = await gsa.login(email, password, ask, status, client, new Way(kind));
  save(kind, gs, account);
  log(`store sign-in: made with ${gs.anisette.server}, for ${kind}`);
  return [gs, account];
}

module.exports = { SIDESTORE, MADEIRA, SERVERS, FILES, fileOf, Identity, Way, listed, fits, save, forget, resume, login };
