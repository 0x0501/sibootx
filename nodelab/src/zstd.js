'use strict';
// A zstd decoder (RFC 8878), for the tweaks packed that way (deb.js): Node.js
// Lab's Node has none. No dictionaries, and the checksum at a frame's end
// isn't checked. Port of ashell/sibootx/zstd.py.

const { Bytes, from: ours, toBuffer } = require('./bytes');

const MAGIC = 0xFD2FB528;
const BLOCK = 1 << 17;      // the most one block unpacks to

class ZstdError extends Error {}

// Extra bits and first value of each literal length and match length code.
const range = (a, b, f) => Array.from({ length: b - a }, (_, i) => f(a + i));
const LL = range(0, 16, n => [0, n]).concat([[1, 16], [1, 18], [1, 20], [1, 22], [2, 24], [2, 28], [3, 32], [3, 40], [4, 48]],
  range(6, 17, n => [n, 2 ** n]));
const ML = range(0, 32, n => [0, n + 3]).concat([[1, 35], [1, 37], [1, 39], [1, 41], [2, 43], [2, 47], [3, 51], [3, 59], [4, 67], [4, 83],
  [5, 99]], range(7, 17, n => [n, 2 ** n + 3]));

const bitLength = n => 32 - Math.clz32(n);

/** The `n` bits (31 at most) from bit `at` of `data` on, the lowest first; bits outside it are zeros. */
function bitsAt(data, at, n) {
  if (!n) return 0;
  const first = at >> 3, shift = at & 7;
  if (first >= 0 && shift + n <= 32 && first + 4 <= data.length) {
    const v = (data[first] | data[first + 1] << 8 | data[first + 2] << 16 | data[first + 3] << 24) >>> shift;
    return n === 32 ? v >>> 0 : v & (2 ** n - 1);
  }
  let v = 0;
  for (let k = 4; k >= 0; k--) v = v * 256 + (data[first + k] || 0);
  return Math.floor(v / 2 ** shift) % 2 ** n;
}

/** How many bits `data` holds before the padding its last byte's highest set bit ends. */
function whole(data, what) {
  if (!data.length || !data[data.length - 1]) throw new ZstdError(what + ' has no end');
  return data.length * 8 - 9 + bitLength(data[data.length - 1]);
}

/** Bits read from the end of `data` to its start. Past the start they are zeros (and `left` is below 0). */
class Backward {
  constructor(data) { this.data = data; this.left = whole(data, 'a bit stream'); }
  read(n) { this.left -= n; return n ? bitsAt(this.data, this.left, n) : 0; }
}

/** An FSE table's description at `at`: [its accuracy, each symbol's count, where it ends]. */
function counts(data, at, most) {
  const base = at * 8;
  const accuracy = bitsAt(data, base, 4) + 5;
  if (accuracy > most) throw new ZstdError('a table is bigger than it may be');
  let used = 4, left = 2 ** accuracy;
  const out = [];
  while (left > 0) {
    const bits = bitLength(left + 1), low = 2 ** (bits - 1) - 1, spare = 2 ** bits - 2 - left;
    let value = bitsAt(data, base + used, bits);
    used += bits;
    if ((value & low) < spare) { used -= 1; value &= low; } else if (value > low) value -= spare;
    out.push(value - 1);
    left -= Math.abs(value - 1);
    while (value === 1) {       // how many zeros follow, 3 at a time
      const more = bitsAt(data, base + used, 2);
      used += 2;
      for (let i = 0; i < more; i++) out.push(0);
      if (more !== 3) break;
    }
    if (out.length > 256) throw new ZstdError('a table names too many symbols');
  }
  const end = at + ((used + 7) >> 3);
  if (left || end > data.length) throw new ZstdError('a table is damaged');
  return [accuracy, out, end];
}

/** [accuracy, each state's symbol, the bits to read, what to add to them for the next state]. */
function table(accuracy, its) {
  const size = 2 ** accuracy, symbols = new Array(size).fill(0), seen = its.slice();
  let high = size;
  its.forEach((n, s) => { if (n === -1) { symbols[--high] = s; seen[s] = 1; } });
  let at = 0;
  const step = (size >> 1) + (size >> 3) + 3;
  its.forEach((n, s) => {
    for (let i = 0; i < n; i++) {
      symbols[at] = s;
      do at = (at + step) % size; while (at >= high);
    }
  });
  const bits = [], base = [];
  for (const s of symbols) {
    const n = seen[s]++, b = accuracy + 1 - bitLength(n);
    bits.push(b);
    base.push(n * 2 ** b - size);
  }
  return [accuracy, symbols, bits, base];
}

const rep = (v, n) => new Array(n).fill(v);
const DEFAULT = [
  table(6, [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1].concat(rep(-1, 4))),
  table(5, rep(1, 6).concat(rep(2, 3), rep(1, 15), rep(-1, 5))),
  table(6, [1, 4, 3].concat(rep(2, 6), rep(1, 37), rep(-1, 7))),
];
const MOST = [9, 8, 9];     // the accuracy each may have: literal lengths, offsets, match lengths

