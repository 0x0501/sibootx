'use strict';
// Tools › Location: where this iPhone is told it is. SideInstaller's Location
// page (LocationView.swift): a place set through Apple's developer tools
// (device/dvt.js), which needs the developer disk image, as JIT does; saved
// places; and routes, from a file (routes.js) or planned along streets
// (planner.js), that the iPhone then moves along. Port of
// ashell/sibootx/location.py.
//
// iOS gives an iPhone its own location back once the connection that set
// another one ends, and when it isn't told again for a while. So a loop holds
// that connection, on a tunnel no other task uses, and sends the place every
// 4 s, or where a route has got to every half second; and Picture in Picture,
// which the page starts while this holds (awake.js), keeps Node.js Lab running
// behind the app the location is for.

const awake = require('./awake');
const maps = require('./maps');
const planner = require('./planner');
const routes = require('./routes');
const state = require('./state');
const dvt = require('./device/dvt');
const tcp = require('./device/tcp');
const { Event, Lock } = require('./util');
const { line: log } = require('./log');

const TITLE = 'Location spoofing';
const pace = { resend: 4000, tick: 500 };      // ms between sends of a place that's held (StikDebug's), and along a route
const FAILED = 3;                  // sends in a row: a connection that has died can still look open
const STAY = 'stay', AGAIN = 'again', RESET = 'reset';     // what a route does at its end
const ENDS = [STAY, AGAIN, RESET];

const CLOSED = 'The connection that held the location closed, so this iPhone goes back to its own. Set the location again to go on.';

class LocationError extends Error {}

/** The [latitude, longitude] the page or a command sent, or an error in words. */
function pointOf(at) {
  if (Array.isArray(at) && at.length === 2 && at.every(v => typeof v === 'number') && routes.valid(...at)) return [at[0], at[1]];
  throw new LocationError("That isn't a valid coordinate.");
}

/** The saved places: [{id, name, at}]. */
function saved() {
  try {
    return JSON.parse(state.readText('places.json', '[]')).map(p => {
      if (!Number.isInteger(p.id) || typeof p.name !== 'string') throw new LocationError('not a place');
      return { id: p.id, name: p.name, at: pointOf(p.at) };
    });
  } catch (e) { return []; }
}

const text = v => (typeof v === 'string' ? v : '');

class Location {
  constructor(app) {
    this.app = app;
    this.sending = new Lock();             // one message at a time to the iPhone
    this.session = this.sim = null;        // the tunnel and the service on it, while a place is held
    this.over = this.release = null;       // what ends its loop, and what lets Node.js Lab stop again
    this.at = null;                        // where the iPhone is told it is
    this.playing = null;                   // a route on its way: {timeline, planned, started (had it never paused), elapsed, paused}
    this.places = saved();
    this.stops = []; this.numbers = 0;
    this.mode = routes.DRIVE; this.fromHere = true;
    this.route = this.planned = null;      // the way on the map: from a file or planned, one at a time
    this.asked = null;                     // the plan that's on its way
    this.speed = routes.WALK; this.end = STAY;
    this.way = 0;                          // which way is on the map: the page asks for its points once it changes
  }

  // ---------------------------------------------------------- the page

  /** What the page shows of it. */
  shown() {
    const { playing: p, planned, route } = this;
    return {
      at: this.at, places: this.places, stops: this.stops.map(s => ({ ...s })), mode: this.mode, from_here: this.fromHere, speed: this.speed,
      end: this.end, way: this.way,
      route: route && { name: route.name, distance: route.distance, speeds: route.speeds.map(s => [s, route.duration(s)]) },
      planned: planned && { mode: planned.mode, distance: planned.distance, mapped: planned.mapped, duration: planned.timeline.duration,
        start: planned.start },
      playing: p && { elapsed: p.elapsed / 1000, duration: p.timeline.duration, paused: p.paused, planned: p.planned !== null,
        road: p.planned && p.planned.road(p.elapsed / 1000) },
    };
  }

  /** The way on the map, as few points as it takes. */
  drawn() {
    const way = this.planned || this.route, round = v => Number(v.toFixed(5));
    return { way: this.way, points: way ? routes.drawn(way.points).map(([a, b]) => [round(a), round(b)]) : [] };
  }

  // ---------------------------------------------------------- holding a place

