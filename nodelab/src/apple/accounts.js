'use strict';
// The Apple IDs siboot X keeps (iLoader X's Settings › Account): what each
// sign-in left, never a password. Port of ashell/sibootx/apple/accounts.py.
//
// The one in use has its files in siboot X's own folder, where they always
// were. Each of the others waits in a folder of its own, with everything a
// sign-in goes on with: its tokens, its team, the signing key its certificate
// was made from, and the anisette identities its tokens belong to. Another
// certificate taken over for one Apple ID, or an identity Apple refuses for it,
// changes nothing for the others.
//
// Changing over copies the one in use to its folder first, so a siboot X closed
// halfway has lost none.

const fs = require('fs');
const path = require('path');
const nodeCrypto = require('crypto');
const plist = require('../plist');
const state = require('../state');
const { line: log } = require('../log');
const anisette = require('./anisette');

const SIGN_IN = ['account.plist', 'team', 'anisette-server'];
const STORES = ['store-sign-in-sidestore.plist', 'store-sign-in-madeira.plist'];       // storelogin.FILES: theirs, with either engine
const AWAY = 'anisette-away-';         // before the names of the sign-in made with the other anisette engine (`swapEngine`)
const KEYS = ['signing-key.der', 'signing-key.previous.der'];
const FOLDER = 'accounts';
const ENGINE = 'engine';               // in a folder: which engine was in use when it was put there
const BACK = path.join(FOLDER, 'back');        // the one to go back to, while another signs its apps

const BOTH = [...SIGN_IN, ...SIGN_IN.map(n => AWAY + n)];
const homeOf = email => path.join(FOLDER, nodeCrypto.createHash('sha256').update(email.trim().toLowerCase()).digest('hex').slice(0, 16));
const read = name => fs.readFileSync(state.path(name));
const isDir = name => { try { return fs.statSync(state.path(name)).isDirectory(); } catch (e) { return false; } };
const clear = names => { for (const n of names) { try { fs.unlinkSync(state.path(n)); } catch (e) { /* none */ } } };
const listed = folder => { try { return fs.readdirSync(folder ? state.path(folder) : state.home()); } catch (e) { return []; } };

/** Whose files `folder` has: signed in, or its sign-in set aside with the other anisette engine. */
function emailIn(folder = '') {
  for (const name of ['account.plist', AWAY + 'account.plist']) {
    try {
      const { email } = plist.loads(read(path.join(folder, name)));
      if (typeof email === 'string' && email) return email.toLowerCase();
    } catch (e) { /* none */ }
  }
  return '';
}

/** The Apple ID installs and the tools sign in with, or ''. */
const inUse = () => emailIn();

/** The team saved in `folder`: [id, name, free or null], or null. */
function teamOf(folder = '') {
  const lines = state.readText(path.join(folder, 'team')).split(/\r?\n/).map(l => l.trim());
  if (!lines[0]) return null;
  return [lines[0], lines[1] || '', lines[2] === 'free' ? true : lines[2] === 'paid' ? false : null];
}

/** Every Apple ID signed in here: [{email, team, team_name, free}], by its address. The one in use is as siboot X's own
 *  folder says: its own has an older copy. */
function saved() {
  const now = inUse(), out = new Map(now ? [[now, teamOf()]] : []);
  for (const f of listed(FOLDER)) {
    const folder = path.join(FOLDER, f), email = isDir(folder) ? emailIn(folder) : '';
    if (email && email !== now) out.set(email, teamOf(folder));
  }
  return [...out.keys()].sort().map(email => { const [team, name, free] = out.get(email) || ['', '', null]; return { email, team, team_name: name, free }; });
}

/** Whether this Apple ID has a folder here, signed in or not. */
const known = email => isDir(homeOf(email));

/** The files of an Apple ID in `folder`. */
const names = (folder = '') => listed(folder).filter(n => BOTH.includes(n) || KEYS.includes(n) || STORES.includes(n) || (n.startsWith('anisette-') && n.endsWith('.plist')));

/** Copies the one in use to its folder (as `email`'s, when siboot X's own files no longer say whose they are). */
function park(email = '') {
  email = email || inUse();
  if (!email) return;
  const home = homeOf(email), fresh = home + '.new';
  state.removeTree(state.path(fresh));
  for (const n of names()) state.writePrivate(state.path(path.join(fresh, n)), read(n));
  state.writePrivate(state.path(path.join(fresh, ENGINE)), anisette.onDevice() ? 'phone' : 'servers');
  state.removeTree(state.path(home));
  fs.renameSync(state.path(fresh), state.path(home));
}

/** Puts the files of `email` in siboot X's own folder. One that has none here starts with the key and the identities
 *  siboot X has, so a certificate made from that key is found again; one signed out goes on with its own. */
function load(email) {
  clear([...BOTH, ...STORES]);
  if (!known(email)) return;
  const home = homeOf(email), its = names(home), last = 'account.plist';       // signed in once all of it is there
  clear(names().filter(n => !its.includes(n)));
  for (const n of [...its.filter(x => x !== last), ...its.filter(x => x === last)]) state.writePrivate(state.path(n), read(path.join(home, n)));
  const engine = state.readText(path.join(home, ENGINE)).trim();
  if (engine && (engine === 'phone') !== anisette.onDevice()) swapEngine();
}

/** Makes `email` the one in use, signed in here or not. `parkFirst`: false where what's in siboot X's own folder was
 *  only tried. */
function changeTo(email, parkFirst = true) {
  if (parkFirst) park();
  load(email);
  log('accounts: another Apple ID is in use');
}

/** Signs `email` out. Its key and identities stay in its folder: signed in again, it goes on with the certificate it
 *  has. The first of the others is in use then. */
function forget(email) {
  const mine = email.toLowerCase() === inUse();
  if (mine) park();
  clear([...BOTH, ...STORES].map(n => path.join(homeOf(email), n)));
  if (!mine) return;
  clear([...BOTH, ...STORES]);
  const others = saved();
  if (others.length) load(others[0].email);
}

/** A sign-in belongs to the identity it was made with, so the one made with the servers waits aside while this iPhone
 *  makes the anisette, and the other way round. */
function swapEngine() {
  for (const here of SIGN_IN) {
    const away = AWAY + here, had = n => { try { return read(n); } catch (e) { return null; } };
    const now = had(here), waiting = had(away);
    for (const [n, data] of [[here, waiting], [away, now]]) if (data !== null) state.writePrivate(state.path(n), data); else clear([n]);
  }
}

/** Remembers which one is in use while another signs its apps ('': no other does any more). */
function goBack(email) { if (email) state.writePrivate(state.path(BACK), email); else clear([BACK]); }

/** After a siboot X closed while another Apple ID signed its apps, or halfway through changing over. */
function recover() {
  const back = state.readText(BACK).trim();
  if (back) {
    goBack('');
    if (back !== inUse() && saved().some(a => a.email === back)) { changeTo(back); return; }
  }
  const others = saved();
  if (!inUse() && others.length) load(others[0].email);
}

const forgetAll = () => state.removeTree(state.path(FOLDER));

module.exports = { SIGN_IN, AWAY, inUse, teamOf, saved, known, park, changeTo, forget, swapEngine, goBack, recover, forgetAll };
