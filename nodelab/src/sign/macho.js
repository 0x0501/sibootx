'use strict';
// What a Mach-O loads, read and changed before it's signed: the libraries it
// no longer loads, the ones it loads as well (tweaks), the ones it finds
// somewhere else, a run path, and the SDK it says it was built with. Port of
// ashell/sibootx/sign/macho.py (SideInstaller's `MachOEditor`).
//
// Load commands sit between the header and the first section's bytes, and only
// point at offsets elsewhere, never at each other: they are rewritten in
// place, and grow into the padding the linker leaves after them. So a big
// binary needs no more than its first bytes in memory (codesign.readHead), and
// the signer takes those changed ones in place of the archive's.

const codesign = require('./codesign');

const LC_LOAD_DYLIB = 0xC, LC_LOAD_WEAK_DYLIB = 0x80000018, LC_REEXPORT_DYLIB = 0x8000001F;
const LC_LAZY_LOAD_DYLIB = 0x20, LC_LOAD_UPWARD_DYLIB = 0x80000023;
const LOADS = [LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB, LC_LAZY_LOAD_DYLIB, LC_LOAD_UPWARD_DYLIB];
const LC_RPATH = 0x8000001C, LC_BUILD_VERSION = 0x32, LC_VERSION_MIN_IPHONEOS = 0x25;
const ARM64 = 0x0100000C, ARM64E = 2;
const NOWHERE = '/-';       // what a library that only keeps its place is pointed at: nothing is there

/** The commands no longer fit before the first section. */
class NoRoom extends codesign.SignError {}

/** [command, its bytes] of a thin 64-bit Mach-O, from its first bytes; [] when it's none, or its load commands aren't
 *  all there. */
function commands(head) {
  if (head.length < 32 || !codesign.isThin(head)) return [];
  const count = head.readUInt32LE(16), end = 32 + head.readUInt32LE(20), out = [];
  if (end > head.length) return [];
  for (let k = 0, at = 32; k < count; k++) {
    if (at + 8 > end) return [];
    const length = head.readUInt32LE(at + 4);
    if (length < 8 || at + length > end) return [];
    out.push([head.readUInt32LE(at), Buffer.from(head.subarray(at, at + length))]);
    at += length;
  }
  return out;
}

/** The path a dylib or run path command names, at the offset it gives. */
function textOf(command) {
  if (command.length < 12) return null;
  const at = command.readUInt32LE(8);
  if (at < 12 || at >= command.length) return null;
  const end = command.indexOf(0, at);
  const raw = command.subarray(at, end < 0 ? command.length : end), text = raw.toString('utf8');
  return Buffer.from(text, 'utf8').equals(raw) ? text : null;
}

const named = (head, wanted) => commands(head).filter(([cmd]) => wanted.includes(cmd)).map(([, c]) => textOf(c)).filter(p => p !== null);
/** The libraries it loads, in load order. */
const dylibs = head => named(head, LOADS);
const rpaths = head => named(head, [LC_RPATH]);

/** A load command: its number and size, `middle`, then `path` padded to 8. */
function command(cmd, middle, path) {
  const name = Buffer.from(path + '\0', 'utf8'), at = 12 + middle.length;
  const out = Buffer.alloc((at + name.length + 7) & ~7);
  out.writeUInt32LE(cmd, 0); out.writeUInt32LE(out.length, 4); out.writeUInt32LE(at, 8);
  middle.copy(out, 12);
  name.copy(out, at);
  return out;
}

// Its timestamp, current and compatibility version.
const VERSIONS = Buffer.from([2, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0]);
const dylib = (path, cmd = LC_LOAD_DYLIB, versions = VERSIONS) => command(cmd, versions, path);

/** The first bytes `head` of a Mach-O of `length` bytes with its load commands changed: as many bytes, the same ones
 *  when nothing changes.
 *
 *  `remove`: libraries it stops loading. Symbols are bound to libraries by their place in the load order, so taking
 *  out one that others follow, as zsign does, would bind theirs to the wrong library: those at the end, where tweaks
 *  are injected, are taken out, and one further up becomes a weak load of a path that isn't there, which dyld skips,
 *  in its place. `repoint(path)`: another path for a library, or null. `rpath`: a run path it has from now on. `add`:
 *  libraries it loads as well, last, so none already there changes place. `sdk`: raised to this number when lower.
 *
 *  dyld refuses a binary that names a library twice ("duplicate linked dylib", for one built with a recent SDK), so
 *  where two would become the same path, the second is written another way: `/./-`, `@rpath/./X`. */