  /** The connection the location is held on, unless it's open. */
  async open() {
    if (this.sim !== null) return;
    const s = await this.app.developerDevice(TITLE);
    this.app.status('Opening the location service');
    const sim = await dvt.LocationSimulation.open(s);
    this.app.handOver(s);
    this.session = s; this.sim = sim;
  }

  /** Lets go of the connection, and of Node.js Lab. `clear`: the iPhone's own location is asked for first; the
   *  connection's end gives it back too. */
  async close(clear) {
    const release = await this.sending.run(async () => {
      const { sim, session, over, release: its } = this;
      this.sim = this.session = this.over = this.release = null;
      if (over) over.set();
      if (sim) {
        if (clear) {
          try { await sim.clear(5); } catch (e) { log(`location: not reset (${e.message}); its connection's end does it`); }
        }
        sim.close();
      }
      if (session) session.close();
      return its;
    });
    if (release) release();
  }

  /** Nothing is held any more: a route planned from there wouldn't start there. */
  forget() {
    const held = this.at;
    this.at = this.playing = null;
    if (held && this.fromHere) this.dropPlan();
  }

  send(point) {
    return this.sending.run(async () => {
      if (this.sim === null) throw new tcp.TcpError('the connection closed');
      await this.sim.set(...point);
      this.at = point;
    });
  }

  /** Tells the iPhone it's at `point` and goes on telling it, in a task: the connection is opened first when there's
   *  none. One that closed without a word is opened again. */
  async put(point) {
    for (;;) {
      const kept = this.sim !== null;
      try {
        await this.open();
        await this.send(point);
        break;
      } catch (e) {
        await this.close(false);
        if (!kept) { this.forget(); throw e; }
        log(`location: the connection had closed (${e.message}); opening it again`);
      }
    }
    if (this.over === null) {
      this.over = new Event();
      this.release = awake.hold();
      this.keep(this.over).catch(e => log('location: ' + (e.stack || e.message)));
    }
  }

  /** The loop that goes on telling the iPhone where it is, until it's `over`. */
  async keep(over) {
    let failed = 0, tried = Date.now();
    while (!await over.wait(pace.tick)) {
      const sent = await this.sending.run(async () => {
        const now = Date.now(), { sim, playing: p } = this;
        if (over.isSet() || sim === null) return null;
        const moving = p !== null && !p.paused;
        let point = this.at, elapsed = 0;
        if (moving) {
          elapsed = Math.min(now - p.started, p.timeline.duration * 1000);
          point = p.timeline.at(elapsed / 1000);
        } else if (now - tried < pace.resend) return {};
        tried = now;
        try { await sim.set(...point); } catch (error) { return { error, moving, p }; }
        failed = 0;
        this.at = point;
        if (moving) p.elapsed = elapsed;
        return { arrived: moving && elapsed >= p.timeline.duration * 1000, p };
      });
      if (sent === null) return;
      if (sent.arrived) await this.arrived(sent.p);
      if (!sent.error) continue;
      failed += 1;
      log(`location: not sent (${sent.error.message})`);
      if (sent.error instanceof tcp.TcpError || failed >= FAILED) {
        await this.close(false);
        this.forget();
        this.app.note('location', TITLE, { error: CLOSED });
        return;
      }
      if (sent.moving) {
        // The iPhone stays where it got to, and is told so again below.
        this.halt(sent.p);
        this.app.note('location', TITLE, { error: `The route stopped: ${sent.error.message.replace(/\.+$/, '')}.` });
      }
    }
  }

  /** Ends the route `p` where it is. False when it isn't playing. */
  halt(p) {
    if (p === null || this.playing !== p) return false;
    this.playing = null;
    return true;
  }

  async arrived(p) {
    const { end } = this;
    if (end === AGAIN && p.timeline.duration > 0 && this.playing === p) {
      p.started = Date.now(); p.elapsed = 0;
      log("location: the route's end, starting again");
      return;
    }
    if (!this.halt(p)) return;
    let said = 'Route finished. This iPhone stays at its last point.';
    if (end === RESET) {
      await this.close(true);
      this.forget();
      said = 'Route finished. This iPhone is using its own location again.';
    }
    this.app.note('location', TITLE, { result: said });
  }

  // ---------------------------------------------------------- what tasks do

  /** Tells the iPhone it's at `at`, called `name` where that's a saved place. */
  async set(at, name = '', put = p => this.put(p)) {
    const point = pointOf(at);
    this.playing = null;
    await put(point);
    if (this.fromHere) this.dropPlan();        // it started where the iPhone was
    log('location: set to ' + routes.shown(point));
    return `Location set to ${name || routes.shown(point)}.`;
  }

