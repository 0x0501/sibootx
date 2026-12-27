'use strict';
// The map of Tools › Location, and finding places on it. Port of
// ashell/sibootx/maps.py.
//
// The map's pictures are OpenStreetMap's (tile.openstreetmap.org, whose rules
// are at operations.osmfoundation.org/policies/tiles). siboot X fetches them
// for the page, since they ask an app to say who it is, which a page can't, and
// to keep each picture for as long as they say. The page asks only for what it
// shows.
//
// Places are found with Photon (photon.komoot.io), over the same map: one
// request when the user searches, never while they type, and one for the name
// of a stop they add.
//
// Both are free as long as they're used fairly.

const { URLSearchParams } = require('url');   // not a global in Node.js Lab's vm2 sandbox
const fs = require('fs');
const path = require('path');
const { REPOSITORY, VERSION } = require('./index');
const http = require('./http');
const state = require('./state');
const { line: log } = require('./log');

const servers = { tiles: 'https://tile.openstreetmap.org/', places: 'https://photon.komoot.io/' };     // tests put their own
const DEEPEST = 19;                // the closest the pictures go
const WEEK = 7 * 86400;            // s a picture is kept when the server doesn't say
const KEPT = 40 << 20;             // bytes of pictures kept at most
const REST = 5000;                 // ms without asking again after the server couldn't be reached

const asking = new Map();          // a picture that's on its way: its key, and the promise its other askers wait on
let tiles = null;                  // the client the pictures share
let unreachable = 0;               // when the server last couldn't be reached
let written = 0;                   // pictures kept since the folder was last looked through

class MapError extends Error {}

/** A client that says it's siboot X, as these servers ask of an app. */
const client = seconds => new http.Client({ timeout: seconds * 1000, userAgent: `sibootx/${VERSION} (+https://github.com/${REPOSITORY})` });

// ---------------------------------------------------------------- pictures

const folder = () => state.path('map');

/** [until when it's good, the server's tag for it, the picture] of one that's kept. */
function readKept(p) {
  try {
    const all = fs.readFileSync(p), cut = all.indexOf(10), head = JSON.parse(all.toString('utf8', 0, cut));
    if (typeof head.until === 'number' && typeof head.tag === 'string') return [head.until, head.tag, all.subarray(cut + 1)];
  } catch (e) { /* none */ }
  return [0, '', Buffer.alloc(0)];
}

/** For how many seconds the server says a picture is good. */
function goodFor(headers) {
  const said = /(?:^|,)\s*max-age=(\d+)\s*(?:,|$)/i.exec(headers.get('Cache-Control') || '');
  return said ? Math.max(Number(said[1]) - (parseInt(headers.get('Age') || '0', 10) || 0), 3600) : WEEK;
}

function keep(p, until, tag, picture) {
  try { state.writePrivate(p, Buffer.concat([Buffer.from(JSON.stringify({ until, tag }) + '\n'), picture])); } catch (e) {
    log('map: a picture wasn\'t kept: ' + e.message);
    return;
  }
  written += 1;
  if (written % 100 !== 1) return;
  // Now and then: the ones not asked for the longest go first.
  const listed = [];
  for (const name of fs.readdirSync(folder())) {
    try { const s = fs.statSync(path.join(folder(), name)); listed.push([s.mtimeMs, s.size, name]); } catch (e) { /* gone */ }
  }
  let over = listed.reduce((sum, [, size]) => sum + size, 0) - module.exports.KEPT;
  for (const [, size, name] of listed.sort((a, b) => a[0] - b[0])) {
    if (over <= 0) break;
    try { fs.unlinkSync(path.join(folder(), name)); } catch (e) { /* gone */ }
    over -= size;
  }
}

