'use strict';
// Apple's developer tools service (DTX messages over
// `com.apple.instruments.dtservicehub`), as far as simulating a location needs
// it: what Xcode's Simulate Location uses, and SideInstaller's Location page.
// It's there once the developer disk image is on the iPhone (jit.ensureDdi).
// Port of ashell/sibootx/device/dvt.py.
//
// iOS keeps a simulated location for as long as the connection that set it is
// open, and drops one that isn't sent again now and then (location.js does).
//
// Protocol read from jkcoxson/idevice (MIT): services/dvt.

const plist = require('../plist');

const SERVICE = ['com.apple.instruments.dtservicehub'];
const LOCATION = 'com.apple.instruments.server.services.LocationSimulation';

const MAGIC = 0x1F3D5B79, HEAD = 32, PAYLOAD = 16;
const CALL = 2, FAILED = 4;            // kinds: a method call, and an answer that is an NSError
const NULL = 10, BYTES = 2, NUMBER = 3;     // an argument's type; each comes after a null key
const MOST = 32 << 20;                 // a longer message isn't one

class DvtError extends Error {}

const words = (...v) => { const b = Buffer.alloc(v.length * 4); v.forEach((x, i) => b.writeUInt32LE(x >>> 0, i * 4)); return b; };

/** A string or a number as NSKeyedArchiver writes it. */
const archive = value => plist.dumps({ $version: 100000, $archiver: 'NSKeyedArchiver', $top: { root: new plist.UID(1) }, $objects: ['$null', value] },
  { binary: true });

/** What an NSKeyedArchiver archive holds, plain: an NSError is an object of its fields. */
function unarchive(data) {
  try {
    const whole = plist.loads(data), objects = whole.$objects;
    const value = (v, depth = 0) => {
      if (depth > 32) return null;
      if (v instanceof plist.UID) {
        if (Number(v.data) === 0) return null;         // "$null"
        v = objects[Number(v.data)];
      }
      if (v instanceof plist.Real) return v.value;
      if (!plist.isDict(v)) return v;
      if (v['NS.keys']) return Object.fromEntries(v['NS.keys'].map((k, i) => [value(k, depth + 1), value((v['NS.objects'] || [])[i], depth + 1)]));
      if (v['NS.objects']) return v['NS.objects'].map(o => value(o, depth + 1));
      if (v['NS.string'] !== undefined) return value(v['NS.string'], depth + 1);
      return Object.fromEntries(Object.entries(v).filter(([k]) => k !== '$class').map(([k, o]) => [k, value(o, depth + 1)]));
    };
    return value(whole.$top.root);
  } catch (e) { throw new DvtError(`an answer siboot X can't read (${e.message})`); }
}

/** A call's arguments: archived objects (Buffers) and numbers. Their own head: a buffer size (Xcode's 496), 0, their
 *  length, 0. */
function packed(args) {
  if (!args.length) return Buffer.alloc(0);
  const out = Buffer.concat(args.flatMap(a => (Buffer.isBuffer(a) ? [words(NULL, BYTES, a.length), a] : [words(NULL, NUMBER, a)])));
  return Buffer.concat([words(496, 0, out.length, 0), out]);
}

/** An NSError's words. */
function why(answer) {
  if (!plist.isDict(answer)) return String(answer || 'no reason given');
  const info = answer.NSUserInfo;
  return String((plist.isDict(info) && info.NSLocalizedDescription) || `${answer.NSDomain || 'error'} ${answer.NSCode}`);
}

/** One connection to the service. One call at a time. */
class Hub {
  constructor(conn) {
    this.conn = conn;
    this.calls = this.channels = 0;
    this.head = null; this.body = [];      // of a message that isn't all here yet
  }
  close() { this.conn.close(); }

  // A message's head: the magic, the head's own length, which fragment of how many, the length of what follows, the
  // conversation's number, how far into it, the channel, and whether an answer is wanted. A payload's: its kind, three
  // bytes of flags, the length of the arguments, that of arguments and object, more flags.
  async send(number, index, channel, wants, kind = 0, args = Buffer.alloc(0), what = Buffer.alloc(0)) {
    const payload = Buffer.concat([words(kind, args.length, args.length + what.length, 0), args, what]);
    const head = words(MAGIC, HEAD, 0, payload.length, number, index, channel, wants);
    head.writeUInt16LE(1, 10);         // one fragment, the first
    await this.conn.writeAll(Buffer.concat([head, payload]));
  }

