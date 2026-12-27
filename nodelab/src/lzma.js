'use strict';
// .xz and .lzma (the old "alone" format), for the tweaks packed that way
// (deb.js): most of them are, and Node has neither. After Igor Pavlov's LZMA
// specification and the .xz file format's; what other filters than LZMA2 (the
// ones for a processor's code) made is refused.

const nodeCrypto = require('crypto');
const { from: ours, toBuffer } = require('./bytes');
const { Out } = require('./zstd');
const { crc32 } = require('./sign/zip');

class LzmaError extends Error {}

const XZ = [0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00];
const isXz = (data, at) => XZ.every((b, i) => data[at + i] === b);
const HALF = 1024;          // a probability with no history: 11 bits
const probs = n => new Uint16Array(n).fill(HALF);

/** What the range coder's bits say, literals and matches into `out`. */
class Decoder {
  constructor(data, out) { this.data = data; this.out = out; this.at = 0; this.end = data.length; this.start = out.size; }

  /** `lc` bits of the byte before, `lp` and `pb` of the place, choose what a literal and a match expect. */
  properties(byte) {
    if (byte >= 225) throw new LzmaError('its settings are damaged');
    this.lc = byte % 9; this.lp = Math.floor(byte / 9) % 5; this.pb = Math.floor(byte / 45);
    this.reset();
  }

  reset() {
    this.literal = probs(0x300 << (this.lc + this.lp));
    this.isMatch = probs(192); this.isRep = probs(12); this.isRep0 = probs(12); this.isRep1 = probs(12); this.isRep2 = probs(12);
    this.isRep0Long = probs(192);
    this.slot = probs(256); this.special = probs(128); this.align = probs(16);
    // A length: its first choices, then the low, middle and high ones.
    this.lengths = [probs(2 + 16 * 8 * 2 + 256), probs(2 + 16 * 8 * 2 + 256)];
    this.state = 0; this.rep = [0, 0, 0, 0];
  }

  /** Starts the range coder at `at`. */
  begin(at, end) {
    if (at + 5 > end || end > this.data.length || this.data[at]) throw new LzmaError("it's damaged");
    this.range = 0xFFFFFFFF; this.code = this.data.readUInt32BE(at + 1); this.at = at + 5; this.end = end;
  }

  more() {
    if (this.at >= this.end) throw new LzmaError("it's cut short");
    this.range = (this.range << 8) >>> 0;
    this.code = ((this.code << 8) | this.data[this.at++]) >>> 0;
  }

  bit(p, i) {
    const v = p[i], bound = (this.range >>> 11) * v;
    let b;
    if (this.code < bound) { this.range = bound; p[i] = v + ((2048 - v) >> 5); b = 0; } else {
      this.range -= bound; this.code -= bound; p[i] = v - (v >> 5); b = 1;
    }
    if (this.range < 0x1000000) this.more();
    return b;
  }

  /** `n` bits through a tree of probabilities at `base`, the highest first. */
  tree(p, base, n) {
    let m = 1;
    for (let i = 0; i < n; i++) m = (m << 1) | this.bit(p, base + m);
    return m - (1 << n);
  }

  /** The lowest first. */
  reverse(p, base, n) {
    let m = 1, v = 0;
    for (let i = 0; i < n; i++) { const b = this.bit(p, base + m); m = (m << 1) | b; v |= b << i; }
    return v;
  }

  direct(n) {
    let v = 0;
    for (; n; n--) {
      this.range >>>= 1;
      if (this.code >= this.range) { this.code -= this.range; v = v * 2 + 1; } else v *= 2;
      if (this.range < 0x1000000) this.more();
    }
    return v;
  }

  length(p, place) {
    if (!this.bit(p, 0)) return 2 + this.tree(p, 2 + place * 8, 3);
    if (!this.bit(p, 1)) return 10 + this.tree(p, 2 + 128 + place * 8, 3);
    return 18 + this.tree(p, 2 + 256, 8);
  }

  distance(length) {
    const slot = this.tree(this.slot, Math.min(length - 2, 3) * 64, 6);
    if (slot < 4) return slot;
    const n = (slot >> 1) - 1, high = (2 | (slot & 1)) * 2 ** n;
    if (slot < 14) return high + this.reverse(this.special, high - slot, n);
    return high + this.direct(n - 4) * 16 + this.reverse(this.align, 0, 4);
  }

