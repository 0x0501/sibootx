'use strict';
// Routes along streets for Tools › Location: SideInstaller's
// (RoutePlanner.swift). Port of ashell/sibootx/planner.py.
//
// They're planned on FOSSGIS's public Valhalla server, which routes over
// OpenStreetMap and is free for fair use: about one request a second from each
// user, so siboot X spaces its own, and says who it is.
//
// A drive takes a `route` request for the way, then a `trace_attributes`
// request for each leg, for the speed limit of every road on it: the route
// itself only has Valhalla's guesses of the time it takes, which in town are
// around half the limit. Walking and cycling go at those guesses, Valhalla's
// walking and cycling paces. (The OSRM servers over the same map give no speed
// limits.)

const http = require('./http');
const maps = require('./maps');
const { CYCLE, DRIVE, PACES, WALK, Timeline, distance } = require('./routes');
const { sleep } = require('./util');

const at = { server: 'https://valhalla1.openstreetmap.de/', spacing: 1100, busy: 3000 };    // ms between requests, and to wait when it's too many
const COSTING = { [DRIVE]: 'auto', [CYCLE]: 'bicycle', [WALK]: 'pedestrian' };
const CHUNK = 4000;                // places in one trace_attributes request: 4,928, Milan to Rome, went through in one
const MATCHED = 150000;            // m in one request that matches a way to the map; the server takes 200 km
const ATTRIBUTES = ['edge.speed_limit', 'edge.begin_shape_index', 'edge.end_shape_index', 'edge.road_class', 'edge.use',
  'edge.names', 'edge.density', 'edge.speed', 'node.admin_index', 'admin.country_code', 'matched.edge_index'];

// A limit is [kind, the number on its sign, whether that's in mph]: one mapped in OpenStreetMap for the road, or for the
// rest of its street; the usual one for such a road; or none, as on parts of the Autobahn.
const POSTED = 'posted', ESTIMATED = 'estimated', UNLIMITED = 'unlimited';
const ADVISED = 130;               // km/h, advised where there's no limit
// Countries whose signs are in mph.
const MILES = new Set('US PR GU VI AS MP GB IM JE GG LR BS BZ AG DM GD LC KN VC KY TC VG AI MS FK SH'.split(' '));

let next = 0;                      // the earliest the next request may go out

class PlanError extends Error {}

const NO_ROUTE = 'No route found between these stops. Move them onto roads or paths, or travel another way.';
const TOO_LONG = 'That route is too long for the route server. Make it shorter, or split it up.';
const SAID = { 170: NO_ROUTE, 442: NO_ROUTE, 171: 'A stop is too far from any road or path. Move it closer and try again.',
  150: 'Too many stops for the route server. Take some out and try again.', 154: TOO_LONG, 155: TOO_LONG };

/** The server turned a request down. */
class Refused extends PlanError {
  constructor(status, code, message) {
    super(SAID[code] || (status === 429 ? 'The route server is busy. Try again in a minute.'
      : `The route server couldn't plan this route (${message || 'HTTP ' + status}).`));
    this.status = status;
  }
}

/** The server's answer, `check()` called while this request waits for its turn (a Cancel throws there). */
async function ask(what, body, check) {
  const client = maps.client(30);
  for (let attempt = 1; ; attempt++) {
    const turn = Math.max(next, Date.now());
    next = turn + at.spacing;
    for (;;) {
      check();
      const left = turn - Date.now();
      if (left <= 0) break;
      await sleep(Math.min(left, 200));
    }
    let answer;
    try {
      const r = await client.post(at.server + what, { json: body });
      if (r.status === 429 && attempt === 1) { await r.read(); next = Date.now() + at.busy; continue; }
      if (!r.ok) {
        const said = (await r.json().catch(() => null)) || {};
        throw new Refused(r.status, said.error_code, said.error);
      }
      answer = await r.json();
    } catch (e) {
      if (!(e instanceof http.HttpError)) throw e;
      throw new PlanError(`siboot X couldn't reach the route server (${e.message}).`);
    }
    if (!answer || typeof answer !== 'object' || Array.isArray(answer)) throw new PlanError("The route server's answer can't be read.");
    return answer;
  }
}

/** The places of Valhalla's shapes: Google's encoded polylines, with six decimals rather than five. */
function decode(shape) {
  const places = [];
  let value = 0, shift = 0, latitude = 0, longitude = 0, first = null;
  for (let i = 0; i < shape.length; i++) {
    const c = shape.charCodeAt(i) - 63;
    value += (c & 0x1f) * 2 ** shift;
    shift += 5;
    if (c >= 0x20) continue;
    const v = value % 2 ? -(value + 1) / 2 : value / 2;
    value = shift = 0;
    if (first === null) { first = v; continue; }
    latitude += first; longitude += v; first = null;
    places.push([latitude / 1e6, longitude / 1e6]);
  }
  return places;
}

// ------------------------------------------------------------------ limits

/** A limit as signed in `country`: Valhalla gives them all in km/h. In mph it's the number on the sign, and a guess goes
 *  to the nearest 5. */
