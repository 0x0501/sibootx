'use strict';
// What an install hands the app (ashell/tests/test_siboot.py, Handoff).
const h = require('./helpers');
const test = require('node:test');
const assert = require('node:assert');
const path = require('path');
const handoff = require('../src/handoff');
const catalog = require('../src/catalog');
const services = require('../src/device/services');
const plist = require('../src/plist');

/** An app's container in memory, as house_arrest vends it. */
class Afc {
  constructor(files) { this.files = files; }
  async mkdir() {}
  async remove(p) { this.files.delete(p); }
  async writeBytes(p, data) { this.files.set(p, Buffer.from(data)); }
  async readFile(p) { if (!this.files.has(p)) throw new services.ServiceError('AFC error 8'); return this.files.get(p); }
  close() {}
}

const signIn = () => new handoff.SignIn('a@b.c', '000123-45-6789', 'ABCDE12345', 'tok', 1900000000, Buffer.from([1, 2, 3]), 'MACHINE-ID',
  Buffer.alloc(16, 7), Buffer.alloc(40, 9), ['https://ani.example', 'http://insecure.example']);

const containers = new Map();
const files = (bid, documents = false) => containers.get(bid + '|' + documents);
const vend = services.appContainer;
test.beforeEach(() => {
  containers.clear();
  services.appContainer = async (session, bid, documents) => {
    const k = bid + '|' + documents;
    if (!containers.has(k)) containers.set(k, new Map());
    return new Afc(containers.get(k));
  };
});
test.after(() => { services.appContainer = vend; });

test('SideStore gets its certificate and its anisette', () => {
  const j = JSON.parse(handoff.accountConfig(signIn()));
  assert.deepStrictEqual([j.version, j.certificateData, j.certificatePassword], ['2.0', 'AQID', 'MACHINE-ID']);
  assert.ok(Buffer.from(j.anisetteIdentifier, 'base64').equals(Buffer.alloc(16, 7)));
  assert.ok(!('password' in j));
  const prefs = { menuAnisetteURL: 'https://ani.sidestore.io', customAnisetteClientInfo: '<MacBookPro18,3> <macOS;26.6;25F84>' };
  assert.strictEqual(handoff.sidestoreAnisette(prefs).length, 5);
  assert.strictEqual(prefs.menuAnisetteURL, handoff.SIDESTORE_SERVER);
  assert.deepStrictEqual(handoff.sidestoreAnisette(prefs), []);
  assert.ok(handoff.keepsClientInfo('<MacBookPro16,1> <Mac OS X;10.15.7;19H2>'));
  assert.ok(!handoff.keepsClientInfo('<MacBookPro13,3> <Mac OS X;10.12.6;16G29>'));
});

test('Madeira gets only https servers', () => {
  const d = handoff.madeiraSigning(signIn());
  assert.strictEqual(d.teamID, 'ABCDE12345');
  assert.strictEqual(d.anisetteIdentifier.length, 16);
  assert.deepStrictEqual(d.anisetteServers, ['https://ani.example']);
  assert.strictEqual(d.tokenExpires.toISOString(), '2030-03-17T17:46:40.000Z');
  plist.dumps(d);
  const insecure = signIn();
  insecure.anisetteServers.reverse();
  assert.strictEqual(handoff.madeiraSigning(insecure), null);
});

test('apps are matched by name, StikDebug by its bundle', () => {
  const app = (bid, name) => ({ CFBundleIdentifier: bid, CFBundleDisplayName: name });
  const apps = [app('com.SideStore.SideStore.T', 'SideStore'), app('com.stik.stikdebug.T', 'StikDebug'), app('com.example.x', 'Feather'), app('com.other', 'Notes')];
  assert.deepStrictEqual(handoff.matchTargets(apps).map(([t]) => t.name), ['SideStore', 'Feather', 'StikDebug (Sideloaded)']);
  assert.strictEqual(handoff.vended('Documents/pairingFile.plist', false), '/pairingFile.plist');
  assert.strictEqual(handoff.vended('Library/x.plist', false), null);
});

test('SideStore hand-over', async () => {
  const rec = h.record();
  const handed = await handoff.handOver(null, catalog.SIDESTORE, 'com.SideStore.SideStore.T', rec, new handoff.Signed({}), signIn());
  const f = files('com.SideStore.SideStore.T');
  const rp = rec.remoteOnlyXml();
  assert.ok(f.get('/Documents/ALTPairingFile.mobiledevicepairing').equals(rp));
  assert.ok(f.get('/Documents/PairingFile_RemoteRP.plist').equals(rp));
  const prefs = plist.loads(f.get('/Library/Preferences/com.SideStore.SideStore.T.plist'));
  assert.deepStrictEqual([prefs.isPairingReset, prefs.activePairingProtocol], [false, 'rppairing']);
  assert.strictEqual(prefs.menuAnisetteURL, handoff.SIDESTORE_SERVER);
  assert.strictEqual(JSON.parse(f.get('/Documents/Account.sideconf')).email, 'a@b.c');
  assert.ok(handed.pairing && handed.certificate);
});

test('SideStore says the serial number its identity was made with', () => {
  const key = 'customAnisetteSerialNumber', own = handoff.SIDESTORE_SERIAL, other = 'C02ABCDEFGHJ';
  const opened = { firstLaunch: new Date('2026-12-01') }, server = 'https://new.ani.sidestore.io';
  for (const [before, at, serial, after] of [
    [{}, '', null, own], [{ [key]: '' }, '', null, own], [{ [key]: other }, '', null, other],
    [opened, '', null, undefined],                          // it may be signed in already
    [opened, '', own, own], [{}, '', '', undefined],        // with it, and without one or not known
    [{ [key]: other }, server, own, own], [{ [key]: other }, '', own, other]]) {
    const prefs = { ...before };
    const said = handoff.sidestoreAnisette(prefs, at, serial).filter(c => c.includes('serial'));
    assert.strictEqual(prefs[key], after);
    assert.deepStrictEqual(said, prefs[key] === before[key] ? [] : ['serial number ' + own]);
  }
});