  /** Goes on until `out` holds `limit` bytes; true when an end mark came first (`limit` null: until it comes). */
  run(limit) {
    const { out, rep } = this, mask = (1 << this.pb) - 1, low = (1 << this.lp) - 1;
    while (limit === null || out.size < limit) {
      const n = out.size - this.start, place = n & mask, { state } = this;
      if (!this.bit(this.isMatch, (state << 4) + place)) {
        out.room(1);
        const { buf } = out, before = n ? buf[out.size - 1] : 0;
        const base = 0x300 * (((n & low) << this.lc) + (before >> (8 - this.lc)));
        let m = 1;
        if (state >= 7) {
          // After a match, the byte it would have gone on with helps to guess this one.
          let guess = buf[out.size - rep[0] - 1];
          while (m < 0x100) {
            const g = (guess >> 7) & 1, b = this.bit(this.literal, base + ((1 + g) << 8) + m);
            guess <<= 1;
            m = (m << 1) | b;
            if (g !== b) break;
          }
        }
        while (m < 0x100) m = (m << 1) | this.bit(this.literal, base + m);
        buf[out.size++] = m & 0xFF;
        this.state = state < 4 ? 0 : state < 10 ? state - 3 : state - 6;
        continue;
      }
      let length;
      if (!this.bit(this.isRep, state)) {
        length = this.length(this.lengths[0], place);
        const distance = this.distance(length);
        if (distance === 0xFFFFFFFF) return true;
        rep[3] = rep[2]; rep[2] = rep[1]; rep[1] = rep[0]; rep[0] = distance;
        this.state = state < 7 ? 7 : 10;
      } else {
        if (!n) throw new LzmaError("it's damaged");
        if (!this.bit(this.isRep0, state)) {
          if (!this.bit(this.isRep0Long, (state << 4) + place)) {
            this.state = state < 7 ? 9 : 11;
            if (rep[0] >= n) throw new LzmaError("it's damaged");
            out.copy(rep[0] + 1, 1);
            continue;
          }
        } else {
          let distance;
          if (!this.bit(this.isRep1, state)) distance = rep[1];
          else {
            if (!this.bit(this.isRep2, state)) distance = rep[2];
            else { distance = rep[3]; rep[3] = rep[2]; }
            rep[2] = rep[1];
          }
          rep[1] = rep[0]; rep[0] = distance;
        }
        length = this.length(this.lengths[1], place);
        this.state = state < 7 ? 8 : 11;
      }
      if (rep[0] >= n || (limit !== null && out.size + length > limit)) throw new LzmaError("it's damaged");
      out.copy(rep[0] + 1, length);
    }
    return false;
  }
}

/** The LZMA2 chunks of `data` from `at` on, into `out`; where they end. */
function lzma2(data, at, out) {
  const d = new Decoder(data, out);
  let props = false, dictionary = false;
  for (;;) {
    const control = data.readUInt8(at++);
    if (control === 0) return at;
    if (control === 1 || control >= 0xE0) { dictionary = true; props = false; d.start = out.size; } else if (!dictionary) throw new LzmaError("it's damaged");
    if (control < 0x80) {
      if (control > 2) throw new LzmaError("it's damaged");
      const size = data.readUInt16BE(at) + 1;
      at += 2;
      if (at + size > data.length) throw new LzmaError("it's cut short");
      out.add(data.subarray(at, at + size));
      at += size;
      continue;
    }
    const size = ((control & 0x1F) << 16) + data.readUInt16BE(at) + 1, packed = data.readUInt16BE(at + 2) + 1, how = (control >> 5) & 3;
    at += 4;
    if (how >= 2) { d.properties(data.readUInt8(at++)); props = true; } else if (!props) throw new LzmaError("it's damaged");
    else if (how === 1) d.reset();
    d.begin(at, at + packed);
    if (d.run(out.size + size) || d.at !== at + packed || d.code) throw new LzmaError("it's damaged");
    at += packed;
  }
}

/** A number as .xz writes it, 7 bits a byte, the lowest first: [it, where it ends]. */
function multibyte(data, at) {
  let n = 0;
  for (let i = 0; i < 9; i++) {
    const b = data.readUInt8(at++);
    n += (b & 127) * 2 ** (7 * i);
    if (b < 128) return [n, at];
  }
  throw new LzmaError("it's damaged");
}