  /** Puts the iPhone at the way's first point and moves it along. */
  async play() {
    if (this.playing !== null) throw new LocationError('A route is playing already.');
    const { planned } = this;
    if (planned === null && this.route === null) throw new LocationError('Plan a route or import one first.');
    const timeline = planned ? planned.timeline : this.route.timeline(this.speed);
    await this.put(timeline.points[0]);
    this.playing = { timeline, planned, started: Date.now(), elapsed: 0, paused: false };
    log(`location: playing ${planned ? 'a planned route' : 'a route from a file'}, ${Math.trunc(timeline.duration)} s`);
    return '';
  }

  /** Plans a route to a place and plays it, from `start` or else from where the iPhone is told it is: Shortcuts' Travel
   *  to Place in SideInstaller. The page shows it as if it had been planned there. */
  async travel(to, name = '', start = null, startName = '', mode = routes.WALK) {
    if (!start && this.at === null) throw new LocationError('Set a location first, or say where the route starts.');
    this.playing = null;
    this.mode = planner.COSTING[mode] ? mode : routes.WALK;
    this.fromHere = !start; this.end = STAY; this.stops = [];
    this.dropPlan();
    if (start) this.addStop(start, startName);
    this.addStop(to, name);
    const changed = await this.findRoute();
    if (changed) throw new LocationError(changed);
    const { planned } = this;
    await this.play();
    return `Route started: ${routes.inWords(planned.distance, planned.timeline.duration)}.`;
  }

  /** Plays the way in a file, at `speed` or else as it was recorded, or walking: SideInstaller's Play GPX Route. */
  async playFile(data, fileName, speed = '') {
    this.playing = null;
    const { place } = this.load(data, fileName);
    if (place) return this.set(place, routes.stem(fileName));
    this.choose({ speed, end: STAY });
    const { route } = this;
    await this.play();
    return `Route started: ${routes.inWords(route.distance, route.duration(this.speed))}.`;
  }

  /** What a command asks for, in a task: `r` as the page's requests are. */
  ask(r) {
    const name = text(r.name);
    if (r.do === 'travel') return this.travel(r.at, name, r.start, text(r.start_name), r.mode);
    if (r.do === 'file') return this.playFile(Buffer.from(text(r.data), 'base64'), name || 'Route', r.speed);
    return this.set(r.at, name);
  }

  /** Plans a route through the stops, from where the iPhone is told it is when that's how it's set. */
  async findRoute() {
    this.still('plan another');
    const start = this.fromHere ? this.at : null, { mode } = this, asked = this.asked = {};
    const stops = [...(start ? [start] : []), ...this.stops.map(s => s.at)];
    if (stops.length < 2) throw new LocationError(stops.length ? 'Add one more stop to plan a route.' : 'Add two stops to plan a route.');
    await this.app.mobile.requireInternet('route');
    this.app.status('Finding the route');
    const planned = await planner.plan(stops, mode, () => this.app.checkCancel());
    planned.start = start;
    if (this.asked !== asked) return 'The stops changed meanwhile. Find the route again.';
    this.route = this.asked = null; this.planned = planned;
    this.way += 1;
    log(`location: planned a ${mode} route through ${stops.length} places: ${planned.points.length} points, ${Math.trunc(planned.distance)} m, ` +
      `${Math.trunc(planned.timeline.duration)} s${planned.mapped === null ? '' : `, ${Math.trunc(planned.mapped * 100)}% of the limits mapped`}`);
    return '';
  }

  // ---------------------------------------------------------- what's done at once

  /** `set` with no task, while the connection is open. null when it takes one. */
  async move(at, name = '') {
    if (this.sim === null) return null;
    try { return await this.set(at, name, p => this.send(p)); } catch (e) {
      if (e instanceof LocationError) throw e;
      log('location: not moved at once: ' + e.message);
      return null;
    }
  }

  /** The iPhone's own location again. */
  async reset() {
    await this.close(true);
    this.forget();
    log('location: reset');
    return 'Location reset. This iPhone is using its own again.';
  }

  still(what) { if (this.playing !== null) throw new LocationError(`A route is playing. Stop it to ${what}.`); }

