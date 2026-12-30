'use strict';
// Settings › Crash logs (ashell/tests/test_crashes.py). The page plays its
// sounds itself here.
const h = require('./helpers');
const { test, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert');
const { URL } = require('url');

const appMod = require('../src/app');
const crashes = require('../src/crashes');
const doctor = require('../src/doctor');
const services = require('../src/device/services');

const same = assert.deepStrictEqual;
const patch = h.patcher();
let siboot;
beforeEach(() => { siboot = new appMod.App(); });
afterEach(async () => { await siboot.running; patch.restore(); });

/** A report as iOS writes them: a line of JSON, then the rest. */
function ips(more = {}) {
  const head = { app_name: 'SideStore', app_version: '0.6.2', bug_type: '309', os_version: 'iPhone OS 26.3 (23D127)' };
  const body = { procName: 'SideStore', modelCode: 'iPhone17,3', crashReporterKey: 'abc123', exception: { type: 'EXC_CRASH', signal: 'SIGABRT' },
    termination: { namespace: 'SIGNAL', indicator: 'Abort trap: 6' }, asi: { 'libsystem_c.dylib': ['abort() called for me@example.com'] },
    faultingThread: 1, usedImages: [{ name: 'SideStore' }, { name: 'libsystem_kernel.dylib' }],
    lastExceptionBacktrace: [{ imageIndex: 0, imageOffset: 77 }],
    threads: [{ frames: [] }, { queue: 'main', frames: [{ imageIndex: 1, imageOffset: 40, symbol: '__pthread_kill', symbolLocation: 8 },
      { imageIndex: 9, imageOffset: 5 }] }], ...more };
  return Buffer.from(JSON.stringify(head) + '\n' + JSON.stringify(body, null, 2));
}

function name(process, daysAgo, n = 0) {
  const d = new Date(Date.now() - daysAgo * 86400000 - n * 1000), two = v => String(v).padStart(2, '0');
  return `${process}-${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}-${two(d.getHours())}${two(d.getMinutes())}${two(d.getSeconds())}.ips`;
}

test('which are read', () => {
  const fresh = [0, 1, 2, 3, 4].map(n => name('SideStore', 1, n));
  const paths = [...fresh, 'Retired/' + fresh[0], name('SideStore', 40), name('Safari', 1), 'junk.ips', 'Retired/' + name('LiveProcess', 2),
    name('Node.js Lab', 3), name('iLoaderX', 4), name('MyEmu', 5), 'SideStore-2026-99-99-999999.ips'];
  same(crashes.pick(paths, ['My Emu']), [...fresh.slice(0, 3), ...paths.slice(9, 13)]);
  same(crashes.parse(fresh[0].replace('.ips', '.000.ips.synced'))[0], 'SideStore');
  for (const own of ['Node.js Lab', 'NodeJSLab', 'nodejs-lab']) assert.strictEqual(crashes.parse(name(own, 1))[0], 'Node.js Lab', own);
});

test('what one says', () => {
  const c = crashes.kept(name('SideStore', 1), ips());
  assert.strictEqual(c.why, 'EXC_CRASH (SIGABRT)');
  same(c.brief.split('\n'), ['EXC_CRASH (SIGABRT)', 'SideStore 0.6.2 · iPhone OS 26.3 (23D127) · iPhone17,3', 'Ended: SIGNAL Abort trap: 6',
    'abort() called for m***@example.com', 'Exception:', ' 0  SideStore  + 77', 'Thread 1 (main):',
    ' 0  libsystem_kernel.dylib  __pthread_kill + 8', ' 1  ?  + 5']);
  assert.ok(!c.text.includes('abc123'));
  assert.strictEqual(JSON.parse(c.text.slice(c.text.indexOf('\n'))).crashReporterKey, '[hidden]');
});

test('one in another form', () => {
  for (const data of ['Incident Identifier: 1\n\nHardware Model: iPhone\n', '', '{}\n[]', '{}\n{"threads": 5, "faultingThread": 0}',
    Buffer.from([0xff, 0xfe, 0x7b]), ips({ threads: [null], faultingThread: 0, usedImages: null, exception: 'x', termination: null, asi: [1] })]) {
    assert.ok(crashes.brief(crashes.kept(name('Madeira', 1), Buffer.from(data)).text));
  }
});

async function found() {
  const p = name('SideStore', 1);
  patch(appMod.App.prototype, 'deviceForTool', async () => 'session');
  patch(services, 'crashReports', async (s, pick) => pick([p, 'other']).map(x => [x, ips()]));
  siboot.spawnTask('crashes', 'Looking', a => a.findCrashes());
  assert.strictEqual((await h.ended(siboot)).error, '');
  return p;
}

test('found, shown and sent', async () => {
  const p = await found();
  same(siboot.snapshot().crashes.map(c => [c.app, c.name, c.why]), [['SideStore', p, 'EXC_CRASH (SIGABRT)']]);
  const { file } = siboot.crashLog(p);
  assert.strictEqual(file.name, p + '.txt');
  assert.ok(Buffer.from(file.data, 'base64').includes('__pthread_kill'));
  assert.throws(() => siboot.crashLog('../x'), appMod.Failure);
  patch(doctor, 'report', async () => 'siboot X\n--- last log lines ---\n' + 'a line\n'.repeat(900));
  for (const [kind, there] of [['bug', true], ['idea', false]]) {
    const [url, whole] = await doctor.issue(siboot, kind, '', 'It quit', true, siboot.crashLogs, []);
    assert.ok(url.length <= doctor.URL_LIMIT);
    const body = new URL(url).searchParams.get('body');
    assert.strictEqual(body.includes('SideStore crash') && body.includes('__pthread_kill'), there);
    assert.strictEqual(whole.includes('SideStore crash'), there);
  }
});

test('forgotten with the rest', async () => {
  await found();
  await siboot.reset();
  same([siboot.crashLogs, siboot.snapshot().crashes], [[], null]);
});

test('read from the iPhone: the folder, the retired ones, and what each holds', async () => {
  const p = name('SideStore', 1), old = name('SideStore', 2), read = [];
  const { Afc, ServiceConn } = services;
  patch(ServiceConn, 'open', async (s, names) => { same(names, ['com.apple.crashreportcopymobile.shim.remote']); return { close() {} }; });
  patch(Afc.prototype, 'readDir', async d => (d === '/' ? [p, 'Retired'] : [old]));
  patch(Afc.prototype, 'readFile', async (f, most) => { read.push([f, most]); return Buffer.alloc(9); });
  patch(Afc.prototype, 'close', () => {});
  same(await services.crashReports({}, paths => paths.filter(x => x !== 'Retired'), 5), [[p, Buffer.alloc(5)], ['Retired/' + old, Buffer.alloc(5)]]);
  same(read, [['/' + p, 5], ['/Retired/' + old, 5]]);
  patch(Afc.prototype, 'readDir', async d => { if (d === '/') return [p]; throw new services.ServiceError('no such folder'); });
  assert.strictEqual((await services.crashReports({}, x => x, 5)).length, 1);
});