function changed(head, length, name = 'It', { remove = [], repoint = null, rpath = null, add = [], sdk = null } = {}) {
  const mach = new codesign.Thin(head, length), listed = commands(head);
  const gone = new Set(), paths = new Map(), after = new Map();
  const loads = listed.map(([cmd], i) => (LOADS.includes(cmd) ? i : -1)).filter(i => i >= 0);
  const removed = new Set(remove);
  for (const i of [...loads].reverse()) {
    if (!removed.has(textOf(listed[i][1]))) break;
    gone.add(i);
  }
  for (const i of loads) if (!gone.has(i)) paths.set(i, textOf(listed[i][1]));
  for (const [i, path] of paths) {
    if (path !== null) after.set(i, removed.has(path) ? NOWHERE : (repoint && repoint(path)) || path);
  }
  const taken = new Set([...paths].filter(([i, path]) => path !== null && after.get(i) === path).map(([, path]) => path));
  const out = [];
  listed.forEach(([cmd, c], i) => {
    if (gone.has(i)) return;
    if (after.has(i) && after.get(i) !== paths.get(i)) {
      let path = after.get(i);
      while (taken.has(path)) path = path.replace('/', () => '/./');
      taken.add(path);
      c = removed.has(paths.get(i)) ? dylib(path, LC_LOAD_WEAK_DYLIB) : dylib(path, cmd, c.subarray(12, 24));
    } else if (sdk && (cmd === LC_BUILD_VERSION || cmd === LC_VERSION_MIN_IPHONEOS)) {
      const at = cmd === LC_BUILD_VERSION ? 16 : 12;    // after the platform and minimum; after the minimum
      if (c.length >= at + 4 && c.readUInt32LE(at) < sdk * 65536) c.writeUInt32LE(sdk * 65536, at);
    }
    out.push(c);
  });
  if (rpath && !rpaths(head).includes(rpath)) out.push(command(LC_RPATH, Buffer.alloc(0), rpath));
  for (const path of new Set(add)) if (!taken.has(path)) out.push(dylib(path));
  const body = Buffer.concat(out), old = 32 + mach.sizeofcmds, end = 32 + body.length;
  if (end > old && (mach.firstSection === null || end > Math.min(mach.firstSection, head.length) || head.subarray(old, end).some(b => b))) {
    throw new NoRoom(`${name} has no room left for another library to load.`);
  }
  const made = Buffer.from(head);
  if (old > end) made.fill(0, end, old);
  body.copy(made, 32);
  made.writeUInt32LE(out.length, 16); made.writeUInt32LE(body.length, 20);
  return made;
}

/** [cpu, subtype, offset, size] of a fat Mach-O; [] for anything else, and for one whose slices don't lie inside it. */
function slices(data) {
  const magic = data.length < 8 ? 0 : data.readUInt32BE(0);
  if (magic !== 0xCAFEBABE && magic !== 0xCAFEBABF) return [];
  const wide = magic === 0xCAFEBABF, count = data.readUInt32BE(4), step = wide ? 32 : 20;
  if (count < 1 || count > 16 || data.length < 8 + count * step) return [];
  const out = [];
  for (let i = 0; i < count; i++) {
    const b = 8 + i * step;
    out.push([data.readUInt32BE(b), data.readUInt32BE(b + 4), wide ? Number(data.readBigUInt64BE(b + 8)) : data.readUInt32BE(b + 8),
      wide ? Number(data.readBigUInt64BE(b + 16)) : data.readUInt32BE(b + 12)]);
  }
  return out.every(([, , at, size]) => at + size <= data.length) ? out : [];
}

/** A whole Mach-O, thin or fat, with every 64-bit slice's load commands changed as `changed` does. */
function changedFile(data, name = 'It', changes = {}) {
  if (codesign.isThin(data)) {
    const head = codesign.headOf(data);
    return Buffer.concat([changed(head, data.length, name, changes), data.subarray(head.length)]);
  }
  const out = Buffer.from(data);
  for (const [, , at, size] of slices(data)) {
    const piece = data.subarray(at, at + size);
    if (codesign.isThin(piece)) changed(codesign.headOf(piece), size, name, changes).copy(out, at);
  }
  return out;
}

const isArm64 = (cpu, subtype) => cpu === ARM64 && (subtype & 0xFFFFFF) !== ARM64E;

/** A library cut down to its arm64 slice, the one an app's process loads. The others only add size, and an arm64e
 *  slice of the old ABI makes iOS 26 refuse the whole file ("does not match fat header"). null when it has none:
 *  arm64e alone, 32-bit, or no Mach-O. */
function arm64(data) {
  if (codesign.isThin(data) && data.length >= 12) return isArm64(data.readUInt32LE(4), data.readUInt32LE(8)) ? data : null;
  const one = slices(data).find(([cpu, sub]) => isArm64(cpu, sub));
  return one ? data.subarray(one[2], one[2] + one[3]) : null;
}

module.exports = { NoRoom, NOWHERE, LOADS, LC_RPATH, LC_BUILD_VERSION, ARM64, LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, commands, dylibs, rpaths, command, dylib, changed, slices,
  changedFile, arm64 };
