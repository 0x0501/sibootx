'use strict';
// Routes for Tools › Location: the way in a file, how long it is, and where
// along it the iPhone should be at any moment. Port of ashell/sibootx/routes.py.
//
// SideInstaller's (LocationView.swift): a GPX, KML or GeoJSON file, other JSON
// with latitudes and longitudes, or CSV or plain text with a coordinate on each
// line, the formats StikDebug imports. What's in a file decides how it's read,
// not its name. Its path wins (a GPX track, then its route; a KML or GeoJSON
// line), then its single places, so that the points of interest a track often
// carries don't end up in the way.

const WALK = 'walk', CYCLE = 'cycle', DRIVE = 'drive', RECORDED = 'recorded';
// m/s: walking pace (5 km/h), a bicycle's (20), and StikDebug's for a route (48).
const PACES = { [WALK]: 1.4, [CYCLE]: 5.5, [DRIVE]: 13.4 };
const EARTH = 6371008.8;       // m, its mean radius

class RouteError extends Error {}

const valid = (latitude, longitude) => latitude >= -90 && latitude <= 90 && longitude >= -180 && longitude <= 180;
const shown = point => `${point[0].toFixed(5)}, ${point[1].toFixed(5)}`;

/** How long a way is, for a command's answer: "12.4 km, about 9 min". */
function inWords(meters, seconds) {
  const minutes = Math.max(1, Math.round(seconds / 60)), h = Math.floor(minutes / 60), m = minutes % 60;
  const far = meters < 1000 ? `${Math.trunc(meters)} m` : meters < 1e5 ? `${(meters / 1000).toFixed(1)} km` : `${Math.trunc(meters / 1000)} km`;
  return `${far}, about ${!h ? `${m} min` : m ? `${h} h ${String(m).padStart(2, '0')} min` : `${h} h`}`;
}

const radians = d => d * Math.PI / 180;

/** Meters from `a` to `b`, [latitude, longitude] each. */
function distance(a, b) {
  const la = radians(a[0]), lb = radians(b[0]);
  const h = Math.sin((lb - la) / 2) ** 2 + Math.cos(la) * Math.cos(lb) * Math.sin(radians(b[1] - a[1]) / 2) ** 2;
  return 2 * EARTH * Math.asin(Math.min(1, Math.sqrt(h)));
}

const TYPED = /^\(?\s*([-+]?\d{1,3}(?:\.\d+)?)\s*°?\s*([NS]?)\s*[,;\s]\s*([-+]?\d{1,3}(?:\.\d+)?)\s*°?\s*([EW]?)\s*\)?$/i;
const COMMAS = /^([-+]?\d{1,3}),(\d+)(?:\s*;\s*|,?\s+)([-+]?\d{1,3}),(\d+)$/;

/** The place typed or pasted as "45.4642, 9.19", or as Apple's Maps copies it ("45.46420° N, 9.19000° E"), or null.
 *  With decimal commas too, as Shortcuts writes a number in half of Europe: "45,4642 9,19". */
function coordinate(text) {
  const m = TYPED.exec(text.trim().replace(COMMAS, '$1.$2 $3.$4'));
  if (!m) return null;
  const point = [Number(m[1]) * (m[2].toUpperCase() === 'S' ? -1 : 1), Number(m[3]) * (m[4].toUpperCase() === 'W' ? -1 : 1)];
  return valid(...point) ? point : null;
}

// ------------------------------------------------------------------- files

const placeOf = (latitude, longitude) => (valid(latitude, longitude) ? [latitude, longitude] : null);
/** Latitude first, or the other way round when that isn't a place and the other is. */
const either = (first, second) => placeOf(first, second) || placeOf(second, first);
/** A number, or NaN, which no place has. */
const number = text => (typeof text === 'string' && /^\s*[-+]?(\d+\.?\d*|\.\d+)(e[-+]?\d+)?\s*$/i.test(text) ? Number(text) : NaN);

const TIME = /^(\d{4})-(\d\d)-(\d\d)[T ](\d\d):(\d\d):(\d\d)(?:[.,](\d+))?\s*(?:Z|([-+])(\d\d):?(\d\d))?$/i;