  read(n, end) { return this.conn.readExact(n, Math.max((end - Date.now()) / 1000, 0.01)); }

  /** The next message whole: [its number, how far, its channel, whether it wants an answer, its kind, its object]. One
   *  that doesn't arrive in time is carried on with the next time: reading it from its middle would lose every message
   *  after it. */
  async next(end) {
    const broken = () => new DvtError("the developer service sent something siboot X can't read");
    for (;;) {
      if (this.head === null) {
        const head = await this.read(HEAD, end);
        if (head.readUInt32LE(0) !== MAGIC || head.readUInt32LE(4) !== HEAD || head.readUInt32LE(12) > MOST) throw broken();
        this.head = Buffer.from(head);
      }
      const fragment = this.head.readUInt16LE(8), count = this.head.readUInt16LE(10), size = this.head.readUInt32LE(12);
      if (count > 1 && fragment === 0) { this.head = null; this.body = []; continue; }       // the first of several is a head alone
      const piece = size ? Buffer.from(await this.read(size, end)) : Buffer.alloc(0), head = this.head;
      this.head = null;
      this.body.push(piece);
      if (fragment < count - 1) {
        if (this.body.reduce((n, b) => n + b.length, 0) > MOST) throw broken();
        continue;
      }
      const body = Buffer.concat(this.body), said = [head.readUInt32LE(16), head.readUInt32LE(20), head.readInt32LE(24), head.readUInt32LE(28)];
      this.body = [];
      if (body.length < PAYLOAD) return [...said, 0, Buffer.alloc(0)];
      const args = body.readUInt32LE(4), total = body.readUInt32LE(8);
      return [...said, body[0], body.subarray(PAYLOAD + args, PAYLOAD + Math.max(args, total))];
    }
  }

  /** Calls a method and waits for its answer: the object in it, null when it's only acknowledged. What the iPhone asks
   *  meanwhile is acknowledged too, or it would wait for it. */
  async call(channel, selector, args = [], timeout = 10) {
    this.calls += 1;
    const number = this.calls;
    await this.send(number, 0, channel, 1, CALL, packed(args), archive(selector));
    const end = Date.now() + timeout * 1000;
    for (;;) {
      const [theirs, index, wire, wants, kind, what] = await this.next(end);
      if (index && theirs === number) {
        const answer = what.length ? unarchive(what) : null;
        if (kind === FAILED) throw new DvtError(why(answer));
        return answer;
      }
      if (wants) await this.send(theirs, index + 1, wire, 0);
    }
  }

  /** A channel to one of the services the hub has. */
  async channel(name) {
    this.channels += 1;
    const code = this.channels;
    if (await this.call(0, '_requestChannelWithCode:identifier:', [code, archive(name)]) !== null) {
      throw new DvtError('the developer service has no ' + name.slice(name.lastIndexOf('.') + 1));
    }
    return code;
  }
}

/** Where the iPhone is told it is. */
class LocationSimulation {
  constructor(hub, channel) { this.hub = hub; this.channel = channel; }

  static async open(session) {
    const conn = await session.connect(SERVICE), hub = new Hub(conn);
    try { return new LocationSimulation(hub, await hub.channel(LOCATION)); } catch (e) { conn.close(); throw e; }
  }

  async set(latitude, longitude, timeout = 10) {
    await this.hub.call(this.channel, 'simulateLocationWithLatitude:longitude:',
      [archive(new plist.Real(latitude)), archive(new plist.Real(longitude))], timeout);
  }

  /** The iPhone's own location again. */
  async clear(timeout = 10) { await this.hub.call(this.channel, 'stopLocationSimulation', [], timeout); }
  close() { this.hub.close(); }
}

module.exports = { SERVICE, LOCATION, DvtError, archive, unarchive, why, Hub, LocationSimulation };