/** A picture of the map: [its PNG, for how many seconds it's good]. */
function tile(z, x, y) {
  if (!(z >= 0 && z <= DEEPEST && x >= 0 && x < 2 ** z && y >= 0 && y < 2 ** z)) return Promise.reject(new MapError("there's no such picture"));
  const key = `${z}-${x}-${y}`;
  if (!asking.has(key)) asking.set(key, fetchTile(key).finally(() => asking.delete(key)));
  return asking.get(key);
}

async function fetchTile(key) {
  const p = path.join(folder(), key), [until, tag, picture] = readKept(p), now = Date.now() / 1000;
  if (picture.length && now < until) return [picture, Math.floor(until - now)];
  let r, body;
  try {
    if (Date.now() - unreachable < REST) throw new http.HttpError("the map's server couldn't be reached");
    tiles = tiles || client(20);
    r = await tiles.get(`${servers.tiles}${key.replace(/-/g, '/')}.png`, { headers: picture.length && tag ? { 'If-None-Match': tag } : {} });
    body = await r.read();
  } catch (e) {
    if (!(e instanceof http.HttpError)) throw e;
    if (Date.now() - unreachable >= REST) unreachable = Date.now();
    if (picture.length) return [picture, 60];          // an old one is better than none
    throw new MapError(e.message);
  }
  if (r.status === 304 && picture.length) body = picture;
  else if (!r.ok || body.toString('latin1', 0, 4) !== '\x89PNG') {
    log(`map: ${key}: HTTP ${r.status}`);
    if (picture.length) return [picture, 60];
    throw new MapError(`the map's server answered HTTP ${r.status}`);
  }
  const good = goodFor(r.headers);
  keep(p, now + good, r.headers.get('ETag') || tag, body);
  return [body, good];
}

// ------------------------------------------------------------------ places

async function ask(what, q) {
  let answer;
  try {
    const r = await client(15).get(`${servers.places}${what}?${new URLSearchParams(q)}`);
    if (!r.ok) {
      throw new MapError(r.status === 429 ? 'The search server is busy. Try again in a minute.'
        : `The search server couldn't look that up (HTTP ${r.status}).`);
    }
    answer = await r.json();
  } catch (e) {
    if (!(e instanceof http.HttpError)) throw e;
    throw new MapError(`siboot X couldn't reach the search server (${e.message}).`);
  }
  const found = [];
  for (const one of (answer && Array.isArray(answer.features) ? answer.features : [])) {
    const at = one && one.geometry && one.geometry.coordinates, [name, where] = described((one && one.properties) || {});
    if (name && Array.isArray(at) && typeof at[0] === 'number' && typeof at[1] === 'number') found.push({ at: [at[1], at[0]], name, where });
  }
  return found;
}

/** [name, where it is] of a place: an address is its street and number. */
function described(p) {
  const street = [p.street, p.housenumber].filter(Boolean).join(' ');
  // Berlin's city and state are both Berlin.
  const parts = [...new Set([p.name, street, p.city || p.district || p.county, p.state, p.country].filter(Boolean).map(String))];
  return parts.length ? [parts[0], parts.slice(1).join(', ')] : ['', ''];
}

/** Up to five places: [{at, name, where}], the likeliest first. */
async function search(text) {
  const found = [];
  for (const one of await ask('api/', { q: text, limit: 8, lang: 'en' })) {
    // A long street comes in pieces, each with the same words.
    if (!found.some(o => o.name === one.name && o.where === one.where)) found.push(one);
  }
  return found.slice(0, 5);
}

/** A short name for what's there, a place or an address; '' when there's none. */
async function nameOf(latitude, longitude) {
  const found = await ask('reverse', { lat: latitude.toFixed(6), lon: longitude.toFixed(6), limit: 1, lang: 'en' });
  return found.length ? found[0].name : '';
}

/** The tests start over. */
function forgetUnreachable() { unreachable = 0; tiles = null; }

module.exports = { servers, DEEPEST, KEPT, MapError, client, tile, search, nameOf, described, forgetUnreachable };
