'use strict';
// Customize: load commands changed before signing, tweaks from every kind of
// file, what an app is changed to, and where the choices are kept (as
// ashell/tests/test_customize.py). test/vectors/deb.json: packages Python's
// tarfile, lzma and bz2 made.
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const zlib = require('zlib');
const h = require('./helpers');

const app = require('../src/app');
const catalog = require('../src/catalog');
const customize = require('../src/customize');
const deb = require('../src/deb');
const plist = require('../src/plist');
const state = require('../src/state');
const tweaks = require('../src/tweaks');
const web = require('../src/web');
const zstd = require('../src/zstd');
const bundle = require('../src/sign/bundle');
const codesign = require('../src/sign/codesign');
const macho = require('../src/sign/macho');

const SYSTEM = '/usr/lib/libSystem.B.dylib';
const VECTORS = JSON.parse(fs.readFileSync(path.join(__dirname, 'vectors', 'deb.json'), 'utf8'));
const u32 = (...v) => { const b = Buffer.alloc(v.length * 4); v.forEach((x, i) => b.writeUInt32LE(x >>> 0, i * 4)); return b; };

/** A load command naming `p`: `extra` words between its size and the path. */
function named(cmd, extra, p) {
  const at = 12 + extra.length * 4, text = Buffer.from(p + '\0'), size = Math.ceil((at + text.length) / 8) * 8;
  return Buffer.concat([u32(cmd, size, at, ...extra), text, Buffer.alloc(size - at - text.length)]);
}

/** A thin arm64 Mach-O that loads `loads`, its first section at `room`. */
function binary(loads = [SYSTEM], { rpaths = [], sdk = 0x120000, sub = 0, room = 0x4000 } = {}) {
  const m = h.macho(0x8000), at = 32 + m.readUInt32LE(20);
  const extra = Buffer.concat([...loads.map(p => named(macho.LC_LOAD_DYLIB, [2, 0x10000, 0x10000], p)),
    ...rpaths.map(p => named(macho.LC_RPATH, [], p)), u32(macho.LC_BUILD_VERSION, 24, 2, 0x110000, sdk, 0)]);
  m.fill(0, at, 0x4000);
  extra.copy(m, at);
  u32(macho.ARM64, sub).copy(m, 4);
  u32(2 + loads.length + rpaths.length + 1, at - 32 + extra.length).copy(m, 16);
  m.writeUInt32LE(room, 104 + 48);
  return m;
}

/** One arm64 slice in a fat file. */
function fat(m) {
  const head = Buffer.alloc(0x4000);
  [0xCAFEBABE, 1, 0x0100000C, 0, 0x4000, m.length, 14].forEach((v, i) => head.writeUInt32BE(v, i * 4));
  return Buffer.concat([head, m]);
}

const sdkOf = data => { for (const [cmd, c] of macho.commands(data)) if (cmd === macho.LC_BUILD_VERSION) return c.readUInt32LE(16) >>> 16; return null; };

const archive = members => Buffer.concat([deb.MAGIC, ...members.flatMap(([n, d]) => [Buffer.from(
  n.padEnd(16) + '0'.padEnd(12) + '0'.padEnd(6) + '0'.padEnd(6) + '100644'.padEnd(8) + String(d.length).padEnd(10) + '`\n'), d, Buffer.alloc(d.length % 2, 10)])]);

function tar(files) {
  const out = [];
  for (const [name, data] of Object.entries(files)) {
    const b = Buffer.alloc(512);
    b.write('./' + name); b.write('0000644\0', 100); b.write(data.length.toString(8).padStart(11, '0') + '\0', 124); b.write('        ', 148);
    b.write('0', 156); b.write('ustar\0' + '00', 257);
    b.write([...b].reduce((a, x) => a + x, 0).toString(8).padStart(6, '0') + '\0 ', 148);
    out.push(b, data, Buffer.alloc((512 - data.length % 512) % 512));
  }
  return Buffer.concat([...out, Buffer.alloc(1024)]);
}
const packed = files => archive([['debian-binary', Buffer.from('2.0\n')], ['data.tar.gz', zlib.gzipSync(tar(files))]]);