/** A Huffman tree's description at `at`: [each symbol's weight, where it ends]. */
function weightsAt(data, at) {
  const n = data[at++];
  if (n >= 128) {
    const count = n - 127;
    return [range(0, count, i => (i % 2 ? data[at + (i >> 1)] & 15 : data[at + (i >> 1)] >> 4)), at + ((count + 1) >> 1)];
  }
  const [accuracy, its, start] = counts(data, at, 6);
  const [, symbols, bits, base] = table(accuracy, its);
  const stream = new Backward(data.subarray(start, at + n));
  const states = [stream.read(accuracy), stream.read(accuracy)], out = [];
  for (let turn = 0; ; turn ^= 1) {
    const s = states[turn];
    out.push(symbols[s]);
    states[turn] = base[s] + stream.read(bits[s]);
    if (stream.left < 0) { out.push(symbols[states[turn ^ 1]]); return [out, at + n]; }
    if (out.length > 255) throw new ZstdError('a Huffman tree is damaged');
  }
}

/** [the longest code's bits, the symbol and its bits by the next that many]. */
function huffman(weights) {
  const total = weights.reduce((n, w) => n + (w ? 2 ** (w - 1) : 0), 0);
  if (!total) throw new ZstdError('a Huffman tree is empty');
  const longest = bitLength(total), rest = 2 ** longest - total;
  if ((rest & (rest - 1)) || longest > 11) throw new ZstdError('a Huffman tree is damaged');
  weights = weights.concat([bitLength(rest)]);
  const symbols = [], bits = [];
  for (let w = 1; w <= longest; w++) {
    weights.forEach((its, s) => {
      if (its === w) for (let i = 0; i < 2 ** (w - 1); i++) { symbols.push(s); bits.push(longest + 1 - w); }
    });
  }
  return [longest, symbols, bits];
}

/** `size` literals of one Huffman stream, into `out` at `at`. */
function literalsOf(data, [longest, symbols, bits], out, at, size) {
  let left = whole(data, 'a literal stream');
  for (let i = 0; i < size; i++) {
    if (left <= 0) throw new ZstdError('a literal stream is cut short');
    const code = bitsAt(data, left - longest, longest);
    out[at + i] = symbols[code];
    left -= bits[code];
  }
  if (left) throw new ZstdError('a literal stream has bytes left');
}

/** What has been unpacked, in one buffer that grows. */
class Out {
  constructor(most) { this.most = most; this.buf = new Bytes(1 << 16); this.size = 0; }
  room(n) {
    if (this.size + n > this.most) throw new ZstdError('it unpacks to more than it may');
    if (this.size + n > this.buf.length) {
      const bigger = new Bytes(Math.max(this.buf.length * 2, this.size + n));
      bigger.set(this.buf.subarray(0, this.size));
      this.buf = bigger;
    }
  }
  add(data) { this.room(data.length); this.buf.set(data, this.size); this.size += data.length; }
  fill(byte, n) { this.room(n); this.buf.fill(byte, this.size, this.size + n); this.size += n; }
  /** `n` bytes from `offset` back, which may reach into what is being written. */
  copy(offset, n) {
    this.room(n);
    const { buf } = this;
    let to = this.size;
    if (offset >= n) buf.copyWithin(to, to - offset, to - offset + n);
    else for (const end = to + n; to < end; to++) buf[to] = buf[to - offset];
    this.size += n;
  }
}

class Frame {
  constructor(out) {
    this.out = out; this.start = out.size; this.huffman = null; this.tables = [null, null, null]; this.offsets = [1, 4, 8];
  }

  block(data) {
    const [literals, from] = this.literals(data);
    let at = from;
    if (at >= data.length) throw new ZstdError('a block is cut short');
    let n = data[at++];
    if (n === 255) { n = data.readUInt16LE(at) + 0x7F00; at += 2; } else if (n >= 128) n = ((n - 128) << 8) + data.readUInt8(at++);
    if (!n) { this.out.add(literals); return; }
    at = this.readTables(data, at);
    this.sequences(new Backward(data.subarray(at)), n, literals);
  }

  literals(data) {
    const kind = data[0] & 3, form = (data[0] >> 2) & 3;
    if (kind < 2) {
      const [size, at] = form === 1 ? [data.readUInt16LE(0) >> 4, 2] : form === 3 ? [data.readUIntLE(0, 3) >> 4, 3] : [data[0] >> 3, 1];
      if (size > BLOCK) throw new ZstdError('a block is bigger than it may be');
      return kind === 0 ? [data.subarray(at, at + size), at + size] : [new Bytes(size).fill(data.readUInt8(at)), at + 1];
    }
    const [width, head] = [[10, 3], [10, 3], [14, 4], [18, 5]][form];
    data.readUInt8(head - 1);
    const size = bitsAt(data, 4, width), packed = bitsAt(data, 4 + width, width), end = head + packed;
    if (end > data.length || size > BLOCK) throw new ZstdError("a block's literals run past it");
    let at = head;
    if (kind === 2) { const [weights, after] = weightsAt(data, at); this.huffman = huffman(weights); at = after; }
    if (!this.huffman) throw new ZstdError('a block repeats a tree no other had');
    const out = new Bytes(size);
    if (form === 0) { literalsOf(data.subarray(at, end), this.huffman, out, 0, size); return [out, end]; }
    const each = (size + 3) >> 2, ends = [0, 2, 4].map(i => data.readUInt16LE(at + i));
    at += 6;
    if (size < 3 * each) throw new ZstdError('a literal stream is cut short');
    ends.forEach((n, i) => { literalsOf(data.subarray(at, Math.min(at + n, end)), this.huffman, out, i * each, each); at += n; });
    literalsOf(data.subarray(at, end), this.huffman, out, 3 * each, size - 3 * each);
    return [out, end];
  }

