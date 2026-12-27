'use strict';
// Downloads, over real HTTP: how far one is when the server doesn't say its
// size, a Cancel that ends it at once even when the server went quiet, one
// that goes on from where it stopped, nothing left behind, and the last
// imported IPA kept when the new file isn't an app
// (ashell/tests/test_downloads.py).
const h = require('./helpers');
const { test, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const net = require('net');
const path = require('path');
const nodeCrypto = require('crypto');

const appMod = require('../src/app');
const catalog = require('../src/catalog');
const http = require('../src/http');
const state = require('../src/state');
const { sleep, Event, job } = require('../src/util');

const same = assert.deepStrictEqual;
const patch = h.patcher();

/** An app of a little over 2 MB, as an IPA's bytes. */
const ipa = (id = 'com.example.app') => h.ipaBytes(id, [['Payload/A.app/random.bin', nodeCrypto.randomBytes(2e6), 0o644]]);

/** A web server that says a file's size or not ("sized", "unsized"), goes quiet halfway ("quiet") or hangs up there
 *  ("cut"). "ranges": it sends the parts asked for, a third of the file at most each time. `redirects`: {path: where to};
 *  `tag`: the ETag; `refuse`: a path's next answers, their status lines and headers. */
class Server {
  constructor() {
    Object.assign(this, { files: {}, asked: [], redirects: {}, tag: '', refuse: {}, ranges: [], halfway: new Event(), gone: new Event(), before: null });
    this.conns = new Set();
    this.server = net.createServer(c => {
      let head = '';
      this.conns.add(c);
      c.on('error', () => {}).on('close', () => { this.conns.delete(c); this.gone.set(); });
      const first = d => {
        head += d.toString('latin1');
        if (head.includes('\r\n\r\n')) { c.removeListener('data', first); c.resume(); this.answer(c, head); }
      };
      c.on('data', first);
    });
  }
  async start() { await new Promise(r => this.server.listen(0, '127.0.0.1', r)); this.url = 'http://127.0.0.1:' + this.server.address().port; return this; }
  close() { for (const c of this.conns) c.destroy(); this.server.close(); }

  answer(c, head) {
    const [method, p] = head.split(' ', 2), end = lines => c.end(`HTTP/1.1 ${lines}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n`);
    this.asked.push(p);
    if (this.before) this.before();
    if (this.refuse[p] && this.refuse[p].length) return end(this.refuse[p].shift());
    if (this.redirects[p]) return end(`302 Found\r\nLocation: ${this.redirects[p]}`);
    const [data, how] = this.files[p] || [null, ''];
    if (data === null) return end('404 No');
    if (how === 'ranges') {
      const m = /^range: bytes=(\d+)-/im.exec(head), at = m ? Number(m[1]) : 0;
      this.ranges.push(at);
      c.write(`HTTP/1.1 ${m ? `206 Part\r\nContent-Range: bytes ${at}-${data.length - 1}/${data.length}` : '200 OK'}\r\n` +
        `${this.tag ? `ETag: ${this.tag}\r\n` : ''}Content-Length: ${data.length - at}\r\nConnection: close\r\n\r\n`);
      return c.end(data.subarray(at, at + Math.floor(data.length / 3) + 1));
    }
    c.write(`HTTP/1.1 200 OK\r\n${how.includes('unsized') ? '' : `Content-Length: ${data.length}\r\n`}Connection: close\r\n\r\n`);
    if (method === 'HEAD') return c.end();
    if (how === 'sized' || how === 'unsized') return c.end(data);
    this.halfway.set();
    const half = data.subarray(0, data.length >> 1);
    return how === 'cut' ? c.end(half) : c.write(half);       // quiet: nothing more, until the other end hangs up
  }
}

let server, dir, siboot, said;
const files = () => fs.readdirSync(dir).sort();
const spawn = f => assert.ok(siboot.spawnTask('install', 'Downloading', f));
const link = p => a => a.customFromLink(server.url + p);
const ended = ms => h.until(() => !siboot.busy() && siboot.snapshot().task, 'siboot X to be done', ms || 10000);

beforeEach(async () => {
  server = await new Server().start();
  dir = catalog.downloadsDir();
  state.removeTree(dir);
  fs.mkdirSync(dir, { recursive: true });
  siboot = new appMod.App();
  said = [];
  patch(siboot.mobile, 'requireInternet', async () => {});
  const shown = siboot.progress.bind(siboot);
  siboot.progress = (text, pct) => { shown(text, pct); said.push([text, siboot.snapshot().task.progress]); };
});
afterEach(async () => { server.close(); await siboot.running; patch.restore(); });

test('how far, in words', () => {
  same([[3e6, 48e6], [3e6, 0], [49e6, 48e6]].map(a => catalog.amount(...a)), ['3 of 48 MB', '3 MB', '49 of 49 MB']);
});

test('a size the server says or not', async () => {
  const data = await ipa();
  for (const how of ['sized', 'unsized']) {
    server.files['/a.ipa'] = [data, how];
    const seen = [], total = how === 'sized' ? data.length : 0;
    const [size] = await catalog.fetch(server.url + '/a.ipa', path.join(h.scratch('part'), 'x.part'), (...a) => seen.push(a));
    same([size, seen[0], seen[seen.length - 1]], [data.length, [0, total], [data.length, total]], how);
    assert.ok(seen.every(s => s[1] === total), how);
  }
  // On the page: a percentage, or only how much has arrived.
  spawn(link('/a.ipa'));
  assert.strictEqual((await ended()).error, '');
  same(said[said.length - 1], ['Downloading 2 MB', null]);
  server.files['/a.ipa'] = [data, 'sized'];
  spawn(link('/a.ipa'));
  assert.strictEqual((await ended()).result, 'A is ready to install.');
  same(said[said.length - 1], ['Downloading 2 of 2 MB', 100]);
  same(files(), ['Custom.ipa']);
});

test('a cancel ends a quiet download at once', async () => {
  // The server stops halfway: siboot X was busy until its 2 minutes were over.
  const kept = await ipa('com.example.kept'), checked = [], isZip = catalog.isZip;
  server.files['/kept.ipa'] = [kept, 'sized'];
  spawn(link('/kept.ipa'));
  assert.strictEqual((await ended()).error, '');
  patch(catalog, 'isZip', p => { checked.push(p); return isZip(p); });
  for (const how of ['quiet', 'quiet unsized']) {
    server.files['/a.ipa'] = [await ipa(), how];
    server.halfway.clear(); server.gone.clear();
    spawn(link('/a.ipa'));
    assert.ok(await server.halfway.wait(5000));
    await sleep(200);             // it has read all there is
    siboot.cancelTask();
    assert.strictEqual((await ended(2000)).error, 'Cancelled.', how);
    assert.ok(await server.gone.wait(2000), 'the connection is closed');
    // The last import stays, and nothing of the other one.
    same([files(), checked], [['Custom.ipa'], []], how);
  }
  assert.ok(fs.readFileSync(path.join(dir, 'Custom.ipa')).equals(kept));
  assert.strictEqual(siboot.snapshot().custom.bundle_id, 'com.example.kept');
});

test('only downloads are hung up on', async () => {
  // An answer of Apple's may be the only copy of what it made.
  server.files['/a'] = [Buffer.alloc(100, 'x'), 'quiet'];
  const cancel = new Event();
  await job.run({ cancel }, async () => {
    const r = await new http.Client({ timeout: 5000 }).get(server.url + '/a');
    cancel.set();
    assert.strictEqual((await r.chunk()).length, 50);
    r.stoppable();
    await assert.rejects(r.chunk(), http.HttpError);         // never taken for the end of the file
  });
});

const quick = () => { patch(catalog.waits, 'first', [0, 0]); patch(catalog.waits, 'later', [0, 0, 0]); patch(catalog.waits, 'again', 0); };

test('a download cut short leaves nothing', async () => {
  quick();
  server.files['/a.ipa'] = [await ipa(), 'cut'];
  await assert.rejects(catalog.fetch(server.url + '/a.ipa', path.join(dir, 'x.part'), () => {}),
    e => e instanceof catalog.CatalogError && /^The download broke off: /.test(e.message));
  same(files(), []);
  // This server only knows how to start over, which never gets any further.
  assert.strictEqual(server.asked.length, 5);
});

/** /start through a redirect to /storage: [[size, SHA-256], the file]. */
async function resume(progress = () => {}) {
  quick();
  const dest = path.join(dir, 'x.part'), got = await catalog.fetch(server.url + '/start', dest, progress);
  return [got, fs.readFileSync(dest)];
}
const sha = data => nodeCrypto.createHash('sha256').update(data).digest('hex');

test('a download goes on from where it stopped', async () => {
  const data = await ipa(), third = Math.floor(data.length / 3) + 1, seen = [];
  server.redirects['/start'] = server.url + '/storage';
  server.files['/storage'] = [data, 'ranges']; server.tag = '"one"';
  const [got, file] = await resume((d, t) => seen.push([d, t]));
  same([got, file.equals(data)], [[data.length, sha(data)], true]);
  same(server.ranges, [0, third, 2 * third]);
  same(server.asked, ['/start', '/storage', '/storage', '/storage']);
  assert.ok(seen.every((s, i) => !i || s[0] >= seen[i - 1][0]), "what's shown never goes back");
  same(seen[seen.length - 1], [data.length, data.length]);
});

test('an expired storage link is asked for again', async () => {
  const data = await ipa();
  server.redirects['/start'] = server.url + '/storage';
  server.files['/storage'] = [data, 'ranges'];
  // Refused the second time the storage is asked.
  server.before = () => { if (server.asked.length === 3) server.refuse['/storage'] = ['403 Expired']; };
  const [, file] = await resume();
  assert.ok(file.equals(data));
  same(server.asked, ['/start', '/storage', '/storage', '/start', '/storage', '/storage']);
});

test('another file there since starts over', async () => {
  const old = await ipa(), fresh = await ipa();
  server.redirects['/start'] = server.url + '/storage';
  server.files['/storage'] = [old, 'ranges']; server.tag = '"old"';
  let swapped = false;
  const [got, file] = await resume(done => {
    if (done && !swapped) { swapped = true; server.files['/storage'] = [fresh, 'ranges']; server.tag = '"new"'; }
  });
  assert.ok(file.equals(fresh) && got[1] === sha(fresh));
  assert.strictEqual(server.ranges[2], 0);
});

test('which refusals are asked again', async () => {
  server.files['/start'] = [await ipa(), 'sized'];
  server.refuse['/start'] = ['503 Busy', '502 Busy'];
  await resume();
  assert.strictEqual(server.asked.length, 3);
  for (const [refusal, times] of [['404 No', 1], ['503 Busy\r\nRetry-After: 60', 1], ['500 Broken', 3]]) {
    server.asked.length = 0;
    server.refuse['/start'] = Array(9).fill(refusal);
    await assert.rejects(resume(), new RegExp('answered HTTP ' + refusal.slice(0, 3)));
    same([server.asked.length, files()], [times, []], refusal);
  }
});

test('a certificate or an address that is wrong is not asked again', async () => {
  quick();
  await assert.rejects(catalog.fetch('nothing', path.join(dir, 'x.part'), () => {}), /not a web address/);
  server.redirects['/start'] = server.url + '/start';
  await assert.rejects(resume(), /too many redirects/);
  assert.strictEqual(server.asked.length, 11);
});

test('a cancel between two tries', async () => {
  server.files['/a.ipa'] = [await ipa(), 'cut'];
  spawn(link('/a.ipa'));
  assert.ok(await server.halfway.wait(5000));
  await sleep(300);
  siboot.cancelTask();
  assert.strictEqual((await ended(2000)).error, 'Cancelled.');
  same(files(), []);
});

test('a file that is no app leaves the last import', async () => {
  const empty = path.join(h.scratch('zip'), 'z.zip');
  await h.makeIpa(empty, [['readme.txt', 'no app here', 0o644]]);
  server.files['/zip'] = [fs.readFileSync(empty), 'sized'];
  server.files['/a.ipa'] = [await ipa('com.example.kept'), 'sized'];
  spawn(link('/a.ipa'));
  await ended();
  spawn(link('/zip'));
  assert.strictEqual((await ended()).error, 'This IPA has no app in Payload/.');
  same(files(), ['Custom.ipa']);
  const { custom } = siboot.snapshot();
  same([custom.bundle_id, custom.path], ['com.example.kept', path.join(dir, 'Custom.ipa')]);
  assert.strictEqual(fs.statSync(custom.path).size, custom.size);
});