const png = side => { const s = Buffer.alloc(8); s.writeUInt32BE(side, 0); s.writeUInt32BE(side, 4);
  return Buffer.concat([customize.PNG, Buffer.from('\0\0\0\rIHDR'), s, Buffer.from([8, 6, 0, 0, 0])]); };
const PICTURES = Object.fromEntries(customize.ICONS.map(([, side]) => [side, png(side).toString('base64')]));
const APP = 'Payload/A.app/';

/** The files of an app with a framework, an extension and a translation. */
function appFiles({ executable = null, info = {}, more = [] } = {}) {
  const xml = v => plist.dumps(v);
  return [[APP + 'Info.plist', xml({ CFBundleIdentifier: 'com.a', CFBundleExecutable: 'A', CFBundleName: 'Ay', CFBundleShortVersionString: '1.0',
    MinimumOSVersion: '17.0', ...info }), 0o644],
  [APP + 'A', executable || binary(['@rpath/F.framework/F', '@rpath/Old.dylib', SYSTEM]), 0o755],
  [APP + 'Frameworks/F.framework/Info.plist', xml({ CFBundleIdentifier: 'f', CFBundleExecutable: 'F' }), 0o644],
  [APP + 'Frameworks/F.framework/F', binary(), 0o755],
  [APP + 'Frameworks/Old.dylib', binary(), 0o755],
  [APP + 'PlugIns/E.appex/Info.plist', xml({ CFBundleIdentifier: 'com.a.ext', CFBundleExecutable: 'E', NSExtension: {
    NSExtensionFileProviderDocumentGroup: 'group.com.a', NSExtensionAttributes: { WKAppBundleIdentifier: 'com.a.watch' } } }), 0o644],
  [APP + 'PlugIns/E.appex/E', binary(), 0o755], ...more];
}

test('load commands are read', () => {
  const m = binary(['@rpath/A.dylib', SYSTEM], { rpaths: ['@executable_path/Frameworks'] });
  assert.deepStrictEqual([macho.dylibs(m), macho.rpaths(m)], [['@rpath/A.dylib', SYSTEM], ['@executable_path/Frameworks']]);
  for (const cut of [0, 8, 31, 200]) assert.deepStrictEqual(macho.dylibs(m.subarray(0, cut)), []);
});

test('a library is added last, and taken out again', () => {
  const m = binary(['@rpath/A.dylib', SYSTEM]), head = codesign.headOf(m);
  const change = { rpath: '@executable_path/Frameworks', add: ['@rpath/T.dylib'] };
  const more = macho.changed(head, m.length, 'A', change);
  assert.strictEqual(more.length, head.length);
  assert.deepStrictEqual([macho.dylibs(more), macho.rpaths(more)], [['@rpath/A.dylib', SYSTEM, '@rpath/T.dylib'], ['@executable_path/Frameworks']]);
  assert.ok(macho.changed(more, m.length, 'A', change).equals(more), 'the same again changes nothing');
  assert.deepStrictEqual(macho.dylibs(macho.changed(more, m.length, 'A', { remove: ['@rpath/T.dylib'] })), ['@rpath/A.dylib', SYSTEM]);
});

test('one taken from the middle keeps its place in the load order', () => {
  const m = binary(['@rpath/One.dylib', '@rpath/A.dylib', '@rpath/Two.dylib', SYSTEM]);
  const out = macho.changedFile(m, 'A', { remove: ['@rpath/One.dylib', '@rpath/Two.dylib', '@rpath/NotThere.dylib'] });
  assert.deepStrictEqual(macho.dylibs(out), ['/-', '@rpath/A.dylib', '/./-', SYSTEM]);
  assert.strictEqual([...macho.commands(out)].filter(([cmd]) => cmd === macho.LC_LOAD_WEAK_DYLIB).length, 2);
  assert.strictEqual(out.length, m.length);
  assert.deepStrictEqual(macho.dylibs(macho.changedFile(out, 'A', { remove: ['@rpath/A.dylib'] })), ['/-', '/././-', '/./-', SYSTEM]);
});