function signed(kmh, country, kind = POSTED) {
  if (!MILES.has(country)) return [kind, Math.floor(kmh + 0.5), false];
  const mph = kmh / 1.609344;
  return [kind, kind === ESTIMATED ? Math.max(5, Math.floor(mph / 5 + 0.5) * 5) : Math.floor(mph + 0.5), true];
}

/** A limit in m/s. */
const pace = ([kind, value, miles]) => (kind === UNLIMITED ? ADVISED / 3.6 : miles ? value * 0.44704 : value / 3.6);

const SLOW = { ramp: [40, 60], turn_channel: [40, 40], track: [30, 30] };
for (const use of ['living_street', 'footway', 'pedestrian', 'path', 'sidewalk', 'steps', 'cycleway', 'bridleway', 'pedestrian_crossing',
  'mountain_bike']) SLOW[use] = [10, 10];
for (const use of ['driveway', 'alley', 'parking_aisle', 'drive_through', 'culdesac', 'service_road', 'emergency_access', 'rest_area',
  'service_area']) SLOW[use] = [20, 20];
const ROADS = { motorway: [80, 110], trunk: [50, 90], primary: [50, 80], secondary: [50, 70], tertiary: [50, 60], unclassified: [50, 50],
  residential: [30, 30] };

/** A cautious guess at a road's limit in km/h: the lower usual ones across Europe and North America, in town (a road
 *  density of 9 or more) or out of it. */
function usual(edge) {
  const [town, country] = SLOW[edge.use] || ROADS[edge.road_class] || [20, 20];
  return (edge.density || 0) >= 9 ? town : country;
}

/** The limit to drive each road at; null on a ferry. A road with none mapped takes the nearest one mapped on the same
 *  street: OpenStreetMap often has a street in pieces, a few of them untagged. Failing that, the usual one for such a
 *  road. */
function limits(edges) {
  const mapped = edges.map(e => (e.speed_limit === 'unlimited' ? [UNLIMITED, null, false]
    : typeof e.speed_limit === 'number' && e.speed_limit > 0 ? signed(e.speed_limit, e.country) : null));
  const names = edges.map(e => e.names || []);
  const sameStreet = i => {
    let best = null;
    for (const step of [-1, 1]) {
      for (let other = i + step; other >= 0 && other < edges.length && names[i].some(n => names[other].includes(n)); other += step) {
        if (!mapped[other]) continue;
        if (!best || Math.abs(other - i) < best[0]) best = [Math.abs(other - i), mapped[other]];
        break;
      }
    }
    return best && best[1];
  };
  return edges.map((e, i) => mapped[i] || (['ferry', 'rail-ferry'].includes(e.use) ? null
    : sameStreet(i) || signed(usual(e), e.country, ESTIMATED)));
}

/** The way from point `first` to `last` in pieces of at most `places` points or about `meters`, each from the point the
 *  one before ended on. */
function pieces(points, first, last, { places = 0, meters = 0 }) {
  const out = [];
  let start = first, far = 0;
  for (let i = first + 1; i <= last; i++) {
    if (meters) far += distance(points[i - 1], points[i]);
    if (i === last || (places && i - start + 1 >= places) || (meters && far >= meters)) { out.push([start, i]); start = i; far = 0; }
  }
  return out;
}

/** Valhalla's roads along a drive, in order, with their limits. A part it can't follow is left out, for the route's own
 *  times to cover. */
async function roads(points, check) {
  const edges = [];
  for (const [first, last] of pieces(points, 0, points.length - 1, { places: CHUNK })) {
    let found = await trace(points, first, last, true, check);
    if (found === null) {
      // It couldn't follow its own route road by road, as when that starts on a private one (London's New Palace Yard).
      // Matching it to the map copes.
      found = [];
      for (const [a, b] of pieces(points, first, last, { meters: MATCHED })) found.push(...(await trace(points, a, b, false, check)) || []);
    }
    edges.push(...found);
  }
  return edges;
}

/** The roads along `points[first..last]`, or null when Valhalla can't match them. `walk`: road by road, which says where
 *  each begins and ends; matching says instead which road each point is on, and a part is taken to be on its end
 *  point's (the same on 99.7 % of them in Milan). */
async function trace(points, first, last, walk, check) {
  let answer;
  try {
    answer = await ask('trace_attributes', { shape: points.slice(first, last + 1).map(([a, b]) => ({ lat: a, lon: b })),
      shape_match: walk ? 'edge_walk' : 'map_snap', costing: 'auto', units: 'kilometers',
      filters: { attributes: ATTRIBUTES, action: 'include' } }, check);
  } catch (e) {
    if (e instanceof Refused && e.status === 400) return null;      // "edge_walk algorithm failed to find exact route match"
    throw e;
  }
  const edges = (answer.edges || []).map(e => ({ ...e }));
  if (!walk) {
    const on = (answer.matched_points || []).map(p => p.edge_index), spans = new Map();
    for (let part = 0; part < last - first; part++) {
      const its = [part + 1, part].map(p => on[p]).find(v => v !== undefined && v !== null);
      if (its !== undefined) spans.set(its, [Math.min((spans.get(its) || [part])[0], part), part + 1]);
    }
    edges.forEach((e, i) => { [e.begin_shape_index, e.end_shape_index] = spans.get(i) || [0, 0]; });
  }
  const countries = (answer.admins || []).map(a => a.country_code);
  for (const e of edges) {
    e.begin_shape_index += first;
    e.end_shape_index += first;
    e.country = countries[(e.end_node || {}).admin_index];
  }
  return edges;
}

