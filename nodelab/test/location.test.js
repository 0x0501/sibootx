'use strict';
// Tools › Location: the messages it sends the iPhone's developer service, the
// routes it reads from files and plans along streets, the map's pictures, and
// the loop that holds a place or moves along a route
// (ashell/tests/test_location.py).
const h = require('./helpers');
const { describe, test, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const nodeHttp = require('http');

const appMod = require('../src/app');
const awake = require('../src/awake');
const location = require('../src/location');
const maps = require('../src/maps');
const planner = require('../src/planner');
const plist = require('../src/plist');
const routes = require('../src/routes');
const state = require('../src/state');
const dvt = require('../src/device/dvt');
const tcp = require('../src/device/tcp');
const { sleep, TimeoutError } = require('../src/util');

const PARIS = [48.8584, 2.2945], LOUVRE = [48.8606, 2.3376], SYDNEY = [-33.8568, 151.2153];
const PNG = Buffer.from('\x89PNG\r\n\x1a\nmap', 'latin1');
const same = assert.deepStrictEqual;
const near = (a, b, delta, what) => assert.ok(Math.abs(a - b) <= delta, `${what || ''} ${a} ~ ${b}`);

// ------------------------------------------------------------ the iPhone's side

const words = (...v) => { const b = Buffer.alloc(v.length * 4); v.forEach((x, i) => b.writeUInt32LE(x >>> 0, i * 4)); return b; };

/** The iPhone's developer service, as a connection to it. `mode`: "ok", "silent" (it answers nothing), "refuse" (with
 *  an NSError) or "gone". */
class Phone {
  constructor() {
    this.mode = 'ok'; this.out = Buffer.alloc(0); this.got = []; this.opened = 0; this.closed = false; this.acks = [];
    // What it has can come in pieces, the first a head alone.
    const said = Phone.payload(2, dvt.archive('_notifyOfPublishedCapabilities:'), Phone.values(dvt.archive('none')));
    this.add(Phone.head(1, 0, 0, 0, said.length, 0, 3), Phone.head(1, 0, 0, 0, 20, 1, 3), said.subarray(0, 20),
      Phone.head(1, 0, 0, 0, said.length - 20, 2, 3), said.subarray(20));
  }
  add(...pieces) { this.out = Buffer.concat([this.out, ...pieces]); }

  static head(number, index, channel, wants, length, fragment = 0, count = 1) {
    return words(0x1F3D5B79, 32, fragment | count << 16, length, number, index, channel, wants);
  }
  static payload(kind, what = Buffer.alloc(0), args = Buffer.alloc(0)) {
    return Buffer.concat([words(kind, args.length, args.length + what.length, 0), args, what]);
  }
  static values(...args) {
    const out = Buffer.concat(args.flatMap(a => (Buffer.isBuffer(a) ? [words(10, 2, a.length), a] : [words(10, 3, a)])));
    return Buffer.concat([words(496, 0, out.length, 0), out]);
  }
  /** A call's arguments, read by themselves: null keys, each before a number or an archived object. */
  static arguments(data) {
    if (!data.length) return [];
    assert.strictEqual(data.readUInt32LE(8), data.length - 16);
    const found = [];
    for (let at = 16; at < data.length;) {
      const key = data.readUInt32LE(at), kind = data.readUInt32LE(at + 4), n = data.readUInt32LE(at + 8);
      assert.ok(key === 10 && (kind === 2 || kind === 3));
      at += 12;
      if (kind === 3) { found.push(n); continue; }
      const whole = plist.loads(data.subarray(at, at + n));
      assert.ok(whole.$archiver === 'NSKeyedArchiver' && Number(whole.$version) === 100000);
      const v = whole.$objects[Number(whole.$top.root.data)];
      found.push(v instanceof plist.Real ? v.value : v);
      at += n;
    }
    return found;
  }

  // -------------------------------------------------- a connection, as Hub uses it

  async writeAll(data) {
    if (this.mode === 'gone' || this.closed) throw new tcp.TcpError('the device closed the connection');
    same([0, 4, 8, 12].map(i => data.readUInt32LE(i)), [0x1F3D5B79, 32, 1 << 16, data.length - 32]);
    const [number, index, channel, wants, kind, args, total] = [16, 20, 24, 28, 32, 36, 40].map(i => data.readUInt32LE(i));
    assert.strictEqual(total, data.length - 48);
    if (index) { this.acks.push([number, index, channel, kind]); return; }
    same([kind, wants], [2, 1]);
    const selector = plist.loads(data.subarray(48 + args)).$objects[1];
    this.got.push([channel, selector, Phone.arguments(data.subarray(48, 48 + args))]);
    if (this.mode === 'silent') return;
    // It asks for a channel of its own meanwhile, and waits for the answer.
    const ask = Phone.payload(2, dvt.archive('_requestChannelWithCode:identifier:'), Phone.values(number, dvt.archive('com.apple.example')));
    let answer = Phone.payload(0);
    if (this.mode === 'refuse') {
      const U = n => new plist.UID(n);
      answer = Phone.payload(4, plist.dumps({ $version: 100000, $archiver: 'NSKeyedArchiver', $top: { root: U(1) }, $objects: ['$null',
        { $class: U(6), NSCode: 3, NSDomain: U(5), NSUserInfo: U(2) }, { 'NS.keys': [U(3)], 'NS.objects': [U(4)] },
        'NSLocalizedDescription', 'not permitted', 'DTX', { $classname: 'NSError' }] }, { binary: true }));
    }
    this.add(Phone.head(900 + number, 0, 0, 1, ask.length), ask, Phone.head(number, 1, channel, 0, answer.length), answer);
  }

  async readExact(n) {
    if (this.mode === 'gone' || this.closed) throw new tcp.TcpError('the device closed the connection');
    if (this.out.length < n) throw new TimeoutError('the device did not answer in time');
    const data = this.out.subarray(0, n);
    this.out = this.out.subarray(n);
    return data;
  }

  close() { this.closed = true; }

  // --------------------------------------------------------------- as a session

  async connect(names) {
    same(names, ['com.apple.instruments.dtservicehub']);
    this.opened += 1; this.closed = false;
    return this;
  }

  /** Where it was told it is, null once it was given back its own. */
  get places() {
    return this.got.filter(([, s]) => s !== '_requestChannelWithCode:identifier:')
      .map(([, s, v]) => (s.startsWith('simulate') ? v : null));
  }
}

describe('Messages', () => {
  test('a place is set and given back', async () => {
    const phone = new Phone(), sim = await dvt.LocationSimulation.open(phone);
    await sim.set(...PARIS);
    await sim.set(-33, 151);
    await sim.clear();
    const set = 'simulateLocationWithLatitude:longitude:';
    same(phone.got, [[0, '_requestChannelWithCode:identifier:', [1, 'com.apple.instruments.server.services.LocationSimulation']],
      [1, set, PARIS], [1, set, [-33, 151]], [1, 'stopLocationSimulation', []]]);
    // A whole number goes as the double iOS expects.
    const double = Buffer.alloc(9, 0x23);
    double.writeDoubleBE(-33, 1);
    assert.ok(dvt.archive(new plist.Real(-33)).includes(double));
    // What it asked in between was acknowledged, each once, in its own conversation.
    same(phone.acks, [1, 2, 3, 4].map(n => [900 + n, 1, 0, 0]));
  });

  test('a refusal is said', async () => {
    const phone = new Phone(), sim = await dvt.LocationSimulation.open(phone);
    phone.mode = 'refuse';
    await assert.rejects(sim.set(...PARIS), e => e instanceof dvt.DvtError && /not permitted/.test(e.message));
    phone.mode = 'ok';
    await sim.set(...PARIS);
  });

  test("an answer that comes late doesn't mix up the next", async () => {
    const phone = new Phone(), sim = await dvt.LocationSimulation.open(phone);
    phone.mode = 'silent';
    await assert.rejects(sim.set(...PARIS), TimeoutError);
    // Its answer, but for the last bytes: the next call reads those first.
    const late = Buffer.concat([Phone.head(sim.hub.calls, 1, 1, 0, 16), Phone.payload(0)]);
    phone.add(late.subarray(0, 40));
    await assert.rejects(sim.set(...PARIS), TimeoutError);
    phone.add(late.subarray(40));
    phone.mode = 'ok';
    await sim.set(...LOUVRE);
    same(phone.places, [PARIS, PARIS, LOUVRE]);
    assert.strictEqual(phone.out.length, 0);
  });

  test("what isn't a message ends it", async () => {
    const phone = new Phone();
    phone.out = Buffer.concat([Buffer.from('HTTP/1.1 400 Bad Request\r\n\r\n    '), phone.out]);
    await assert.rejects(dvt.LocationSimulation.open(phone), /can't read/);
    assert.ok(phone.closed);
  });
});

// ------------------------------------------------------------ files

const read = (text, name = 'route') => routes.read(Buffer.isBuffer(text) ? text : Buffer.from(text), name);

describe('Files', () => {
  test('gpx', () => {
    let r = read(`<?xml version="1.0"?>
      <gpx version="1.1"><metadata><time>2026-01-01T00:00:00Z</time></metadata><wpt lat="1" lon="1"/>
        <trk><trkseg>
          <trkpt lat="48.85" lon="2.35"><time>2026-11-01T10:00:00Z</time></trkpt>
          <trkpt lat="98.85" lon="2.35"><time>2026-11-01T10:00:10Z</time></trkpt>
          <trkpt lat="48.86" lon="2.36"><time>2026-11-01T12:00:30.5+02:00</time></trkpt>
        </trkseg></trk>
      </gpx>`, 'Morning run.gpx');
    same([r.name, r.points], ['Morning run', [[48.85, 2.35], [48.86, 2.36]]]);
    same([r.times[1] - r.times[0], r.speeds], [30.5, ['recorded', 'walk', 'cycle', 'drive']]);
    same([r.duration('recorded'), r.timeline('recorded').offsets], [30.5, [0, 30.5]]);
    // Times that go backwards, or that one point lacks, aren't followed.
    for (const second of ['<time>2026-11-01T09:00:00Z</time>', '', '<time>soon</time>']) {
      r = read(`<gpx><rte><rtept lat="1" lon="1"><time>2026-11-01T10:00:00Z</time></rtept><rtept lat="2" lon="2">${second}</rtept></rte></gpx>`);
      same([r.points, r.speeds], [[[1, 1], [2, 2]], ['walk', 'cycle', 'drive']]);
    }
  });

  test('kml', () => {
    let r = read(`<kml xmlns="http://www.opengis.net/kml/2.2"><Document>
        <Placemark><Point><coordinates>9.0,45.0,0</coordinates></Point></Placemark>
        <Placemark><LineString><coordinates>
          2.35,48.85,0 2.36,48.86,0
          2.37,48.87 nonsense
        </coordinates></LineString></Placemark>
      </Document></kml>`);
    same(r.points, [[48.85, 2.35], [48.86, 2.36], [48.87, 2.37]]);
    r = read('<kml><Placemark><Point><coordinates>9.19,45.46,0</coordinates></Point></Placemark></kml>');
    same([r.points, r.single], [[[45.46, 9.19]], true]);
    r = read(`<kml xmlns:gx="http://www.google.com/kml/ext/2.2"><Placemark><gx:Track>
        <when>2026-11-01T10:00:00Z</when><when>2026-11-01T10:01:00Z</when>
        <gx:coord>2.35 48.85 0</gx:coord><gx:coord>2.36 48.86 0</gx:coord>
      </gx:Track></Placemark></kml>`);
    same([r.points, r.duration('recorded')], [[[48.85, 2.35], [48.86, 2.36]], 60]);
  });

  test('json', () => {
    same(read(`{"type": "FeatureCollection", "features": [
        {"type": "Feature", "geometry": {"type": "Point", "coordinates": [9.0, 45.0]}},
        {"type": "Feature", "geometry": {"type": "LineString", "coordinates": [[2.35, 48.85], [2.36, 48.86, 30]]}}
      ]}`).points, [[48.85, 2.35], [48.86, 2.36]]);
    same(read('{"type": "Point", "coordinates": [139.69, 35.68]}').points, [[35.68, 139.69]]);
    same(read('{"type": "MultiPolygon", "coordinates": [[[[1, 2], [3, 4]], [[9, 9], [8, 8]]], [[[5, 6]]]]}').points, [[2, 1], [4, 3], [6, 5]]);
    same(read('[{"Lat": 48.85, "lng": "2.35"}, {"latitude": 48.86, "longitude": 2.36}, {"lat": true, "lon": 1}]').points,
      [[48.85, 2.35], [48.86, 2.36]]);
    same(read('[[48.85, 2.35], [139.69, 35.68]]').points, [[48.85, 2.35], [35.68, 139.69]]);
    same(read('{"data": {"way": [[1, 2], [3, 4]]}}').points, [[1, 2], [3, 4]]);
  });

  test('text', () => {
    same(read('name,lon,lat\nTour Eiffel,2.2945,48.8584\nLouvre;2.3376;48.8606\n').points, [PARIS, LOUVRE]);
    same(read('48.8584, 2.2945\n\n-33.8568 151.2153\nnot a coordinate\n').points, [PARIS, SYDNEY]);
    // An empty column, and a spreadsheet's decimal commas.
    same(read('lat,name,lon\n48.8584,,2.2945\n48.8606,,2.3376').points, [PARIS, LOUVRE]);
    same(read('lat;lon\n48,8584;2,2945\n48,8606;2,3376').points, [PARIS, LOUVRE]);
  });

  test('other encodings', () => {
    const text = 'caffè,48.8584,2.2945\nmusée,48.8606,2.3376\n', gpx = '<gpx><rte><rtept lat="1" lon="2"/><rtept lat="3" lon="4"/></rte></gpx>';
    const utf16 = s => Buffer.from('\ufeff' + s, 'utf16le'), big = s => utf16(s).swap16();
    for (const data of [Buffer.from('\ufeff' + text), utf16(text), big(text), Buffer.from(text, 'latin1')]) same(read(data).points, [PARIS, LOUVRE]);
    for (const data of [Buffer.from('\ufeff' + gpx), utf16('<?xml version="1.0" encoding="UTF-16"?>' + gpx),
      big('<?xml version="1.0" encoding="UTF-16"?>' + gpx), Buffer.from('<?xml version="1.0" encoding="ISO-8859-1"?>' + gpx, 'latin1')]) {
      same(read(data).points, [[1, 2], [3, 4]]);
    }
  });

  test("what's refused", () => {
    for (const text of ['<kml><Placemark>', '{"type": ', '['.repeat(100000)]) {
      assert.throws(() => read(text, 'bad.kml'), e => e instanceof routes.RouteError && /couldn't read bad\.kml as a route/.test(e.message), text.slice(0, 20));
    }
    for (const text of ['no numbers here', '<gpx/>', '{}', '', '[[1000, 2000]]']) assert.throws(() => read(text), /has no track/, text);
    // One that nests entities to fill the memory.
    assert.throws(() => read('<!DOCTYPE gpx [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;">]><gpx>&b;</gpx>'), /couldn't read/);
  });

  test('typed coordinates', () => {
    for (const [text, place] of [['48.8584, 2.2945', PARIS], [' (48.8584,2.2945) ', PARIS], ['-33.8568 151.2153', SYDNEY],
      ['48.85840° N, 2.29450° E', PARIS], ['33.8568° S, 151.2153° E', SYDNEY], ['0,0', [0, 0]], ['Via Roma 1, 20', null], ['91, 2', null],
      ['48.8584', null], ['', null], ['10 20 30', null]]) same(routes.coordinate(text), place, text);
  });
});

describe('Ways', () => {
  test('distances', () => {
    near(routes.distance([0, 0], [0, 1]), 111195, 1);
    near(routes.distance(PARIS, SYDNEY), 16960e3, 40e3);
    assert.strictEqual(routes.distance(PARIS, PARIS), 0);
  });

  test('where a route is', () => {
    const t = routes.Timeline.paced([[0, 0], [0, 0.001], [0, 0.001], [0, 0.003]],
      [routes.distance([0, 0], [0, 0.001]) / 10, 5, routes.distance([0, 0], [0, 0.002]) / 20]);
    same(t.offsets.map(o => Number(o.toFixed(6))), [0, 10, 10, 30]);
    for (const [elapsed, east, segment] of [[-1, 0, 0], [0, 0, 0], [5, 0.0005, 0], [10, 0.001, 2], [20, 0.002, 2], [30, 0.003, 2], [99, 0.003, 2]]) {
      near(t.at(elapsed)[1], east, 1e-9, elapsed);
      assert.strictEqual(t.segment(elapsed), segment, String(elapsed));
    }
    const still = new routes.Timeline([[1, 1], [1, 1]], [0, 0]);
    same([still.at(0), still.at(5), still.duration], [[1, 1], [1, 1], 0]);
  });

  test('a long way is drawn with few points', () => {
    // A zigzag of 9 corners, recorded every few meters.
    const corners = Array.from({ length: 9 }, (_, i) => [i * 0.01, (i % 2) * 0.01]), points = [];
    for (let i = 0; i < 8; i++) {
      const [[a, b], [c, d]] = corners.slice(i, i + 2);
      for (let k = 0; k < 500; k++) points.push([a + (c - a) * k / 500, b + (d - b) * k / 500]);
    }
    points.push(corners[8]);
    const few = routes.drawn(points, 100);
    assert.ok(few.length <= 100);
    for (const c of corners) assert.ok(few.some(p => routes.distance(c, p) < 1), String(c));
    same([few[0], few[few.length - 1], routes.drawn(points.slice(0, 80), 100)], [points[0], points[points.length - 1], points.slice(0, 80)]);
    const started = Date.now();
    const wild = Array.from({ length: 86400 }, (_, i) => [45 + (i * 7919 % 1000) / 1e4, 9 + (i * 104729 % 1000) / 1e4]);
    assert.strictEqual(routes.drawn(wild).length, 1500);
    assert.ok(Date.now() - started < 5000);
  });
});

// ------------------------------------------------------------ stand-in servers

/** A web server that answers what `answer(path, headers, body)` says: [status, headers, body]. */
async function webServer(answer) {
  const asked = [];
  const s = nodeHttp.createServer((req, res) => {
    const parts = [];
    req.on('data', d => parts.push(d)).on('end', () => {
      asked.push([req.url, req.headers, Buffer.concat(parts)]);
      const [status, headers, body] = answer(req.url, req.headers, Buffer.concat(parts));
      const data = Buffer.isBuffer(body) ? body : Buffer.from(JSON.stringify(body));
      res.writeHead(status, status === 304 ? headers : { ...headers, 'Content-Length': data.length });
      res.end(status === 304 ? undefined : data);
    });
  });
  await new Promise(r => s.listen(0, '127.0.0.1', r));
  return { url: `http://127.0.0.1:${s.address().port}/`, asked, close: () => new Promise(r => { s.closeAllConnections(); s.close(r); }) };
}

/** Valhalla's shape of `points`. */
function encoded(points) {
  let out = '', before = [0, 0];
  for (const p of points) {
    const now = p.map(v => Math.round(v * 1e6));
    for (const d of [now[0] - before[0], now[1] - before[1]]) {
      let v = d < 0 ? -d * 2 - 1 : d * 2;
      while (v >= 0x20) { out += String.fromCharCode((0x20 | v % 32) + 63); v = Math.floor(v / 32); }
      out += String.fromCharCode(v + 63);
    }
    before = now;
  }
  return out;
}

const STREET = Array.from({ length: 7 }, (_, i) => [45, Number((9 + i / 1000).toFixed(3))]);

describe('Valhalla', () => {
  let edges, refuse, legs, server;
  const patch = h.patcher(), ends = [STREET[0], STREET[6]];
  const limit = s => s.limit && [s.limit[0], s.limit[1], s.limit[2]];

  beforeEach(async () => {
    edges = []; refuse = {}; legs = [STREET];
    server = await webServer((p, headers, body) => {
      const asked = JSON.parse(body), key = asked.shape_match || p;
      if (refuse[key] && refuse[key].length) {
        const [status, code, message] = refuse[key].shift();
        return [status, {}, { error_code: code, error: message }];
      }
      if (p === '/route') {
        return [200, {}, { trip: { legs: legs.map(shape => shape && { shape: encoded(shape), maneuvers: [
          { time: 100, length: 0.2, begin_shape_index: 0, end_shape_index: shape.length - 1, street_names: ['Via Roma'] }] }) } }];
      }
      return [200, {}, { edges, admins: [{ country_code: 'IT' }, { country_code: 'US' }],
        matched_points: [0, 0, null, 1, 1, 2, 2].map(i => ({ edge_index: i })) }];
    });
    patch(planner.at, 'server', server.url); patch(planner.at, 'spacing', 0); patch(planner.at, 'busy', 50);
  });
  afterEach(async () => { patch.restore(); await server.close(); });

  test("a drive keeps to each road's limit", async () => {
    const edge = (first, end, more = {}, admin = 0) => ({ begin_shape_index: first, end_shape_index: end, end_node: { admin_index: admin },
      names: ['Via ' + first], ...more });
    edges = [edge(0, 1, { speed_limit: 50 }), edge(1, 2, { speed_limit: 40 }, 1), edge(2, 3, { speed_limit: 'unlimited' }),
      edge(3, 4, { road_class: 'primary', density: 10 }), edge(4, 5, { use: 'ferry', speed: 18 })];
    const p = await planner.plan(ends, 'drive');
    same(p.stretches.map(s => [s.name, limit(s), Number(s.speed.toFixed(2))]), [
      ['Via 0', ['posted', 50, false], 13.89], ['Via 1', ['posted', 25, true], 11.18], ['Via 2', ['unlimited', null, false], 36.11],
      ['Via 3', ['estimated', 50, false], 13.89], ['Via 4', null, 5], ['Via Roma', null, 2]]);
    same([p.on, p.points.length], [[0, 1, 2, 3, 4, 5], 7]);
    near(p.mapped, 0.75, 0.0005);
    same([p.road(0).name, p.road(1e9).name], ['Via 0', 'Via Roma']);
    near(p.distance, 6 * routes.distance(STREET[0], STREET[1]), 0.1);
    // What it asked for, and as whom.
    const [[asked, headers, body], [, , trace]] = server.asked;
    same([asked, headers['user-agent'].split('/')[0]], ['/route', 'sibootx']);
    same(JSON.parse(body), { locations: [{ lat: 45, lon: 9 }, { lat: 45, lon: 9.006 }], costing: 'auto', directions_type: 'maneuvers', units: 'kilometers' });
    same([JSON.parse(trace).shape_match, JSON.parse(trace).shape.length], ['edge_walk', 7]);
  });

  test('a road with no limit takes its streets', () => {
    same(planner.limits([{ names: ['A'], speed_limit: 30 }, { names: ['A', 'B'] }, { names: ['B'] }, { names: ['B'], speed_limit: 70 },
      { names: ['C'], use: 'service_road' }, { road_class: 'motorway', country: 'GB' }, { use: 'ferry' }, {}]), [
      ['posted', 30, false], ['posted', 30, false], ['posted', 70, false], ['posted', 70, false], ['estimated', 20, false],
      ['estimated', 70, true], null, ['estimated', 20, false]]);
  });

  test("a route it can't follow is matched to the map", async () => {
    edges = ['A', 'B', 'C'].map((n, i) => ({ names: [n], speed_limit: 30 + 20 * i }));
    refuse = { edge_walk: [[400, 443, 'edge_walk algorithm failed']] };
    let p = await planner.plan(ends, 'drive');
    same(p.on.map(i => p.stretches[i].name), ['A', 'A', 'B', 'B', 'C', 'C']);
    // Not matched either: the route's own pace.
    refuse = { edge_walk: [[400, 443, 'no']], map_snap: [[400, 444, 'no']] };
    p = await planner.plan(ends, 'drive');
    same([p.stretches.map(s => s.speed), p.mapped], [[2], null]);
  });

  test('walking through stops', async () => {
    legs = [STREET.slice(0, 4), STREET.slice(3)];
    const p = await planner.plan([STREET[0], STREET[3], STREET[6]], 'walk');
    same([p.points, server.asked.length, p.on.length], [STREET, 1, 6]);
    same([...new Set(p.stretches.map(s => s.speed))], [2]);
  });

  test('what it says when there is none', async () => {
    const plan = () => planner.plan(ends, 'walk');
    for (const [status, code, message, said] of [[400, 442, 'No path', /No route found/], [400, 171, 'x', /too far from/],
      [400, 150, 'x', /Too many stops/], [400, 154, 'x', /too long/], [500, 0, 'broken', /couldn't plan this route \(broken\)/]]) {
      refuse = { '/route': [[status, code, message]] };
      await assert.rejects(plan(), e => e instanceof planner.PlanError && said.test(e.message), String(said));
    }
    // Too many requests: once more, then it's said.
    refuse = { '/route': [[429, 0, '']] };
    await plan();
    refuse = { '/route': [[429, 0, ''], [429, 0, '']] };
    await assert.rejects(plan(), /busy/);
    legs = [];
    await assert.rejects(plan(), /No route found/);
    legs = [null];
    await assert.rejects(plan(), /can't be read/);
  });

  test('requests take turns, and a cancel ends the wait', async () => {
    patch(planner.at, 'spacing', 200);
    await planner.plan(ends, 'walk');
    const started = Date.now();
    await planner.plan(ends, 'walk');
    assert.ok(Date.now() - started > 150);
    const asked = server.asked.length;
    await assert.rejects(planner.plan(ends, 'walk', () => { throw new appMod.Cancelled('Cancelled.'); }), appMod.Cancelled);
    assert.strictEqual(server.asked.length, asked);
  });
});

describe('Pictures', () => {
  let server, status, headers, features;
  const patch = h.patcher();
  const kept = () => fs.readdirSync(state.path('map'));
  /** The kept pictures, `seconds` later. */
  const age = seconds => {
    for (const name of kept()) {
      const p = path.join(state.path('map'), name), all = fs.readFileSync(p), cut = all.indexOf(10), head = JSON.parse(all.subarray(0, cut));
      fs.writeFileSync(p, Buffer.concat([Buffer.from(JSON.stringify({ ...head, until: head.until - seconds }) + '\n'), all.subarray(cut + 1)]));
    }
  };

  beforeEach(async () => {
    state.removeTree(state.path('map'));
    status = 200; headers = { 'Cache-Control': 'public, max-age=604800', Age: '4800', ETag: '"t1"' }; features = [];
    server = await webServer((p, sent) => {
      if (!p.endsWith('.png')) return [status, {}, { features }];
      return status === 200 && sent['if-none-match'] === headers.ETag ? [304, headers, ''] : [status, headers, Buffer.concat([PNG, Buffer.from(p)])];
    });
    patch(maps.servers, 'tiles', server.url); patch(maps.servers, 'places', server.url);
    maps.forgetUnreachable();
  });
  afterEach(async () => { patch.restore(); maps.forgetUnreachable(); await server.close(); });

  test('a picture is asked for once', async () => {
    const [picture, good] = await maps.tile(3, 4, 5);
    same([picture, good], [Buffer.concat([PNG, Buffer.from('/3/4/5.png')]), 600000]);
    same((await maps.tile(3, 4, 5))[0], picture);
    assert.strictEqual(server.asked.length, 1);
    assert.match(server.asked[0][1]['user-agent'], /^sibootx\/\S+ \(\+https:\/\/github\.com\//);
    // Once it's old, only whether it changed.
    age(600001);
    same(await maps.tile(3, 4, 5), [picture, 600000]);
    assert.strictEqual(server.asked[1][1]['if-none-match'], '"t1"');
    await maps.tile(3, 4, 5);
    assert.strictEqual(server.asked.length, 2);
  });

  test('several at once make one request', async () => {
    await Promise.all(Array.from({ length: 6 }, () => maps.tile(1, 0, 0)));
    assert.strictEqual(server.asked.length, 1);
  });

  test('an old one is better than none', async () => {
    const [picture] = await maps.tile(1, 1, 1);
    age(1e6);
    status = 503;
    same(await maps.tile(1, 1, 1), [picture, 60]);
    await assert.rejects(maps.tile(1, 0, 1), e => e instanceof maps.MapError && /HTTP 503/.test(e.message));
    await server.close();
    same(await maps.tile(1, 1, 1), [picture, 60]);
    await assert.rejects(maps.tile(1, 0, 0), maps.MapError);
    // Not asked again at once for each one the page shows.
    const started = Date.now();
    for (let x = 0; x < 8; x++) await assert.rejects(maps.tile(5, x, 1), /couldn't be reached/);
    assert.ok(Date.now() - started < 500);
  });

  test('there are no others', async () => {
    for (const key of [[20, 0, 0], [1, 2, 0], [0, 0, 1], [2, -1, 0]]) await assert.rejects(maps.tile(...key), maps.MapError);
    same(server.asked, []);
  });

  test('the oldest go when there are many', async () => {
    patch(maps, 'KEPT', 700);
    // Looked through at every hundredth picture: enough of them that it happens.
    for (let x = 0; x < 130; x++) {
      await maps.tile(8, x, 0);
      const p = path.join(state.path('map'), `8-${x}-0`);
      if (fs.existsSync(p)) fs.utimesSync(p, x + 1, x + 1);
    }
    const left = kept().map(n => Number(n.split('-')[1])).sort((a, b) => a - b);
    assert.ok(left.length > 0 && left.length < 130, String(left));
    same(left, Array.from({ length: left.length }, (_, i) => 130 - left.length + i));
  });

  test('places', async () => {
    const place = (name, at, p) => ({ geometry: { coordinates: at }, properties: { ...p, name } });
    const via = { street: 'Via Roma', housenumber: '1', city: 'Turin', country: 'Italy' };
    features = [place('Duomo', [9.19, 45.46], { street: 'Piazza del Duomo', city: 'Milan', state: 'Lombardy', country: 'Italy' }),
      place(null, [1, 2], via), place(null, [1.1, 2], via), place('Berlin', [13, 52], { city: 'Berlin', state: 'Berlin', country: 'Germany' }), { geometry: null }];
    same(await maps.search('duomo & co'), [{ at: [45.46, 9.19], name: 'Duomo', where: 'Piazza del Duomo, Milan, Lombardy, Italy' },
      { at: [2, 1], name: 'Via Roma 1', where: 'Turin, Italy' }, { at: [52, 13], name: 'Berlin', where: 'Germany' }]);
    assert.ok(server.asked[0][0].startsWith('/api/?q=duomo+%26+co&'), server.asked[0][0]);
    assert.strictEqual(await maps.nameOf(45.46, 9.19), 'Duomo');
    assert.ok(server.asked[1][0].includes('/reverse?lat=45.460000&lon=9.190000'), server.asked[1][0]);
    features = [];
    same([await maps.search('x'), await maps.nameOf(1, 1)], [[], '']);
    status = 429;
    await assert.rejects(maps.search('x'), /busy/);
  });
});

// ------------------------------------------------------------ the page's side

describe('Held', () => {
  const patch = h.patcher();
  let siboot, page, phones, held, ready;
  const loc = (what, more = {}) => page.act({ action: 'location', do: what, ...more });
  const shown = () => siboot.snapshot().location, phone = () => phones[phones.length - 1], card = () => siboot.snapshot().task;
  const ended = () => h.ended(siboot), until = h.until;
  const set = async (at = PARIS, more = {}) => {
    same(await loc('set', { at, ...more }), { ok: true });
    const t = await ended();
    assert.strictEqual(t.error, '');
    return t.result;
  };

  beforeEach(async () => {
    state.removeTree(state.home());
    fs.mkdirSync(state.home(), { recursive: true });
    phones = []; held = []; ready = null;
    patch(location.pace, 'tick', 10); patch(location.pace, 'resend', 50);
    patch(awake, 'hold', () => { held.push('on'); return () => held.push('off'); });
    patch(maps, 'nameOf', async () => 'Looked up');
    patch(appMod.App.prototype, 'developerDevice', async function (what) {
      if (ready) throw ready;
      assert.strictEqual(what, 'Location spoofing');
      phones.push(new Phone());
      this.session = phone();
      return phone();
    });
    siboot = new appMod.App();
    page = await h.pageOf(siboot);
  });
  afterEach(async () => { await siboot.location.shut(); page.stop(); await siboot.running; patch.restore(); });

  test("a place is held until it's reset", async () => {
    assert.strictEqual(shown().at, null);
    assert.strictEqual(await set(), 'Location set to 48.85840, 2.29450.');
    same([shown().at, held], [PARIS, ['on']]);
    // The task's tunnel is the location's now: another task would open its own.
    assert.strictEqual(siboot.session, null);
    await until(() => phone().places.length > 3, 'it being sent again');
    assert.ok(phone().places.every(p => String(p) === String(PARIS)));
    // Moved at once, with no task, and called what the saved place is.
    same(await loc('set', { at: SYDNEY, name: 'Opera' }), { ok: true, message: 'Location set to Opera.' });
    same([phone().places.pop(), shown().at, phones.length], [SYDNEY, SYDNEY, 1]);
    assert.strictEqual((await loc('reset')).message, 'Location reset. This iPhone is using its own again.');
    same([phone().places.pop(), phone().closed, shown().at, held], [null, true, null, ['on', 'off']]);
    const told = phone().got.length;
    await sleep(100);
    assert.strictEqual(phone().got.length, told);
    assert.strictEqual((await loc('reset')).ok, true);     // nothing to reset
    await set(LOUVRE);
    same([phones.length, held], [2, ['on', 'off', 'on']]);
  });

  test("what isn't a place is refused", async () => {
    for (const at of [null, [91, 0], [0, 181], [1], ['1', '2'], [true, 1], [null, 0]]) {
      await loc('set', { at });
      assert.strictEqual((await ended()).error, "That isn't a valid coordinate.", String(at));
    }
    same(phones, []);
  });

  test("a connection that closed is opened again when it's needed", async () => {
    await set();
    patch(location.pace, 'resend', 60000);      // nobody noticed yet
    await sleep(50);
    phone().mode = 'gone';
    assert.strictEqual(await set(LOUVRE), 'Location set to 48.86060, 2.33760.');
    same([phones.length, phones[0].closed, phone().places[0], held], [2, true, LOUVRE, ['on', 'off', 'on']]);
  });

  test('a connection that closes meanwhile is said', async () => {
    await set();
    phone().mode = 'gone';
    await until(() => shown().at === null, 'the closed connection');
    await until(() => card().error, "what's said");
    same([card().error, held], [location.CLOSED, ['on', 'off']]);
  });

  test("one answer missed is let go and three aren't", async () => {
    await set();
    phone().mode = 'refuse';
    const told = phone().got.length;
    await until(() => phone().got.length > told, 'a send that fails');
    phone().mode = 'ok';
    await sleep(150);
    same(shown().at, PARIS);
    phone().mode = 'silent';
    await until(() => shown().at === null, 'it giving up');
    await until(() => card().error, "what's said");
    assert.strictEqual(card().error, location.CLOSED);
  });

  test('a setup that fails is said and holds nothing', async () => {
    ready = new appMod.Cancelled('Location spoofing cancelled.');
    await loc('set', { at: PARIS });
    assert.strictEqual((await ended()).error, 'Location spoofing cancelled.');
    same([shown().at, held, siboot.location.sim], [null, [], null]);
  });

  test('saved places', async () => {
    same(await loc('place_save', { at: PARIS, name: ' Eiffel ' }), { ok: true, message: '' });
    await loc('place_save', { at: SYDNEY, name: '  ' });
    same(shown().places, [{ id: 1, name: 'Eiffel', at: PARIS }, { id: 2, name: '-33.85680, 151.21530', at: SYDNEY }]);
    await loc('place_rename', { id: 2, name: 'Opera' });
    await loc('place_delete', { id: 1 });
    await loc('place_save', { at: LOUVRE, name: 'Louvre' });
    same(new appMod.App().location.shown().places.map(p => [p.id, p.name]), [[2, 'Opera'], [3, 'Louvre']]);      // the next start
    await loc('place_rename', { id: 3, name: '' });
    assert.strictEqual(shown().places[1].name, '48.86060, 2.33760');
    state.writePrivate(state.path('places.json'), '[{"id": 1}]');
    same(location.saved(), []);
  });

  // ---------------------------------------------------------------- routes

  const FAST = [[0, 0], [0, 0.0001], [0, 0.0002]];       // 22 m
  /** A route recorded over `seconds`. */
  const load = (seconds = 0.2, points = FAST) => {
    const p = h.patcher(), route = new routes.Route('Run', points, points.map((_, i) => i * seconds / (points.length - 1)));
    p(location, 'read', () => route);
    try { return siboot.location.load(Buffer.alloc(0), 'Run.gpx'); } finally { p.restore(); }
  };
  const play = async () => {
    same(await loc('play'), { ok: true });
    assert.strictEqual((await ended()).error, '');
    assert.strictEqual(phone().places.pop()[0], 0);       // on its way along the equator
  };

  test('a route is played to its end and stays there', async () => {
    same(load(), { way: 1 });
    const s = shown();
    same([s.route.name, s.speed, s.route.speeds.map(x => x[0])], ['Run', 'recorded', ['recorded', 'walk', 'cycle', 'drive']]);
    same(await loc('way'), { ok: true, way: 1, points: FAST });
    await play();
    await until(() => card().result, 'the end');
    assert.strictEqual(card().result, 'Route finished. This iPhone stays at its last point.');
    same([shown().at, shown().playing], [[0, 0.0002], null]);
    const east = phone().places.map(p => p[1]);
    same([east[0], east], [0, [...east].sort((a, b) => a - b)]);
    assert.ok(new Set(east).size > 5);
    await until(() => phone().places.length > east.length + 2, 'it being held there');
  });

  test('it starts again or goes home', async () => {
    load(0.1);
    await loc('choose', { end: 'again' });
    await play();
    await until(() => phone().places.filter(p => p && p[1] === 0.0002).length > 1, 'its end again');
    await loc('choose', { end: 'reset' });         // on the way
    await until(() => shown().at === null, 'the end');
    await until(() => card().result, "what's said");
    assert.ok(card().result.includes('using its own location again'));
    same([phone().places.pop(), phone().closed, held], [null, true, ['on', 'off']]);
  });

  test('it pauses and carries on', async () => {
    load(2);
    await play();
    await until(() => shown().playing.elapsed > 0.1, 'it moving');
    await loc('pause');
    await sleep(50);
    const { at } = shown();
    await sleep(200);
    same([shown().at, shown().playing.paused, phone().places.pop()], [at, true, at]);
    await loc('resume');
    await sleep(50);
    const now = shown();
    assert.strictEqual(now.playing.paused, false);
    assert.ok(at[1] < now.at[1] && now.at[1] < 0.0002, String(now.at));
    await loc('stop');
    const stopped = shown();
    same([stopped.playing, card().result], [null, 'Route stopped. This iPhone stays where it got to.']);
    await sleep(100);
    same(shown().at, stopped.at);
    same(await loc('stop'), { ok: false, message: 'No route is playing.' });
  });

  test("what's refused on the way", async () => {
    load(30);
    await play();
    for (const [what, more] of [['drop', {}], ['find', {}], ['play', {}], ['choose', { speed: 'walk' }], ['choose', { mode: 'walk' }]]) {
      const answer = await loc(what, more);
      assert.match(answer.message || (await ended()).error, /playing/, what);
    }
    assert.throws(() => load(), /playing/);
    // A place set meanwhile ends it.
    await loc('set', { at: PARIS });
    same([shown().playing, shown().at], [null, PARIS]);
    await sleep(50);
    same(phone().places.pop(), PARIS);
  });

  test('a send that fails ends the route and holds the place', async () => {
    load(30);
    await play();
    phone().mode = 'refuse';
    await until(() => shown().playing === null, "the route's end");
    phone().mode = 'ok';
    await until(() => card().error.includes('not permitted'), "what's said");
    const told = phone().places.length;
    await until(() => phone().places.length > told + 2, 'the place being held');
    assert.ok(shown().at);
  });

  test('a file with one place only says where', async () => {
    same(siboot.location.load(Buffer.from('48.8584, 2.2945'), 'place.txt'), { place: PARIS });
    assert.strictEqual(shown().route, null);
    same(await loc('way'), { ok: true, way: 0, points: [] });
  });

  test('a planned route', async () => {
    const asked = [];
    patch(planner, 'plan', async (stops, mode, check) => {
      asked.push([stops, mode]);
      check();
      return new planner.Planned(mode, FAST, [{ name: 'Via Roma', limit: ['posted', 50, false], speed: 50 / 3.6 }, { name: null, limit: null, speed: 100 }], [0, 1]);
    });
    patch(siboot.mobile, 'requireInternet', async () => {});
    const find = async () => { await loc('find'); return (await ended()).error; };
    load();
    assert.strictEqual(await find(), 'Add two stops to plan a route.');
    await loc('stop_add', { at: [1, 1], name: 'One' });
    assert.strictEqual(await find(), 'Add one more stop to plan a route.');
    await loc('stop_add', { at: [2, 2] });
    await until(() => shown().stops[1].name === 'Looked up', "the stop's name");
    await loc('stop_add', { at: [3, 3], name: 'Three' });
    await loc('stop_move', { id: 3, up: true });
    await loc('stop_move', { id: 1, up: true });
    await loc('stop_remove', { id: 2 });
    same(shown().stops.map(s => s.name), ['One', 'Three']);
    await loc('choose', { mode: 'walk' });
    same([await find(), asked], ['', [[[[1, 1], [3, 3]], 'walk']]]);
    const s = shown();
    same([s.route, s.planned.mode, s.planned.mapped, s.planned.start], [null, 'walk', 1, null]);
    // From where the iPhone is told it is.
    await set();
    assert.strictEqual(shown().planned, null);
    await find();
    same([asked[asked.length - 1][0], shown().planned.start], [[PARIS, [1, 1], [3, 3]], PARIS]);
    await loc('choose', { from_here: false });
    assert.strictEqual(shown().planned, null);
    await find();
    same(asked[asked.length - 1][0], [[1, 1], [3, 3]]);
    await play();
    const p = await until(() => shown().playing, 'it playing');
    same([p.planned, p.road.name, p.road.limit], [true, 'Via Roma', ['posted', 50, false]]);
    assert.match((await loc('stops_clear')).message, /playing/);
    await until(() => shown().playing === null, 'its end');
    same([shown().at, shown().planned === null], [[0, 0.0002], false]);
    await loc('stops_clear');
    same([shown().stops, shown().planned], [[], null]);
  });

  test("stops changed while it's planned", async () => {
    patch(siboot.mobile, 'requireInternet', async () => {});
    patch(planner, 'plan', async mode => {
      await loc('stops_clear');
      return new planner.Planned(mode, FAST, [{ name: null, limit: null, speed: 1 }], [0, 0]);
    });
    for (const at of [[1, 1], [2, 2]]) await loc('stop_add', { at, name: 'x' });
    await loc('find');
    assert.match((await ended()).result, /stops changed/);
    assert.strictEqual(shown().planned, null);
  });

  // ---------------------------------------------------------------- over HTTP

  test("the map's pictures", async () => {
    patch(maps, 'tile', async z => { if (z === 9) throw new maps.MapError('no'); return [PNG, 1234]; });
    const [status, headers, body] = await page.ask('GET', 'map/3/4/5.png');
    same([status, headers['cache-control'], body], [200, 'private, max-age=1234', PNG]);
    for (const p of ['map/9/1/1.png', 'map/3/4/x.png', 'map/3/4/5', 'map/../settings.json']) assert.strictEqual((await page.ask('GET', p))[0], 404, p);
  });

  test('a route is sent like an IPA', async () => {
    const answers = [];
    for (const [name, data] of [['Way%20home.csv', '1,1\n1,2'], ['place.txt', '1,1'], ['..%2Fx.gpx', '<gpx>'], ['empty', '']]) {
      answers.push(JSON.parse((await page.ask('POST', 'api/route?name=' + name, data))[2]));
    }
    same(answers.slice(0, 2), [{ ok: true, way: 1 }, { ok: true, place: [1, 1] }].map(a => a));
    same([shown().route.name, shown().speed], ['Way home', 'walk']);
    assert.match(answers[2].message, /couldn't read x\.gpx as a route/);
    same(answers[3], { ok: false, message: 'The file is empty.' });
    assert.ok(!fs.existsSync(state.path('route.part')));
  });

  test('a search', async () => {
    patch(maps, 'search', async text => [{ at: [1, 2], name: text, where: '' }]);
    same(await loc('search', { text: ' duomo ' }), { ok: true, found: [{ at: [1, 2], name: 'duomo', where: '' }] });
    same(await loc('search', { text: '45, 9' }), { ok: true, found: [{ at: [45, 9], name: '', where: '' }] });
    const busy = 'The search server is busy. Try again in a minute.';
    patch(maps, 'search', async () => { throw new maps.MapError(busy); });
    same(await loc('search', { text: 'x' }), { ok: false, message: busy });
  });

  test('quitting gives the location back', async () => {
    await set();
    await siboot.location.shut();
    same([phone().places.pop(), phone().closed, held], [null, true, ['on', 'off']]);
  });
});