test('two that become one are written apart; the SDK only goes up', () => {
  const m = binary(['/usr/lib/libsubstrate.dylib', '/usr/lib/libhooker.dylib', SYSTEM]);
  const out = macho.changedFile(m, 'A', { repoint: p => (p !== SYSTEM ? tweaks.SUBSTRATE : null) });
  assert.deepStrictEqual(macho.dylibs(out), [tweaks.SUBSTRATE, '@rpath/./CydiaSubstrate.framework/CydiaSubstrate', SYSTEM]);
  assert.strictEqual(sdkOf(macho.changedFile(binary(), 'A', { sdk: 26 })), 26);
  assert.strictEqual(sdkOf(macho.changedFile(binary([SYSTEM], { sdk: 0x1B0000 }), 'A', { sdk: 26 })), 27);
});

test('commands never grow into the first section, or over what is something already', () => {
  const end = 32 + binary().readUInt32LE(20), add = { add: ['@rpath/T.dylib'] };
  assert.throws(() => macho.changedFile(binary([SYSTEM], { room: end + 16 }), 'A', add), e => e instanceof macho.NoRoom && /A has no room left/.test(e.message));
  const used = binary();
  used[end + 3] = 1;
  assert.throws(() => macho.changedFile(used, 'A', add), macho.NoRoom);
});

test('every slice is changed, and the one an app loads is kept', () => {
  const m = binary();
  assert.deepStrictEqual(macho.dylibs(macho.changedFile(fat(m), 'A', { add: ['@rpath/T.dylib'] }).subarray(0x4000)), [SYSTEM, '@rpath/T.dylib']);
  assert.ok(macho.arm64(m).equals(m));
  assert.ok(macho.arm64(fat(m)).equals(m));
  assert.strictEqual(macho.arm64(binary([SYSTEM], { sub: 0x80000002 })), null, 'arm64e');
  assert.strictEqual(macho.arm64(Buffer.from('not a Mach-O at all')), null);
  const cut = fat(m);
  cut.writeUInt32BE(1 << 30, 20);
  assert.strictEqual(macho.arm64(cut), null);
});

test('a .deb of every compression is read', () => {
  const want = [['Library/MobileSubstrate/DynamicLibraries/T.dylib', Buffer.from('dylib'.repeat(3000))], ['usr/share/x', Buffer.alloc(0)]];
  for (const kind of ['tar', 'gz', 'xz', 'lzma', 'bz2']) {
    assert.deepStrictEqual([...deb.files(Buffer.from(VECTORS[kind], 'base64'))].map(([k, v]) => [k, Buffer.from(v)]), want, kind);
  }
  const long = 'Library/Application Support/' + 'n'.repeat(120) + '/x';
  for (const [kind, name] of [['gnu', long], ['pax', long], ['ustar', 'Library/' + 'n'.repeat(90) + '/' + 'm'.repeat(60)]]) {
    assert.deepStrictEqual([...deb.files(Buffer.from(VECTORS['tar-' + kind], 'base64'))].map(([k, v]) => [k, String(v)]), [[name, 'abc']], kind);
  }
  assert.deepStrictEqual([...deb.files(packed({ a: Buffer.from('x'), '../escape': Buffer.from('x'), 'Library/._T.dylib': Buffer.from('x') })).keys()], ['a']);
});