test('a SideStore that asks keeps its settings', async () => {
  const note = '/Library/Preferences/signin-courier.plist';
  const serialOf = bid => plist.loads(files(bid).get(`/Library/Preferences/${bid}.plist`)).customAnisetteSerialNumber;
  const s = signIn();
  s.anisetteSerial = 'C02ABCDEFGHJ';
  const give = (bid, signed, given = null) => handoff.handOver(null, catalog.SIDESTORE, bid, h.record(), new handoff.Signed({}, null, null, ...signed), given);
  await give('S1', [false, false, '', true], s);
  let left = plist.loads(files('S1').get(note));
  assert.deepStrictEqual([left.keeps, Object.keys(left).sort()], [true, ['format', 'keeps', 'until']]);
  assert.strictEqual(Number(left.format), 1);
  assert.ok(left.until > Date.now() + 300 * 86400e3);
  assert.strictEqual(serialOf('S1'), 'C02ABCDEFGHJ');      // Account.sideconf's identity
  assert.ok(files('S1').has('/Documents/Account.sideconf'));
  // Without the library there's no note; handed nothing, it makes an identity of its own.
  await give('S2', []);
  assert.ok(!files('S2').has(note));
  assert.strictEqual(serialOf('S2'), handoff.SIDESTORE_SERIAL);
  // Its own sign-in's note, or, when that can't be made, the other.
  for (const token of ['tok', '']) {
    s.token = token;
    const handed = await give('S3', [true, true], s);
    left = plist.loads(files('S3').get(note));
    assert.deepStrictEqual([handed.signIn, left.keeps, 'keychain' in left], [Boolean(token), token ? undefined : true, Boolean(token)]);
  }
});

test('LiveContainer and a prompting SideStore', async () => {
  const src = path.join(h.scratch('lc'), 'lc.ipa');
  await h.makeIpa(src, [['Payload/L.app/Frameworks/SideStore.framework/SideStore', Buffer.from('..acctFileChecksum..'), 0o755]]);
  const signed = new handoff.Signed({}, src, 'Payload/L.app/Frameworks/SideStore.framework/SideStore');
  assert.ok(await signed.executableContains(handoff.PROMPTING_IMPORTER));
  const handed = await handoff.handOver(null, catalog.LIVECONTAINER, 'com.kdt.livecontainer.T', h.record(), signed, signIn());
  const f = files('com.kdt.livecontainer.T');
  assert.ok(f.has('/Documents/SideStore/Documents/PairingFile_RemoteRP.plist'));
  assert.ok(f.has('/Documents/SideStore/Library/Preferences/com.SideStore.SideStore.plist'));
  assert.ok(!f.has('/Documents/SideStore/Documents/Account.sideconf'));
  assert.ok(!handed.certificate);
  assert.deepStrictEqual(handed.notes, ['This SideStore signs itself at its first sign-in.']);
});

test('iLoader X gets its pairing and certificate', async () => {
  const rec = h.record(), s = signIn();
  let handed = await handoff.handOver(null, catalog.ILOADERX, 'com.iamgasgass.iloaderx.T', rec, new handoff.Signed({}), s);
  let f = files('com.iamgasgass.iloaderx.T');
  assert.ok(f.get('/Library/Application Support/rp_pairing_file.plist').equals(rec.remoteOnlyXml()));
  assert.ok(f.get('/Library/Application Support/handoff_certificate.p12').equals(s.p12));
  assert.strictEqual(f.get('/Library/Application Support/handoff_certificate.password').toString(), s.p12Password);
  const prefs = plist.loads(f.get('/Library/Preferences/com.iamgasgass.iloaderx.T.plist'));
  assert.strictEqual(prefs.importedPairingFileName, 'siboot X.plist');
  assert.strictEqual(prefs.handoffCertificatePassword, s.p12Password);
  assert.ok(handed.pairing && handed.certificate);
  handed = await handoff.handOver(null, catalog.ILOADERX, 'com.iamgasgass.iloaderx.U', rec, new handoff.Signed({}));
  f = files('com.iamgasgass.iloaderx.U');
  assert.ok(!f.has('/Library/Application Support/handoff_certificate.p12'));
  assert.ok(handed.pairing && !handed.certificate);
});

test('Madeira and AltStore', async () => {
  const rec = h.record();
  let handed = await handoff.handOver(null, catalog.MADEIRA, 'com.willfaust.madeora.T', rec, new handoff.Signed({ [handoff.MADEIRA_SIGNING_KEY]: 1 }), signIn());
  const f = files('com.willfaust.madeora.T');
  assert.ok(f.has('/Documents/StikJIT/pairingFile.plist'));
  assert.strictEqual(plist.loads(f.get('/Library/Application Support/SigningAccount.plist')).token, 'tok');
  assert.ok(handed.signIn);
  handed = await handoff.handOver(null, catalog.MADEIRA, 'com.willfaust.madeora.U', rec, new handoff.Signed({}), signIn());
  assert.deepStrictEqual(handed.notes, ["This Madeira can't refresh itself. Refresh it from My apps."]);
  await handoff.handOver(null, catalog.ALTSTORE, 'com.rileytestut.AltStore.T', rec, new handoff.Signed({}));
  assert.ok(files('com.rileytestut.AltStore.T').has('/Documents/ALTPairingFile.plist'));
});