let TABLE64 = null;
/** CRC-64 (ECMA-182, reflected), as the 8 bytes .xz keeps. */
function crc64(data) {
  if (!TABLE64) {
    TABLE64 = [new Uint32Array(256), new Uint32Array(256)];
    for (let n = 0; n < 256; n++) {
      let lo = n, hi = 0;
      for (let k = 0; k < 8; k++) {
        const odd = lo & 1;
        lo = ((lo >>> 1) | (hi << 31)) >>> 0;
        hi >>>= 1;
        if (odd) { lo = (lo ^ 0xD7870F42) >>> 0; hi = (hi ^ 0xC96C5795) >>> 0; }
      }
      TABLE64[0][n] = lo; TABLE64[1][n] = hi;
    }
  }
  const [low, high] = TABLE64;
  let lo = 0xFFFFFFFF, hi = 0xFFFFFFFF;
  for (let i = 0; i < data.length; i++) {
    const k = (lo ^ data[i]) & 0xFF;
    lo = ((lo >>> 8) | (hi << 24)) ^ low[k];
    hi = (hi >>> 8) ^ high[k];
  }
  const out = Buffer.alloc(8);
  out.writeUInt32LE(~lo >>> 0, 0); out.writeUInt32LE(~hi >>> 0, 4);
  return out;
}

/** The bytes of a check of each kind, and how the known ones are made. */
const CHECK_SIZE = [0, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 32, 64, 64, 64];
const CHECKS = { 1: d => { const b = Buffer.alloc(4); b.writeUInt32LE(crc32(toBuffer(d)), 0); return b; }, 4: crc64,
  10: d => nodeCrypto.createHash('sha256').update(toBuffer(d)).digest() };

function xz(data, out) {
  let at = 0;
  while (at < data.length) {
    if (!isXz(data, at)) throw new LzmaError("it's damaged");
    const kind = data.readUInt8(at + 7) & 15;
    at += 12;
    for (;;) {
      const head = data.readUInt8(at);
      if (!head) break;             // the index
      const size = (head + 1) * 4, flags = data.readUInt8(at + 1), start = out.size;
      if (data.readUInt32LE(at + size - 4) !== crc32(toBuffer(data.subarray(at, at + size - 4)))) throw new LzmaError("it's damaged");
      let p = at + 2, whole = null;
      if (flags & 0x40) [, p] = multibyte(data, p);
      if (flags & 0x80) [whole, p] = multibyte(data, p);
      const [filter] = multibyte(data, p);
      if ((flags & 3) || filter !== 0x21) throw new LzmaError("it's packed in a way siboot X can't read");
      const body = at + size;
      at = lzma2(data, body, out);
      while ((at - body) % 4) if (data.readUInt8(at++)) throw new LzmaError("it's damaged");
      const made = out.buf.subarray(start, out.size), check = CHECKS[kind];
      if ((whole !== null && whole !== made.length) ||
        (check && !check(made).equals(toBuffer(data.subarray(at, at + CHECK_SIZE[kind]))))) throw new LzmaError("it's damaged");
      at += CHECK_SIZE[kind];
    }
    // The index, whose size the last 12 bytes give, then those, and zeros between one stream and the next.
    let [records, p] = multibyte(data, at + 1);
    for (; records > 0; records--) { [, p] = multibyte(data, p); [, p] = multibyte(data, p); }
    while ((p - at) % 4) p++;
    if (p + 16 > data.length) throw new LzmaError("it's cut short");
    if (data[p + 14] !== 0x59 || data[p + 15] !== 0x5A) throw new LzmaError("it's damaged");
    at = p + 16;
    while (at < data.length && !data[at]) at++;
  }
}

/** The old format: its settings, the dictionary's size, what it unpacks to (all ones: until the end mark). */
function alone(data, out) {
  if (data.length < 18) throw new LzmaError("it's cut short");
  const size = data.readUInt32LE(5), high = data.readUInt32LE(9);
  const d = new Decoder(data, out);
  d.properties(data[0]);
  d.begin(13, data.length);
  d.run(size === 0xFFFFFFFF && high === 0xFFFFFFFF ? null : high * 2 ** 32 + size);
}

/** `data`, .xz or .lzma by how it starts, decompressed; an error when it's damaged, or unpacks to more than `most`. */
function decompress(data, most = 2 ** 30) {
  const out = new Out(most);
  data = ours(data);
  try {
    if (isXz(data, 0)) xz(data, out); else alone(data, out);
  } catch (e) {
    if (e instanceof RangeError) throw new LzmaError("it's cut short");
    throw e;
  }
  return toBuffer(out.buf.subarray(0, out.size));
}

module.exports = { LzmaError, decompress };