test('what is wrong with a package is said', () => {
  const gz = Buffer.from(VECTORS.gz, 'base64');
  for (const [data, why] of [[Buffer.from('PK\x03\x04'), /isn't a \.deb/], [archive([['debian-binary', Buffer.from('2.0\n')]]), /no data\.tar/],
    [archive([['data.tar.rar', Buffer.from('x')]]), /\.rar/], [gz.subarray(0, 200), /cut short/],
    [archive([['data.tar.gz', zlib.gzipSync(Buffer.alloc(99, 'x')).subarray(0, 20)]]), /cut short/],
    [archive([['data.tar.gz', Buffer.from('garbage')]]), /couldn't be decompressed/]]) {
    assert.throws(() => deb.files(data), e => e instanceof deb.DebError && why.test(e.message), String(why));
  }
});

test('zstd frames the zstd tool made', () => {
  const text = Buffer.concat(Array.from({ length: 400 }, (_, n) => Buffer.from(`tweak ${n} loads ${n * n % 97}\n`)));
  assert.strictEqual(String(zstd.decompress(Buffer.from('KLUv/SQAAQAAmenYUQ==', 'base64'), 1 << 20)), '');
  assert.strictEqual(String(zstd.decompress(Buffer.from('KLUv/QRYCQAAeCMRBIM=', 'base64'), 1 << 20)), 'x');
  const data = fs.readFileSync(path.join(__dirname, '..', '..', 'ashell', 'tests', 'tweak.zst'));
  assert.ok(Buffer.from(zstd.decompress(data, 1 << 20)).equals(text));
  for (const [d, most] of [[data.subarray(0, -9), 1 << 20], [data, 100], [Buffer.from('nothing'), 100]]) assert.throws(() => zstd.decompress(d, most), zstd.ZstdError);
});

async function opened(files) { return bundle.Ipa.open(await h.makeIpa(path.join(h.scratch('tweaks'), 'a.ipa'), files)); }

test('a rootless package: its tweak is loaded, its library comes along, ElleKit is added once', async () => {
  const loads = ['/var/jb/Library/Frameworks/CydiaSubstrate.framework/CydiaSubstrate', '/usr/lib/libhooker.dylib', '/var/jb/usr/lib/libhelp.dylib',
    '/var/jb/usr/lib/libgone.dylib', SYSTEM];
  const data = packed({ 'var/jb/Library/MobileSubstrate/DynamicLibraries/T.dylib': fat(binary(loads)), 'var/jb/usr/lib/libhelp.dylib': binary(),
    'var/jb/usr/lib/libsubstrate.dylib': binary(), 'var/jb/Library/Application Support/T/T.bundle/en.lproj/x.strings': Buffer.from('strings') });
  assert.deepStrictEqual(tweaks.summary('t.deb', data), { loads: ['T.dylib'], libraries: 1, substrate: true, missing: ['libgone.dylib'] });
  const ipa = await opened(appFiles()), done = tweaks.inject(ipa, ipa.mainApp(), [['t.deb', data]], true), frameworks = APP + 'Frameworks/';
  assert.ok(done.includes('T.dylib loads /var/jb/usr/lib/libgone.dylib, which no tweak added'));
  assert.ok(done.includes('added ElleKit as CydiaSubstrate.framework'));
  const its = ipa.read(frameworks + 'T.dylib');
  assert.ok(codesign.isThin(its));
  assert.deepStrictEqual(macho.dylibs(its), [tweaks.SUBSTRATE, '@rpath/./CydiaSubstrate.framework/CydiaSubstrate', '@rpath/libhelp.dylib',
    '/var/jb/usr/lib/libgone.dylib', SYSTEM]);
  assert.strictEqual(String(ipa.read(APP + 'T.bundle/en.lproj/x.strings')), 'strings');
  assert.ok(!ipa.files.has(frameworks + 'libsubstrate.dylib'));
  for (const p of [APP + 'A', APP + 'PlugIns/E.appex/E']) assert.strictEqual(macho.dylibs(ipa.read(p)).pop(), '@rpath/T.dylib');
  assert.ok(macho.rpaths(ipa.read(APP + 'PlugIns/E.appex/E')).includes('@executable_path/../../Frameworks'));
  const ellekit = [...ipa.bundles()].find(b => b.id === 'com.evelyneee.ellekit'), code = ipa.read(ellekit.dir + '/CydiaSubstrate');
  assert.ok(macho.arm64(code));
  assert.ok(macho.dylibs(codesign.headOf(code)).every(p => p.startsWith('/usr/lib/') || p.startsWith('/System/')));
  assert.ok(ipa.files.has(ellekit.dir + '/LICENSE.txt'));
});

test('a zipped framework and a library', async () => {
  const zip = path.join(h.scratch('zip'), 'k.zip');
  await h.makeIpa(zip, [['dir/K.framework/Info.plist', plist.dumps({ CFBundleExecutable: 'Kay' })], ['dir/K.framework/Kay', binary()],
    ['dir/K.framework/res/lib.dylib', binary()], ['__MACOSX/dir/K.framework/._Kay', Buffer.from([0, 5, 0x16, 7])], ['dir/L.dylib', binary()]]);
  const data = fs.readFileSync(zip);
  assert.deepStrictEqual(tweaks.summary('k.zip', data).loads, ['K.framework', 'L.dylib']);
  const ipa = await opened(appFiles());
  tweaks.inject(ipa, ipa.mainApp(), [['k.zip', data], ['Plain', binary()]], false);
  assert.deepStrictEqual(macho.dylibs(ipa.read(APP + 'A')).slice(-3), ['@rpath/K.framework/Kay', '@rpath/L.dylib', '@rpath/Plain.dylib']);
  assert.deepStrictEqual(macho.dylibs(ipa.read(APP + 'PlugIns/E.appex/E')), [SYSTEM]);
});

test('what is no tweak', () => {
  for (const [name, data, why] of [['a.txt', Buffer.from('text'), /isn't a \.deb/], ['a.deb', Buffer.from('!<arch>\ncut'), /no data\.tar/],
    ['a.deb', packed({ 'usr/bin/x': Buffer.from('x') }), /no tweak library/], ['a.zip', Buffer.from('PK\x03\x04cut'), /can't be read/],
    ['e.dylib', binary([SYSTEM], { sub: 2 }), /isn't built for this iPhone \(arm64\)/]]) {
    assert.throws(() => tweaks.summary(name, data), e => e instanceof tweaks.TweakError && why.test(e.message), name + ' ' + why);
  }
});

// ---------------------------------------------------------------- the page

const { describe, beforeEach, afterEach } = test;
const same = assert.deepStrictEqual;
const xml = v => plist.dumps(v, { binary: false });

describe('the page and what it signs', () => {
  let siboot, page;
  const act = (action, more = {}) => page.act({ action, app: 'custom', ...more });
  const custom = async files => {
    const p = path.join(catalog.downloadsDir(), 'Custom.ipa');
    fs.mkdirSync(path.dirname(p), { recursive: true });
    await h.makeIpa(p, files);
    siboot.setCustom(p);
    return p;
  };
  const pick = async (name, data) => JSON.parse((await page.ask('POST', `api/tweak?app=custom&name=${encodeURIComponent(name)}`, data))[2]);
  const changed = () => siboot.snapshot().customized;
  const kept = () => siboot.customizer.kept('custom');

  beforeEach(async () => {
    state.removeTree(state.home());
    fs.mkdirSync(state.home(), { recursive: true });
    siboot = new app.App();
    page = await h.pageOf(siboot);
  });
  afterEach(async () => { page.stop(); await siboot.running; });

  test('what an IPA holds', async () => {
    const icons = { CFBundleIcons: { CFBundlePrimaryIcon: { CFBundleIconFiles: ['I60x60'], CFBundleIconName: 'I' },
      CFBundleAlternateIcons: { Dark: { CFBundleIconFiles: ['D'] }, Gone: { CFBundleIconFiles: ['G'] } } }, CFBundleURLTypes: [{}] };
    const bigger = Buffer.concat([png(180), Buffer.from('bigger')]);
    await custom(appFiles({ info: icons, more: [[APP + 'I60x60@2x.png', png(120), 0o644], [APP + 'I60x60@3x.png', bigger, 0o644],
      [APP + 'D@3x.png', png(60), 0o644]] }));
    const { contents: c } = await act('customize'), shown = d => 'data:image/png;base64,' + d.toString('base64');
    same([c.name, c.bundle_id, c.version, c.minimum_os], ['Ay', 'com.a', '1.0', '17.0']);
    same([c.icon, c.icons], [shown(bigger), [{ name: 'Dark', icon: shown(png(60)) }]]);
    same([c.frameworks.map(f => f.path), c.plugins.map(f => f.path)], [['Frameworks/F.framework', 'Frameworks/Old.dylib'], ['PlugIns/E.appex']]);
    same([c.dylibs, c.system, c.url_schemes], [['@rpath/F.framework/F', '@rpath/Old.dylib'], 1, true]);
  });

  test('choices are kept for the app', async () => {
    // By its own identifier: a newer copy has them, but for the version set for the older one; another app doesn't.
    await custom(appFiles());
    same(changed(), {});
    let r = await act('customize_set', { choices: { name: 'Bee', version: '9', removed: ['Frameworks/Old.dylib'], nonsense: 1, game_mode: 'yes' } });
    same([r.choices.name, r.choices.version_of, r.choices.game_mode], ['Bee', '1.0', false]);
    same(changed(), { custom: 'name, version, 1 left out' });
    await custom(appFiles({ info: { CFBundleShortVersionString: '2.0' } }));
    same(changed(), { custom: 'name, 1 left out' });
    await custom(appFiles({ info: { CFBundleIdentifier: 'com.b' } }));
    same(changed(), {});
    await custom(appFiles());
    r = await act('customize_reset');
    same(r.choices, customize.clean({}));
    same(fs.readdirSync(state.path('customize')), []);
  });

  test('what is refused', async () => {
    await custom(appFiles());
    for (const [r, why] of [[await act('customize_set', { choices: { bundle_id: 'com.a b' } }), 'only letters'],
      [await act('customize_icon', { pictures: { 180: 'bm90IGE=' } }), "couldn't be made into an icon"],
      [await act('customize_entitlements', { name: 'x.plist', data: 'bm90IGE=' }), "isn't a list"]]) {
      same([r.ok, r.message.includes(why)], [false, true], r.message);
    }
    siboot.i.run.running = true;
    assert.match((await act('customize_set', { choices: { name: 'x' } })).message, /Wait for the install/);
    siboot.i.run.running = false;
  });

  test('icon, entitlements and tweaks', async () => {
    await custom(appFiles());
    assert.ok((await act('customize_icon', { pictures: PICTURES })).icon.startsWith('data:image/png'));
    const extra = xml({ b: [1, 2], a: true, c: ['x', 'y'] }).toString('base64');
    let r = await act('customize_entitlements', { name: 'Mine.entitlements', data: extra });
    same(r.entitlements, [['a', 'true'], ['b', '2 items'], ['c', 'x, y']]);
    r = await pick('../My tweak.dylib', binary());
    same(r.tweaks.map(t => [t.name, t.loads]), [['My tweak.dylib', ['My tweak.dylib']]]);
    await pick('B.dylib', binary());
    same(changed(), { custom: 'icon, 2 tweaks, entitlements' });
    // In the order asked for, then without one: its file goes.
    await act('customize_set', { choices: { tweaks: ['B.dylib', 'My tweak.dylib'] } });
    same(kept().tweaks().map(t => t[0]), ['B.dylib', 'My tweak.dylib']);
    await act('customize_set', { choices: { tweaks: ['B.dylib'] } });
    same(fs.readdirSync(kept().path('tweaks')), ['B.dylib']);
    r = await pick('no.dylib', Buffer.from('no library'));
    same([r.ok, r.message.includes("isn't a .deb"), fs.existsSync(state.path('tweak.part'))], [false, true, false], r.message);
    r = await act('customize_icon', { pictures: {} });
    same([r.icon, r.choices.icon], ['', false]);
    r = await act('customize_entitlements', { name: '', data: '' });
    same([r.entitlements, r.choices.entitlements], [[], '']);
  });

  test('a build has its own', async () => {
    // One of SideInstaller's builds is got first, and what's changed in it is for it alone, also when it comes as a file.
    siboot.chooseBuild(catalog.SIDESTORE, catalog.STABLE);
    same(await act('customize', { app: 'sidestore' }), { missing: true, ok: true });
    const p = catalog.keptPath(catalog.SIDESTORE, catalog.STABLE), store = appFiles({ info: { CFBundleIdentifier: 'com.SideStore.SideStore' } });
    fs.mkdirSync(path.dirname(p), { recursive: true });
    await h.makeIpa(p, store);
    catalog.keepInfo(p, { build: 'sidestore', size: fs.statSync(p).size });
    assert.strictEqual((await act('customize', { app: 'sidestore' })).contents.name, 'Ay');
    await act('customize_set', { app: 'sidestore', choices: { name: 'Store' } });
    same(changed(), { sidestore: 'name' });
    await custom(store);
    same(changed(), { sidestore: 'name', custom: 'name' });
  });

  // ---------------------------------------------------------------- signed

  const ident = h.selfSigned();
  /** The whole way: changed, signed, and read back. */
  const signed = async p => {
    const ipa = await bundle.Ipa.open(p), [done, extra] = await customize.apply(ipa, kept()), main = ipa.mainApp(), planned = {};
    for (const b of ipa.bundles()) if (b.kind !== bundle.FRAMEWORK) planned[b.dir] = new bundle.Signing(b.id, Buffer.from('p'), { 'application-identifier': b.id });
    const identity = new codesign.Identity(ident.leaf, [], ident.key, 'TEAMID1234', 'Apple Development: Test'), out = path.join(state.home(), 'out.ipa');
    await ipa.write(await bundle.sign(ipa, new bundle.Plan(identity, planned, {}, []), out, () => {}));
    return { done, extra, main, files: h.unzip(out) };
  };

  test('everything at once', { skip: !ident }, async () => {
    const strings = '"CFBundleDisplayName" = "Ah";\nCFBundleName = Ah;\n"Other" = "x";\n';
    const p = await custom(appFiles({ info: { UISupportedDevices: ['iPhone1,1'], CFBundleURLTypes: [{}], CFBundleIcons: { CFBundleAlternateIcons: { D: {} } } },
      more: [[APP + 'it.lproj/InfoPlist.strings', Buffer.from('\ufeff' + strings, 'utf16le'), 0o644],
        [APP + 'fr.lproj/InfoPlist.strings', plist.dumps({ CFBundleName: 'Eh' }, { binary: true }), 0o644],
        [APP + 'InfoPlist.loctable', xml({ de: { CFBundleDisplayName: 'Oh' }, LocProvenance: {} }), 0o644],
        [APP + 'sub/InfoPlist.strings', '"CFBundleName" = "stays";', 0o644]] }));
    await act('customize_icon', { pictures: PICTURES });
    await pick('T.dylib', binary(['/usr/lib/libsubstrate.dylib', SYSTEM]));
    const r = await act('customize_set', { choices: { name: 'New "one"', bundle_id: 'net.b', version: '9.9', removed: ['Frameworks/Old.dylib', '../x'],
      removed_dylibs: ['@rpath/Old.dylib'], appearance: 'Dark', minimum_os: '15.0', files_access: true, document_browser: true, promotion: true,
      game_mode: true, full_screen: true, no_url_schemes: true, liquid_glass: 'on', into_extensions: true } });
    assert.ok(r.ok, r.message);
    const { done, main, files } = await signed(p);
    same([main.name, main.id, main.version], ['New "one"', 'net.b', '9.9']);
    const info = plist.loads(files[APP + 'Info.plist']);
    for (const [key, value] of Object.entries({ CFBundleName: 'New "one"', CFBundleVersion: '9.9', UIUserInterfaceStyle: 'Dark', MinimumOSVersion: '15.0',
      UIFileSharingEnabled: true, GCSupportsGameMode: true, LSSupportsOpeningDocumentsInPlace: true, UISupportsDocumentBrowser: true,
      CADisableMinimumFrameDurationOnPhone: true, UIRequiresFullScreen: true, UIDesignRequiresCompatibility: false })) same(info[key], value, key);
    assert.ok(!('CFBundleURLTypes' in info) && !('UISupportedDevices' in info));
    same(info.CFBundleIcons, { CFBundleAlternateIcons: { D: {} }, CFBundlePrimaryIcon: { CFBundleIconFiles: ['SibootXCustomIcon60x60'], CFBundleIconName: 'SibootXCustomIcon' } });
    same(files[APP + 'SibootXCustomIcon60x60@3x.png'], png(180));
    const extension = plist.loads(files[APP + 'PlugIns/E.appex/Info.plist']);
    same([extension.CFBundleIdentifier, extension.NSExtension], ['net.b.ext', { NSExtensionFileProviderDocumentGroup: 'group.net.b',
      NSExtensionAttributes: { WKAppBundleIdentifier: 'net.b.watch' } }]);
    assert.strictEqual(files[APP + 'it.lproj/InfoPlist.strings'].toString('utf16le').replace('\ufeff', ''),
      strings.replace('"Ah"', '"New \\"one\\""').replace('= Ah', '= "New \\"one\\""'));
    same(plist.loads(files[APP + 'fr.lproj/InfoPlist.strings']), { CFBundleName: 'New "one"' });
    same(plist.loads(files[APP + 'InfoPlist.loctable']).de, { CFBundleDisplayName: 'New "one"' });
    assert.strictEqual(String(files[APP + 'sub/InfoPlist.strings']), '"CFBundleName" = "stays";');
    assert.ok(!(APP + 'Frameworks/Old.dylib' in files));
    same(macho.dylibs(files[APP + 'A']), ['@rpath/F.framework/F', '/-', SYSTEM, '@rpath/T.dylib']);
    assert.strictEqual(sdkOf(files[APP + 'A']), 26);
    assert.strictEqual(macho.dylibs(files[APP + 'PlugIns/E.appex/E']).pop(), '@rpath/T.dylib');
    assert.ok(APP + 'Frameworks/CydiaSubstrate.framework/_CodeSignature/CodeResources' in files);
    assert.ok(done.includes('name written over 3 translations'), done.join('; '));
  });

  test('a minimum iOS is typed', { skip: !ident }, async () => {
    // Any version, a decimal keypad's comma too; the extensions' lowered where theirs is higher; nothing that isn't a version.
    const more = (id, least) => plist.dumps({ CFBundleIdentifier: id, CFBundleExecutable: 'X', MinimumOSVersion: least });
    const p = await custom(appFiles({ more: [[APP + 'PlugIns/H.appex/Info.plist', more('com.a.h', '18.2'), 0o644], [APP + 'PlugIns/H.appex/X', binary(), 0o755],
      [APP + 'PlugIns/L.appex/Info.plist', more('com.a.l', '15.0'), 0o644], [APP + 'PlugIns/L.appex/X', binary(), 0o755]] }));
    await act('customize_set', { choices: { minimum_os: '16,4' } });
    const { done, files } = await signed(p);
    same(['Info.plist', 'PlugIns/H.appex/Info.plist', 'PlugIns/L.appex/Info.plist'].map(f => plist.loads(files[APP + f]).MinimumOSVersion), ['16.4', '16.4', '15.0']);
    assert.ok(done.includes('minimum iOS → 16.4 (and 1 extension)'), done.join('; '));
    const r = await act('customize_set', { choices: { minimum_os: 'v17' } });
    assert.ok(!r.ok && r.message.includes('looks like'), r.message);
    await act('customize_set', { choices: { minimum_os: '' } });
    same(kept().choices().minimum_os, '');
  });

  test('an app with nothing changed is signed as it is', { skip: !ident }, async () => {
    const p = await custom(appFiles({ info: { UISupportedDevices: ['iPhone1,1'] } }));
    await act('customize_set', { choices: { name: 'Ay', rename_translations: false } });
    const { done, extra, main, files } = await signed(p);
    same([done, extra, main.name], [[], null, 'Ay']);
    assert.ok('UISupportedDevices' in plist.loads(files[APP + 'Info.plist']));
  });

  test('a refresh signs what was installed', async () => {
    // Whatever the page says since: the choices an app was installed with are kept by the identifier it has there.
    await custom(appFiles());
    await act('customize_set', { choices: { name: 'First' } });
    await pick('T.dylib', binary());
    kept().copyTo(customize.ofInstalled('com.a.TEAM'));
    await act('customize_set', { choices: { name: 'Second', tweaks: [] } });
    const its = customize.ofInstalled('com.a.TEAM');
    same([its.choices().name, its.tweaks().map(t => t[0])], ['First', ['T.dylib']]);
    await act('customize_reset');
    kept().copyTo(its);
    assert.ok(!fs.existsSync(its.folder));
  });

  test("entitlements over the profile's", () => {
    const base = { 'application-identifier': 'TEAMID1234.com.a', 'get-task-allow': true, 'keychain-access-groups': ['x'] };
    const extra = { 'application-identifier': 'ABCDE12345.com.b', 'com.apple.developer.team-identifier': 'ABCDE12345',
      'keychain-access-groups': ['ABCDE12345.shared', '$(AppIdentifierPrefix)more'], new: { k: 'ABCDE12345.' } };
    same(customize.mergeEntitlements(base, extra, 'TEAMID1234'), { 'application-identifier': 'TEAMID1234.com.a', 'get-task-allow': true,
      new: { k: 'ABCDE12345.' }, 'keychain-access-groups': ['TEAMID1234.shared', 'TEAMID1234.more'] });
  });
});
