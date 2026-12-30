'use strict';
// A tweak's .deb, read for the files in it: an `ar` archive of
// `debian-binary`, `control.tar.*` and `data.tar.*`, of which only `data.tar`
// matters here. What built it decides how that's compressed: Theos and
// dpkg-deb have made gzip, xz, lzma, bzip2 and zstd ones over the years. Port
// of ashell/sibootx/deb.py.
//
// Only regular files are taken. A package's links point at the jailbreak's
// own paths (/var/jb/…), which mean nothing inside an app.

const zlib = require('zlib');
const bz2 = require('./bz2');
const lzma = require('./lzma');
const zstd = require('./zstd');

const MAGIC = Buffer.from('!<arch>\n');
const MOST = 2 ** 30;       // a broken or hostile package may not fill the memory

class DebError extends Error {}

/** [name, bytes] of an `ar` archive. GNU names end in `/`; BSD ones longer than 16 bytes are `#1/<length>`, with the
 *  name ahead of the data. */
function members(data) {
  if (!data.subarray(0, 8).equals(MAGIC)) throw new DebError("it isn't a .deb (no ar archive inside)");
  const out = [];
  for (let at = 8; at + 60 <= data.length;) {
    const header = data.subarray(at, at + 60), size = /^\s*(\d+)\s*$/.exec(header.toString('latin1', 48, 58));
    if (header[58] !== 0x60 || header[59] !== 10 || !size) throw new DebError('its archive is damaged');
    const start = at + 60, end = start + Number(size[1]);
    if (end > data.length) throw new DebError("it's cut short");
    let name = header.toString('latin1', 0, 16).trim(), body = data.subarray(start, end);
    const long = /^#1\/(\d+)$/.exec(name);
    if (long) {
      const length = Math.min(Number(long[1]), body.length);
      name = body.toString('latin1', 0, length).replace(/\0+$/, '');
      body = body.subarray(length);
    }
    out.push([name.replace(/\/+$/, ''), body]);
    at = end + (end - start) % 2;       // each starts on an even offset
  }
  return out;
}

function gunzip(data) {
  try { return zlib.gunzipSync(data, { maxOutputLength: MOST }); } catch (e) {
    if (e.code === 'ERR_BUFFER_TOO_LARGE') throw new DebError('it unpacks to more than 1 GB');
    if (e.code === 'Z_BUF_ERROR') throw new DebError("it's cut short");
    throw e;
  }
}

/** `data` decompressed as its member's name says. */
function decompress(name, data) {
  const kind = name.slice(name.lastIndexOf('.') + 1);
  const how = { tar: () => data, gz: () => gunzip(data), xz: () => lzma.decompress(data, MOST), lzma: () => lzma.decompress(data, MOST),
    bz2: () => bz2.decompress(data, MOST), zst: () => zstd.decompress(data, MOST) }[kind];
  if (!how) throw new DebError(`its data is compressed as .${kind}, which siboot X can't read`);
  try { return how(); } catch (e) {
    if (e instanceof DebError) throw e;
    throw new DebError(`its data couldn't be decompressed (${e.message})`);
  }
}

/** [path, bytes] of a tar's regular files. */
function tar(data) {
  const out = [], damaged = why => new DebError(`its file list is damaged (${why})`);
  const field = (h, from, to) => { const end = h.indexOf(0, from); return h.toString('utf8', from, end < 0 || end > to ? to : end); };
  const number = (h, from, to) => {
    if (h[from] & 0x80) { let n = h[from] & 0x7F; for (let i = from + 1; i < to; i++) n = n * 256 + h[i]; return n; }
    const t = h.toString('latin1', from, to).replace(/\0.*$/s, '').trim();
    if (!/^[0-7]*$/.test(t)) throw damaged('a number in it');
    return t ? parseInt(t, 8) : 0;
  };
  let named = null, sized = null;
  for (let at = 0; at < data.length;) {
    const h = data.subarray(at, at + 512);
    if (h.length < 512) throw damaged("it's cut short");
    if (!h.some(b => b)) break;
    let sum = 256;
    for (let i = 0; i < 512; i++) if (i < 148 || i > 155) sum += h[i];
    if (number(h, 148, 156) !== sum) throw damaged('a checksum');
    const kind = String.fromCharCode(h[156] || 48), size = 'LKxg'.includes(kind) || sized === null ? number(h, 124, 136) : sized;
    const body = data.subarray(at + 512, at + 512 + size);
    if (body.length < size) throw damaged("it's cut short");
    at += 512 + Math.ceil(size / 512) * 512;
    if (kind === 'L') { named = field(body, 0, body.length); continue; }        // GNU's, for a long name
    if (kind === 'x') {
      // "<length> <key>=<value>\n", again and again
      for (let p = 0; p < body.length;) {
        const space = body.indexOf(32, p), length = Number(body.toString('latin1', p, space));
        if (space < 0 || !(length > space - p)) break;
        const [, key, value] = /^([^=]*)=([\s\S]*)\n$/.exec(body.toString('utf8', space + 1, p + length)) || [];
        if (key === 'path') named = value;
        if (key === 'size') sized = Number(value);
        p += length;
      }
      continue;
    }
    if (kind === 'K' || kind === 'g') continue;
    const prefix = h.toString('latin1', 257, 262) === 'ustar' && h[262] === 0 ? field(h, 345, 500) : '';
    const name = named !== null ? named : (prefix ? prefix + '/' : '') + field(h, 0, 100);
    named = sized = null;
    if ('07'.includes(kind) && !name.endsWith('/')) out.push([name, body]);
  }
  return out;
}

/** {path: bytes} (a Map) of the regular files a .deb installs, the path without its leading `./` or `/`. Left out:
 *  links, a path that climbs out with `..`, and the `._` files of a package made on a Mac, which a signed app mustn't
 *  have. */
function files(data) {
  const found = members(data).find(([n]) => n.startsWith('data.tar'));
  if (!found) throw new DebError("it has no data.tar, so it isn't a package of files");
  const out = new Map();
  for (const [name, body] of tar(decompress(...found))) {
    const parts = name.split('/').filter(p => p && p !== '.');
    if (!parts.length || parts.includes('..') || parts[parts.length - 1].startsWith('._')) continue;
    out.set(parts.join('/'), body);
  }
  return out;
}

module.exports = { MAGIC, DebError, members, decompress, tar, files };