/** A GPX or KML time in seconds, or null. */
function time(text) {
  const m = TIME.exec((text || '').trim());
  if (!m || Number(m[2]) < 1 || Number(m[2]) > 12) return null;
  let at = Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6])) / 1000;
  if (m[8]) at += (Number(m[9]) * 3600 + Number(m[10]) * 60) * (m[8] === '-' ? 1 : -1);
  return at + (m[7] ? Number('0.' + m[7]) : 0);
}

const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };

/** Goes through an XML file, one that's cut short or whose tags don't match refused. A route needs no entities of its
 *  own, and a file that nests them could take all of the iPhone's memory: refused too. */
function xml(text, { start, end, characters }) {
  const bad = why => new RouteError(why), open = [];
  const plain = t => t.replace(/&([^;&<]*);?/g, (whole, name) => {
    if (NAMED[name] !== undefined) return NAMED[name];
    const n = /^#(?:x([0-9a-f]{1,6})|(\d{1,7}))$/i.exec(name), code = n ? parseInt(n[1] || n[2], n[1] ? 16 : 10) : NaN;
    if (!whole.endsWith(';') || !(code > 0 && code <= 0x10ffff)) throw bad('an entity');
    return String.fromCodePoint(code);
  });
  const close = name => { if (open.pop() !== name) throw bad('its tags'); end(name); };
  let at = 0, rooted = false;
  const until = (mark, from) => { const i = text.indexOf(mark, from); if (i < 0) throw bad('cut short'); return i; };
  while (at < text.length) {
    if (text[at] !== '<') {
      const next = text.indexOf('<', at), piece = text.slice(at, next < 0 ? text.length : next);
      if (open.length) characters(plain(piece)); else if (piece.trim()) throw bad('text outside');
      at += piece.length;
    } else if (text.startsWith('<!--', at)) at = until('-->', at + 4) + 3;
    else if (text.startsWith('<![CDATA[', at)) {
      const over = until(']]>', at);
      if (!open.length) throw bad('text outside');
      characters(text.slice(at + 9, over));
      at = over + 3;
    } else if (text.startsWith('<?', at)) at = until('?>', at) + 2;
    else if (text.startsWith('<!', at)) {
      const over = until('>', at);
      if (rooted || text.slice(at, over).includes('[')) throw bad('entities');
      at = over + 1;
    } else if (text[at + 1] === '/') {
      const over = until('>', at);
      close(text.slice(at + 2, over).trim());
      at = over + 1;
    } else {
      const name = /^[^\s/>=<"'&]+/.exec(text.slice(at + 1, at + 257));
      if (!name || (!open.length && rooted)) throw bad('a tag');
      const attributes = {}, one = /\s+([^\s/>=<"'&]+)\s*=\s*(?:"([^"<]*)"|'([^'<]*)')/y;
      one.lastIndex = at + 1 + name[0].length;
      let over = one.lastIndex;
      for (let m; (m = one.exec(text)) !== null; over = one.lastIndex) attributes[m[1]] = plain(m[2] !== undefined ? m[2] : m[3]);
      const last = /\s*(\/?)>/y;
      last.lastIndex = over;
      const m = last.exec(text);
      if (!m) throw bad('a tag');
      rooted = true;
      open.push(name[0]);
      start(name[0], attributes);
      if (m[1]) close(name[0]);
      at = last.lastIndex;
    }
  }
  if (open.length || !rooted) throw bad('cut short');
}

const POINTS = { trkpt: 0, rtept: 1, wpt: 2 };
const words = text => text.split(/\s+/).filter(Boolean);
const own = name => name.slice(name.lastIndexOf(':') + 1).toLowerCase();

/** A GPX or KML file's points, each [place, time or null].
 *
 *  GPX: `trkpt`, `rtept` and `wpt`, each with its `<time>`. KML: the `coordinates` of a `LineString` or `LinearRing`
 *  (the path) and of a `Point` (a place), and a `gx:Track`'s `gx:coord`s, timed by its `when`s, which it lists
 *  separately in the same order. */
function fromXml(whole) {
  const found = [[], [], []];       // tracks, routes, places
  let point = null, text = null, geometry = null, track = null;     // track: [times, places] in a gx:Track
  const isGeometry = name => ['point', 'linestring', 'linearring'].includes(name);
  xml(whole, {
    start(name, attributes) {
      name = own(name);
      if (POINTS[name] !== undefined) {
        const place = placeOf(number(attributes.lat), number(attributes.lon));
        point = place ? [place, null] : null;
      } else if (name === 'time' && point) text = '';
      else if (isGeometry(name)) geometry = name;
      else if (name === 'coordinates' && geometry) text = '';
      else if (name === 'track') track = [[], []];
      else if ((name === 'when' || name === 'coord') && track) text = '';
    },
    characters(piece) { if (text !== null) text += piece; },
    end(name) {
      name = own(name);
      if (name === 'time') {
        if (text !== null && point) point[1] = time(text);
        text = null;
      } else if (POINTS[name] !== undefined) {
        if (point) found[POINTS[name]].push(point);
        point = null;
      } else if (name === 'coordinates') {
        if (text !== null && geometry) {
          // `longitude,latitude[,altitude]`, a space between places.
          for (const one of words(text)) {
            const v = one.split(',').map(number), place = v.length > 1 ? placeOf(v[1], v[0]) : null;
            if (place) found[geometry === 'point' ? 2 : 0].push([place, null]);
          }
        }
        text = null;
      } else if (isGeometry(name)) geometry = null;
      else if (name === 'when' && track) { track[0].push(time(text)); text = null; } else if (name === 'coord' && track) {
        const v = words(text || '').map(number), place = v.length > 1 ? placeOf(v[1], v[0]) : null;
        if (place) track[1].push(place);
        text = null;
      } else if (name === 'track' && track) {
        const [times, places] = track, timed = times.length === places.length;      // the times only fit when there's one for each
        places.forEach((place, i) => found[0].push([place, timed ? times[i] : null]));
        track = null;
      }
    },
  });
  return found.find(points => points.length) || [];
}

const jsonNumber = v => (typeof v === 'number' ? v : number(v));
const rows = v => (Array.isArray(v) ? v : []);

/** GeoJSON, whose places are [longitude, latitude], or any other JSON whose objects have latitude and longitude keys, or
 *  whose pairs are [latitude, longitude]. GeoJSON's lines and outer rings are the path, its points the places; anything
 *  else is the path, in the order it's listed. */
function fromJson(whole) {
  const path = [], places = [];
  const positions = v => rows(v).map(p => (Array.isArray(p) && p.length > 1 ? placeOf(jsonNumber(p[1]), jsonNumber(p[0])) : null)).filter(Boolean);
  const into = (to, listed) => { for (const p of listed) to.push(p); };
  const collect = o => {
    if (Array.isArray(o)) {
      const pair = o.slice(0, 2).map(jsonNumber);
      if (pair.length === 2 && !pair.some(Number.isNaN)) { const place = either(...pair); if (place) path.push(place); } else o.forEach(collect);
    } else if (o && typeof o === 'object') {
      const kind = String(o.type).toLowerCase(), at = o.coordinates;
      if (kind === 'featurecollection') rows(o.features).forEach(collect);
      else if (kind === 'geometrycollection') rows(o.geometries).forEach(collect);
      else if (kind === 'feature') collect(o.geometry);
      else if (kind === 'point') into(places, positions([at]));
      else if (kind === 'multipoint') into(places, positions(at));
      else if (kind === 'linestring') into(path, positions(at));
      else if (kind === 'multilinestring') for (const line of rows(at)) into(path, positions(line));
      else if (kind === 'polygon') into(path, positions(rows(at)[0]));
      else if (kind === 'multipolygon') for (const polygon of rows(at)) into(path, positions(rows(polygon)[0]));
      else {
        const keyed = new Map();
        for (const [k, v] of Object.entries(o)) if (!keyed.has(k.toLowerCase())) keyed.set(k.toLowerCase(), v);
        const first = names => { const n = names.map(k => jsonNumber(keyed.get(k))).find(x => !Number.isNaN(x)); return n === undefined ? NaN : n; };
        const latitude = first(['latitude', 'lat']), longitude = first(['longitude', 'lon', 'lng', 'long']);
        if (Number.isNaN(latitude) || Number.isNaN(longitude)) Object.values(o).forEach(collect);       // a wrapper
        else if (valid(latitude, longitude)) path.push([latitude, longitude]);
      }
    }
  };
  collect(whole);
  return (path.length ? path : places).map(p => [p, null]);
}

const NUMBERS = /[-+]?(?:\d+(?:\.\d*)?|\.\d+)/g;
const LATITUDES = ['lat', 'latitude'], LONGITUDES = ['lon', 'lng', 'long', 'longitude'];

/** One place a line: from the columns a first line names, or else the first two numbers of the line, latitude first, as
 *  maps copy them. Between semicolons or tabs a number may have a decimal comma, as spreadsheets write it in half of
 *  Europe. */
function fromText(text) {
  let columns = null;
  const found = [];
  // eslint-disable-next-line no-control-regex
  for (const line of text.split(/\r\n|[\n\r\v\f\x1c-\x1e\x85\u2028\u2029]/)) {
    const between = [...';\t'].find(c => line.includes(c)) || ',';
    let fields = line.split(between).map(f => f.trim().replace(/^["']+|["']+$/g, ''));
    if (between !== ',') fields = fields.map(f => f.replace(/^([-+]?\d+),(\d+)$/, '$1.$2'));
    if (!columns) {
      const named = [LATITUDES, LONGITUDES].map(names => fields.findIndex(f => names.includes(f.toLowerCase())));
      if (!named.includes(-1)) { columns = named; continue; }
    }
    if (columns && Math.max(...columns) < fields.length) {
      const pair = columns.map(i => fields[i].match(NUMBERS));
      if (pair[0] && pair[1]) {
        const place = placeOf(Number(pair[0][0]), Number(pair[1][0]));
        if (place) found.push([place, null]);
        continue;
      }
    }
    const values = (fields.join(' ').match(NUMBERS) || []).slice(0, 2).map(Number), place = values.length === 2 ? either(...values) : null;
    if (place) found.push([place, null]);
  }
  return found;
}

/** The Route in a file. */
function read(data, fileName) {
  let text = null;
  if (data[0] === 0xff && data[1] === 0xfe) text = data.toString('utf16le', 2);
  else if (data[0] === 0xfe && data[1] === 0xff) text = Buffer.from(data.subarray(2, data.length - data.length % 2)).swap16().toString('utf16le');
  if (text === null) {
    text = data.toString('utf8');
    // An older encoding, for its letters (Windows' and Latin-1's are the same where a route is concerned).
    if (text.includes('\ufffd') && !data.includes(Buffer.from('\ufffd'))) text = data.toString('latin1');
    text = text.replace(/^\ufeff/, '');
  }
  const start = text.slice(0, 256).replace(/^[\ufeff \t\r\n\v\f]+/, '')[0];
  let found;
  try {
    if (start === '<') found = fromXml(text.replace(/^\s+/, ''));
    else if (start === '{' || start === '[') found = fromJson(JSON.parse(text));
    else found = fromText(text);
  } catch (e) {
    throw new RouteError(`siboot X couldn't read ${fileName} as a route. Import a GPX, KML or GeoJSON file, or one with a latitude and ` +
      'longitude on each line.');
  }
  if (!found.length) throw new RouteError(`${fileName} has no track, route or places in it.`);
  return new Route(stem(fileName), found.map(([p]) => p), found.map(([, t]) => t));
}

/** A file's name without its extension. */
const stem = name => name.replace(/(.)\.[^.]*$/, '$1');

// ------------------------------------------------------------------ routes

/** A way read from a file. `times`: when each point was recorded, in seconds, if every one has a time and they never go
 *  backwards. */
class Route {
  constructor(name, points, times = null) {
    this.name = name; this.points = points;
    this.distance = 0;
    for (let i = 1; i < points.length; i++) this.distance += distance(points[i - 1], points[i]);
    const timed = times && times.length && !times.includes(null) && times[times.length - 1] > times[0] && times.every((t, i) => !i || times[i - 1] <= t);
    this.times = timed ? times : null;
  }

  /** One spot rather than a way: the page moves the map there. */
  get single() { return this.distance === 0; }
  get speeds() { return [...(this.times ? [RECORDED] : []), ...Object.keys(PACES)]; }

  timeline(speed) {
    if (speed === RECORDED && this.times) return new Timeline(this.points, this.times.map(t => t - this.times[0]));
    return Timeline.paced(this.points, this.points.slice(1).fill(PACES[speed] || PACES[WALK]));
  }

  /** How long it takes at `speed`, without a timeline. */
  duration(speed) {
    if (speed === RECORDED && this.times) return this.times[this.times.length - 1] - this.times[0];
    return this.distance / (PACES[speed] || PACES[WALK]);
  }
}

/** When a way's points are reached, in seconds from its start. Each send asks where the iPhone should be at the time
 *  that has really passed, so it doesn't fall behind by what sending takes. */
class Timeline {
  constructor(points, offsets) { this.points = points; this.offsets = offsets; this.duration = offsets[offsets.length - 1]; }

  /** `speeds`: m/s from each point to the next. */
  static paced(points, speeds) {
    const offsets = [0];
    let at = 0;
    for (let i = 1; i < points.length; i++) { at += distance(points[i - 1], points[i]) / Math.max(speeds[i - 1], 0.1); offsets.push(at); }
    return new Timeline(points, offsets);
  }

  /** The first point reached after `elapsed`, at least the second. */
  after(elapsed) {
    let low = 0, high = this.offsets.length;
    while (low < high) { const mid = (low + high) >> 1; if (elapsed < this.offsets[mid]) high = mid; else low = mid + 1; }
    return Math.max(1, Math.min(low, this.offsets.length - 1));
  }

  /** From which point to the next the way is on. */
  segment(elapsed) { return this.after(elapsed) - 1; }

  at(elapsed) {
    if (elapsed <= 0 || this.points.length === 1) return this.points[0];
    if (elapsed >= this.duration) return this.points[this.points.length - 1];
    const i = this.after(elapsed), [a, b] = this.points[i - 1], [c, d] = this.points[i];
    const span = this.offsets[i] - this.offsets[i - 1], part = span > 0 ? (elapsed - this.offsets[i - 1]) / span : 1;
    return [a + (c - a) * part, b + (d - b) * part];
  }
}

/** The way with no more points than a map needs to show it (Douglas and Peucker's way of picking them): those that stray
 *  the most from the straight line between the ones kept. */
function drawn(points, most = 1500) {
  if (points.length <= most) return points;
  // Flat enough for a drawing: a degree of longitude is as short as at the way's middle.
  const narrow = Math.cos(radians(points.reduce((sum, p) => sum + p[0], 0) / points.length));
  const step = Math.max(1, Math.floor(points.length / 20000));       // a day recorded every second has 86,400
  const kept = points.filter((_, i) => i % step === 0);
  if ((points.length - 1) % step) kept.push(points[points.length - 1]);
  const flat = kept.map(p => [p[0], p[1] * narrow]);
  const stray = (i, first, last) => {
    const [ay, ax] = flat[first], [by, bx] = flat[last], [y, x] = flat[i], dy = by - ay, dx = bx - ax, long = dy * dy + dx * dx;
    const t = long ? Math.max(0, Math.min(1, ((y - ay) * dy + (x - ax) * dx) / long)) : 0;
    return (y - ay - t * dy) ** 2 + (x - ax - t * dx) ** 2;
  };
  // How far each point strays when it's the farthest between its neighbours: the farthest `most` stay.
  const weight = new Array(flat.length).fill(0), todo = [[0, flat.length - 1, Infinity]];
  weight[0] = weight[flat.length - 1] = Infinity;
  while (todo.length) {
    const [first, last, limit] = todo.pop();
    if (last - first < 2) continue;
    let far = -1, at = 0;
    for (let i = first + 1; i < last; i++) { const s = stray(i, first, last); if (s >= far) { far = s; at = i; } }
    weight[at] = Math.min(far, limit);         // never more than what it hangs on
    todo.push([first, at, weight[at]], [at, last, weight[at]]);
  }
  const stays = weight.map((_, i) => i).sort((a, b) => (weight[a] === weight[b] ? a - b : weight[b] - weight[a])).slice(0, most);
  return stays.sort((a, b) => a - b).filter(i => weight[i] > 1e-14).map(i => kept[i]);      // 1 cm off a straight line isn't seen
}

module.exports = { WALK, CYCLE, DRIVE, RECORDED, PACES, RouteError, valid, shown, inWords, distance, coordinate, read, stem, Route, Timeline, drawn };
