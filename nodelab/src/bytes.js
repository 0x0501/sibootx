'use strict';
// Bytes the decompressors (zstd.js, lzma.js, bz2.js) read and write one by
// one. In Node.js Lab's sandbox a Buffer is the app's own seen through a
// proxy, which makes each byte many times slower: these are the sandbox's.

const short = () => new RangeError('past the end');

class Bytes extends Uint8Array {
  /** A little-endian number of `n` bytes, 6 at most. */
  readUIntLE(at, n) {
    if (at < 0 || at + n > this.length) throw short();
    let v = 0;
    for (let k = n - 1; k >= 0; k--) v = v * 256 + this[at + k];
    return v;
  }
  readUIntBE(at, n) {
    if (at < 0 || at + n > this.length) throw short();
    let v = 0;
    for (let k = 0; k < n; k++) v = v * 256 + this[at + k];
    return v;
  }
  readUInt8(at) { return this.readUIntLE(at, 1); }
  readUInt16LE(at) { return this.readUIntLE(at, 2); }
  readUInt16BE(at) { return this.readUIntBE(at, 2); }
  readUInt32LE(at) { return this.readUIntLE(at, 4); }
  readUInt32BE(at) { return this.readUIntBE(at, 4); }
}

const PIECE = 1 << 15;

/** A Buffer's bytes. They cross as text, a piece at a time: one call for each, not one for each byte. */
function from(buffer) {
  const out = new Bytes(buffer.length);
  for (let at = 0; at < out.length; at += PIECE) {
    const text = buffer.toString('latin1', at, Math.min(at + PIECE, out.length));
    for (let i = 0; i < text.length; i++) out[at + i] = text.charCodeAt(i);
  }
  return out;
}

/** `bytes` as a Buffer. */
function toBuffer(bytes) {
  const out = Buffer.alloc(bytes.length);
  for (let at = 0; at < bytes.length; at += PIECE) out.write(String.fromCharCode.apply(null, bytes.subarray(at, at + PIECE)), at, 'latin1');
  return out;
}

module.exports = { Bytes, from, toBuffer };