// ------------------------------------------------------------------ routes

/** Which stretch each part of a leg is on. The first to claim a part keeps it, so limits go in before the times that
 *  fill the gaps. A stretch is a part along one road, at one speed (m/s); its `limit` is null on foot, by bike, on a
 *  ferry, and where Valhalla couldn't say. */
class Leg {
  constructor(parts) { this.stretches = []; this.on = new Array(parts).fill(null); }

  claim(name, limit, speed, first, end) {
    const free = [];
    for (let i = Math.max(0, first); i < Math.min(end, this.on.length); i++) if (this.on[i] === null) free.push(i);
    if (!free.length) return;
    const last = this.stretches[this.stretches.length - 1];
    if (!last || last.name !== name || last.speed !== speed || String(last.limit) !== String(limit)) this.stretches.push({ name, limit, speed });
    for (const i of free) this.on[i] = this.stretches.length - 1;
  }

  /** [stretches, each part's]: a part nobody claimed is on the one before it, or after it at the start. */
  whole(otherwise) {
    let last = this.on.find(i => i !== null);
    if (last === undefined) return [[otherwise], this.on.map(() => 0)];
    return [this.stretches, this.on.map(i => { last = i === null ? last : i; return last; })];
  }
}

/** A route, and how fast to go along each part of it. `start`: where the iPhone was when it was planned from there; null
 *  from the first stop. */
class Planned {
  constructor(mode, points, stretches, on) {
    Object.assign(this, { mode, points, stretches, on, start: null, distance: 0 });
    let limited = 0, mapped = 0;
    on.forEach((s, i) => {
      const m = distance(points[i], points[i + 1]), { limit } = stretches[s];
      this.distance += m;
      if (limit) { limited += m; if (limit[0] !== ESTIMATED) mapped += m; }
    });
    this.mapped = limited ? mapped / limited : null;     // how much of a drive goes by a mapped limit
    this.timeline = Timeline.paced(points, on.map(i => stretches[i].speed));
  }

  /** The stretch the route is on. */
  road(elapsed) { return this.stretches[this.on[Math.min(this.timeline.segment(elapsed), this.on.length - 1)]]; }
}

/** A route from the first of `stops`, [latitude, longitude] each, through the others in turn. */
async function plan(stops, mode, check = () => {}) {
  try { return await planned(stops, mode, check); } catch (e) {
    if (!(e instanceof TypeError || e instanceof RangeError)) throw e;
    throw new PlanError(`The route server's answer can't be read (${e.message}).`);
  }
}

async function planned(stops, mode, check) {
  const answer = await ask('route', { locations: stops.map(([a, b]) => ({ lat: Number(a.toFixed(6)), lon: Number(b.toFixed(6)) })),
    costing: COSTING[mode], directions_type: 'maneuvers', units: 'kilometers' }, check);
  const points = [], stretches = [], on = [];
  for (const leg of answer.trip.legs) {
    const shape = decode(leg.shape);
    if (shape.length < 2) continue;
    const parts = new Leg(shape.length - 1);
    if (mode === DRIVE) {
      const edges = await roads(shape, check), its = limits(edges);
      edges.forEach((e, i) => {
        const name = (e.names || [])[0] || null;
        if (its[i]) parts.claim(name, its[i], pace(its[i]), e.begin_shape_index, e.end_shape_index);
        else if ((e.speed || 0) > 0) parts.claim(name, null, e.speed / 3.6, e.begin_shape_index, e.end_shape_index);   // a ferry, at its own speed
      });
    }
    // On foot and by bike, and where a drive got no limits: Valhalla's own pace for each maneuver.
    for (const m of leg.maneuvers || []) {
      if (m.time > 0 && m.length > 0) parts.claim((m.street_names || [])[0] || null, null, m.length * 1000 / m.time, m.begin_shape_index, m.end_shape_index);
    }
    const [found, each] = parts.whole({ name: null, limit: null, speed: PACES[mode] });
    for (const p of points.length ? shape.slice(1) : shape) points.push(p);      // each leg starts where the one before ended
    for (const i of each) on.push(i + stretches.length);
    stretches.push(...found);
  }
  if (points.length < 2) throw new PlanError(NO_ROUTE);
  return new Planned(mode, points, stretches, on);
}

module.exports = { at, COSTING, POSTED, ESTIMATED, UNLIMITED, PlanError, Refused, NO_ROUTE, TOO_LONG, decode, signed, pace, usual, limits, Leg,
  Planned, plan };
