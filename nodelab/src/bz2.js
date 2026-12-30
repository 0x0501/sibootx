'use strict';
// A bzip2 decoder, for the tweaks packed that way (deb.js); Node has none.

const { from: ours, toBuffer } = require('./bytes');
const { Out } = require('./zstd');

class Bz2Error extends Error {}

const damaged = () => new Bz2Error("it's damaged");

const TABLE = new Int32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n << 24;
  for (let k = 0; k < 8; k++) c = c < 0 ? (c << 1) ^ 0x04C11DB7 : c << 1;
  TABLE[n] = c;
}

/** Bits, the highest of each byte first. */
class Bits {
  constructor(data) { this.data = data; this.at = 0; this.held = 0; this.count = 0; }
  read(n) {
    if (n > 24) return this.read(n - 16) * 65536 + this.read(16);
    while (this.count < n) {
      if (this.at >= this.data.length) throw new Bz2Error("it's cut short");
      this.held = ((this.held << 8) | this.data[this.at++]) & 0xFFFFFFFF;
      this.count += 8;
    }
    this.count -= n;
    return (this.held >>> this.count) & (2 ** n - 1);
  }
  align() { this.count = 0; }
}

/** What reads one symbol of a Huffman table with these code lengths. */
class Codes {
  constructor(lengths) {
    this.order = [];
    this.first = [];            // for each length: [its first code, how many, where they are in `order`]
    let code = 0;
    for (let n = 1; n <= 20; n++) {
      const from = this.order.length;
      lengths.forEach((l, s) => { if (l === n) this.order.push(s); });
      this.first[n] = [code, this.order.length - from, from];
      code = (code + this.order.length - from) * 2;
    }
  }
  next(bits) {
    let code = 0;
    for (let n = 1; n <= 20; n++) {
      code = code * 2 + bits.read(1);
      const [first, count, from] = this.first[n];
      if (code - first < count) return this.order[from + code - first];
    }
    throw damaged();
  }
}

/** One block's bytes, before the runs written short are written out: where each starts and what follows it. */
function block(bits, most) {
  if (bits.read(1)) throw new Bz2Error("it's packed in a way siboot X can't read");
  const start = bits.read(24), groups = bits.read(16), used = [];
  for (let g = 0; g < 16; g++) {
    if (!((groups >> (15 - g)) & 1)) continue;
    const its = bits.read(16);
    for (let i = 0; i < 16; i++) if ((its >> (15 - i)) & 1) used.push(g * 16 + i);
  }
  const tables = bits.read(3), choices = bits.read(15);
  if (!used.length || tables < 2 || tables > 6 || !choices) throw damaged();
  const order = Array.from({ length: tables }, (_, i) => i), chosen = [];
  for (let i = 0; i < choices; i++) {
    let n = 0;
    while (bits.read(1)) if (++n >= tables) throw damaged();
    order.unshift(order.splice(n, 1)[0]);
    chosen.push(order[0]);
  }
  const symbols = used.length + 2, codes = [];
  for (let t = 0; t < tables; t++) {
    let length = bits.read(5);
    const lengths = [];
    for (let i = 0; i < symbols; i++) {
      while (bits.read(1)) length += bits.read(1) ? -1 : 1;
      if (length < 1 || length > 20) throw damaged();
      lengths.push(length);
    }
    codes.push(new Codes(lengths));
  }
  const next = new Uint32Array(most), counts = new Uint32Array(257), recent = used.slice();
  let size = 0, run = 0, weight = 1;
  for (let i = 0; ; i++) {
    const group = Math.floor(i / 50);
    if (group >= choices) throw damaged();
    const s = codes[chosen[group]].next(bits);
    if (s < 2) { run += weight << s; weight *= 2; if (run > most) throw damaged(); continue; }
    if (run) {
      if (size + run > most) throw damaged();
      next.fill(recent[0], size, size + run);
      counts[recent[0] + 1] += run;
      size += run; run = 0;
    }
    weight = 1;
    if (s === symbols - 1) break;
    const byte = recent.splice(s - 1, 1)[0];
    recent.unshift(byte);
    if (size >= most) throw damaged();
    next[size++] = byte;
    counts[byte + 1]++;
  }
  if (start >= size) throw damaged();
  for (let i = 1; i < 257; i++) counts[i] += counts[i - 1];
  for (let i = 0; i < size; i++) next[counts[next[i] & 0xFF]++] |= i << 8;
  return [next, size, next[start] >>> 8];
}

/** Every stream in `data`, decompressed; an error when it's damaged, or unpacks to more than `most`. */
function decompress(data, limit = 2 ** 30) {
  data = ours(data);
  const out = new Out(limit), bits = new Bits(data);
  do {
    if (bits.read(24) !== 0x425A68) throw new Bz2Error("it isn't bzip2 data");
    const level = bits.read(8) - 48;
    let whole = 0;
    if (level < 1 || level > 9) throw damaged();
    for (;;) {
      const magic = bits.read(48 - 24) * 2 ** 24 + bits.read(24), check = bits.read(32) | 0;
      if (magic === 0x177245385090) { if (check !== whole) throw damaged(); break; }
      if (magic !== 0x314159265359) throw damaged();
      const [next, size, first] = block(bits, level * 100000);
      let at = first, last = -1, same = 0, crc = -1;
      for (let i = 0; i < size; i++) {
        const v = next[at], byte = v & 0xFF;
        at = v >>> 8;
        let count = 1, its = byte;
        if (same === 4) { count = byte; its = last; same = 0; last = -1; } else if (byte === last) same++; else { last = byte; same = 1; }
        out.room(count);
        for (let k = 0; k < count; k++) { out.buf[out.size++] = its; crc = (crc << 8) ^ TABLE[(crc >>> 24) ^ its]; }
      }
      if (~crc !== check) throw damaged();
      whole = ((whole << 1) | (whole >>> 31)) ^ check;
    }
    bits.align();
    while (bits.at < data.length && !data[bits.at]) bits.at++;
  } while (bits.at < data.length);
  return toBuffer(out.buf.subarray(0, out.size));
}

module.exports = { Bz2Error, decompress };