  readTables(data, at) {
    const modes = data.readUInt8(at++);
    for (let i = 0; i < 3; i++) {
      const mode = (modes >> (6 - 2 * i)) & 3;
      if (mode === 0) this.tables[i] = DEFAULT[i];
      else if (mode === 1) this.tables[i] = [0, [data.readUInt8(at++)], [0], [0]];
      else if (mode === 2) { const [accuracy, its, end] = counts(data, at, MOST[i]); this.tables[i] = table(accuracy, its); at = end; }
      else if (!this.tables[i]) throw new ZstdError('a block repeats a table no other had');
    }
    return at;
  }

  sequences(bits, count, literals) {
    const [[la, ls_, lb, ln], [oa, os_, ob, on], [ma, ms_, mb, mn]] = this.tables, { out } = this;
    const limit = out.size + BLOCK;
    let [r1, r2, r3] = this.offsets, used = 0;
    let l = bits.read(la), o = bits.read(oa), m = bits.read(ma);
    for (let left = count - 1; left >= 0; left--) {
      const oc = os_[o], mc = ML[ms_[m]], lc = LL[ls_[l]];
      if (oc > 31 || !mc || !lc) throw new ZstdError('a block names a code there is none of');
      let offset = 2 ** oc + bits.read(oc);
      const match = mc[1] + bits.read(mc[0]), plain = lc[1] + bits.read(lc[0]);
      if (left) {
        l = ln[l] + bits.read(lb[l]);
        m = mn[m] + bits.read(mb[m]);
        o = on[o] + bits.read(ob[o]);
      }
      if (offset > 3) { offset -= 3; r3 = r2; r2 = r1; r1 = offset; } else {
        if (!plain) offset += 1;
        if (offset === 2) { offset = r2; r2 = r1; r1 = offset; } else if (offset > 2) {
          offset = offset === 3 ? r3 : r1 - 1;
          r3 = r2; r2 = r1; r1 = offset;
        } else offset = r1;
      }
      if (plain) { out.add(literals.subarray(used, used + plain)); used += plain; }
      if (offset < 1 || out.size - offset < this.start || out.size + match > limit) throw new ZstdError('a match is outside the data');
      out.copy(offset, match);
    }
    if (bits.left || used > literals.length) throw new ZstdError("a block's sequences don't end where it does");
    this.offsets = [r1, r2, r3];
    out.add(literals.subarray(used));
  }
}

/** Every frame in `data`, decompressed; ZstdError when it's damaged, or unpacks to more than `most` bytes. */
function decompress(data, most = 2 ** 30) {
  const out = new Out(most);
  data = ours(data);
  let at = 0;
  try {
    while (at < data.length) {
      const magic = data.readUInt32LE(at);
      if ((magic & 0xFFFFFFF0) >>> 0 === 0x184D2A50) { at += 8 + data.readUInt32LE(at + 4); continue; }     // a frame to skip
      if (magic !== MAGIC) throw new ZstdError("it isn't zstd data");
      const flags = data.readUInt8(at + 4), single = flags & 0x20;
      at += single ? 5 : 6;
      const named = [0, 1, 2, 4][flags & 3];
      if (data.subarray(at, at + named).some(b => b)) throw new ZstdError('it needs a dictionary');
      at += named + [single ? 1 : 0, 2, 4, 8][flags >> 6];
      const frame = new Frame(out);
      for (let last = 0; !last;) {
        const header = data.readUIntLE(at, 3), kind = (header >> 1) & 3, size = header >> 3;
        at += 3;
        last = header & 1;
        if (kind === 3 || at + (kind === 1 ? 1 : size) > data.length) throw new ZstdError("it's cut short");
        if (kind === 1) out.fill(data[at], size);
        else if (kind === 0) out.add(data.subarray(at, at + size));
        else frame.block(data.subarray(at, at + size));
        at += kind === 1 ? 1 : size;
      }
      if (flags & 4) at += 4;
    }
  } catch (e) {
    if (e instanceof RangeError) throw new ZstdError("it's damaged");
    throw e;
  }
  return toBuffer(out.buf.subarray(0, out.size));
}

module.exports = { ZstdError, Out, decompress, bitLength };