  /** Forgets the planned route, and one that's on its way, once what it was made from changed. One that's playing goes
   *  on. */
  dropPlan() {
    if (this.playing !== null && this.playing.planned !== null) return;
    this.asked = null;
    if (this.planned !== null) { this.planned = null; this.way += 1; }
  }

  pause() { if (this.playing !== null) this.playing.paused = true; }

  resume() {
    const p = this.playing;
    if (p !== null && p.paused) { p.started = Date.now() - p.elapsed; p.paused = false; }
  }

  /** Ends the route where it has got to, and keeps the iPhone there. */
  stop() {
    if (!this.halt(this.playing)) throw new LocationError('No route is playing.');
    this.app.note('location', TITLE, { result: 'Route stopped. This iPhone stays where it got to.' });
  }

  /** How a route is travelled. Its end can change on the way. */
  choose({ mode, fromHere, speed, end }) {
    if (planner.COSTING[mode] && mode !== this.mode) { this.still('change it'); this.mode = mode; this.dropPlan(); }
    if (typeof fromHere === 'boolean' && fromHere !== this.fromHere) { this.still('change it'); this.fromHere = fromHere; this.dropPlan(); }
    if (this.route !== null && this.route.speeds.includes(speed)) { this.still('change it'); this.speed = speed; }
    if (ENDS.includes(end)) this.end = end;
  }

  /** A route from a file: kept as the way on the map. A file with one spot in it only says where that is, and the page
   *  moves the map there: {place: …}. */
  load(data, fileName) {
    const route = module.exports.read(data, fileName);
    if (route.single) return { place: route.points[0] };
    this.still('import another');
    this.asked = this.planned = null;
    this.route = route; this.speed = route.speeds[0];
    this.way += 1;
    log(`location: a route from a file: ${route.points.length} points, ${Math.trunc(route.distance)} m${route.times ? ', timed' : ''}`);
    return { way: this.way };
  }

  /** Takes the way off the map. */
  drop() {
    this.still('remove it');
    this.route = this.planned = this.asked = null;
    this.way += 1;
  }

  // ---------------------------------------------------------- stops

  changing() {
    if (this.playing !== null && this.playing.planned !== null) throw new LocationError('The route is playing. Stop it to change its stops.');
  }

  /** Adds a stop. One with no name is looked up, and named once the answer comes. */
  addStop(at, name = '') {
    const point = pointOf(at);
    this.changing();
    this.numbers += 1;
    const stop = { id: this.numbers, name: name.trim(), at: point };
    this.stops.push(stop);
    this.dropPlan();
    if (!stop.name) maps.nameOf(...point).then(found => { stop.name = stop.name || found; }, e => log("location: a stop's name: " + e.message));
  }

  stopAt(number) {
    const at = this.stops.findIndex(s => s.id === number);
    if (at < 0) throw new LocationError("That stop isn't there any more.");
    return at;
  }

  moveStop(number, by) {
    this.changing();
    const at = this.stopAt(number), to = at + (by > 0 ? 1 : -1);
    if (to < 0 || to >= this.stops.length) return;
    [this.stops[at], this.stops[to]] = [this.stops[to], this.stops[at]];
    this.dropPlan();
  }

  removeStop(number) { this.changing(); this.stops.splice(this.stopAt(number), 1); this.dropPlan(); }
  clearStops() { this.changing(); this.stops = []; this.dropPlan(); }

  // ---------------------------------------------------------- saved places

  /** `places` in place of the saved ones: from `saved()`, which a command can have changed meanwhile. */
  keepPlaces(places) { this.places = places; state.writePrivate(state.path('places.json'), JSON.stringify(places)); }

  /** Saved under its coordinate when it isn't given a name. */
  savePlace(name, at) {
    const point = pointOf(at), places = saved();
    const place = { id: Math.max(0, ...places.map(p => p.id)) + 1, name: name.trim() || routes.shown(point), at: point };
    this.keepPlaces(places.concat([place]));
    return place;
  }
  renamePlace(number, name) {
    this.keepPlaces(saved().map(p => (p.id === number ? { ...p, name: name.trim() || routes.shown(p.at) } : p)));
  }
  deletePlace(number) { this.keepPlaces(saved().filter(p => p.id !== number)); }

  /** siboot X ends, or starts again into a new build. */
  async shut() {
    if (this.sim === null) return;
    log('location: given back as siboot X ends');
    await this.close(true);
  }
}

module.exports = { TITLE, pace, CLOSED, LocationError, saved, read: routes.read, Location };
