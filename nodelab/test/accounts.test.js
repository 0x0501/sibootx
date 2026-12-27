'use strict';
// Several Apple IDs (iLoader X's Settings › Account): each one's sign-in,
// team, key and anisette identities kept apart, one in use, and a refresh that
// signs in with the one whose team signed the app
// (ashell/tests/test_accounts.py).
const h = require('./helpers');
const { describe, test, beforeEach, afterEach } = require('node:test');
const assert = require('node:assert');
const fs = require('fs');

const accounts = require('../src/apple/accounts');
const anisette = require('../src/apple/anisette');
const appMod = require('../src/app');
const gsa = require('../src/apple/gsa');
const install = require('../src/install');
const portal = require('../src/apple/portal');
const services = require('../src/device/services');
const state = require('../src/state');

const same = assert.deepStrictEqual;
const FRESH = Date.now() + 86400000;
const A = 'ann@example.com', B = 'bob@example.com';
const ANN = new portal.Team('TEAMANN111', 'Ann', '', true), BOB = new portal.Team('TEAMBOB222', 'Bob', '', false);
const patch = h.patcher();

const put = (name, text) => state.writePrivate(state.path(name), text);
const account = (email, token) => Object.assign(new gsa.Account(email), { xcodeToken: token, xcodeExpiryMs: FRESH });
const signIn = (email, token = 't') => account(email, token).save();
const token = () => { const a = gsa.Account.load(); return a && a.xcodeToken; };
const emails = () => accounts.saved().map(a => a.email);
const there = name => fs.existsSync(state.path(name));

beforeEach(() => { state.removeTree(state.home()); fs.mkdirSync(state.home(), { recursive: true }); });
afterEach(() => patch.restore());

describe('Store', () => {
  test("each one's files go and come back with it", () => {
    signIn(A, "ann's");
    put('team', `${ANN.id}\nAnn\nfree`);
    put('signing-key.der', 'key 1');
    put('anisette-server', 'https://one.example\nadvertised');
    put('anisette-one.example-12345678.plist', 'identity 1');
    put('settings.json', '{}');
    same(accounts.saved(), [{ email: A, team: ANN.id, team_name: 'Ann', free: true }]);
    // Another starts with the key and the identities siboot X has, and with no team.
    accounts.changeTo(B);
    same([accounts.inUse(), state.readText('team'), state.readText('signing-key.der'), state.readText('anisette-one.example-12345678.plist')],
      ['', '', 'key 1', 'identity 1']);
    signIn(B, "bob's");
    put('signing-key.der', 'key 2');
    fs.unlinkSync(state.path('anisette-one.example-12345678.plist'));
    put('anisette-two.example-12345678.plist', 'identity 2');
    same(emails(), [A, B]);
    assert.ok(!fs.readdirSync(state.path('accounts')).some(f => /ann|bob/.test(f)));
    accounts.changeTo(A);
    same([token(), state.readText('signing-key.der'), accounts.teamOf()[0]], ["ann's", 'key 1', ANN.id]);
    assert.strictEqual(state.readText('anisette-one.example-12345678.plist'), 'identity 1');
    same([there('anisette-two.example-12345678.plist'), there('settings.json')], [false, true]);
    accounts.changeTo(B);
    same([token(), state.readText('signing-key.der')], ["bob's", 'key 2']);
  });

  test('signed out and back in', () => {
    signIn(A);
    put('signing-key.der', 'key 1');
    accounts.changeTo(B);
    signIn(B);
    put('signing-key.der', 'key 2');
    accounts.forget(B);
    same([accounts.inUse(), emails(), state.readText('signing-key.der')], [A, [A], 'key 1']);
    accounts.changeTo(B);
    same([accounts.inUse(), state.readText('signing-key.der')], ['', 'key 2']);
    accounts.changeTo(A);
    accounts.forget(A);
    same([accounts.saved(), accounts.inUse()], [[], '']);
  });

  test('the engine changed while one waited', () => {
    signIn(A, "servers'");
    accounts.changeTo(B);
    signIn(B);
    let phone = true;
    patch(anisette, 'onDevice', () => phone);
    accounts.swapEngine();
    same([gsa.Account.load(), accounts.inUse()], [null, B]);      // waits with the other engine
    accounts.changeTo(A);
    same([gsa.Account.load(), accounts.inUse()], [null, A]);
    phone = false;
    accounts.swapEngine();
    assert.strictEqual(token(), "servers'");
  });

  test('closed halfway', () => {
    signIn(A);
    accounts.changeTo(B);
    signIn(B);
    accounts.changeTo(A);
    accounts.goBack(A);         // and Bob signs his apps
    accounts.changeTo(B);
    accounts.recover();
    same([accounts.inUse(), there('accounts/back')], [A, false]);
    fs.unlinkSync(state.path('account.plist'));
    accounts.recover();
    assert.ok([A, B].includes(accounts.inUse()));
    assert.strictEqual(accounts.saved().length, 2);
  });
});

/** Ann, on her free team, and Apple stood in for. */
describe('SignedIn', () => {
  let siboot, page, logins;
  const act = (action, more = {}) => page.act({ action, ...more });
  const ended = () => h.ended(siboot);
  const answer = async reply => {
    const q = await h.until(() => siboot.snapshot().question, 'the question');
    siboot.answer(q.id, reply);
    return q;
  };
  const shown = () => { const s = siboot.snapshot(); return [s.account.email, s.accounts.map(a => [a.email, a.team])]; };
  const add = async (email = 'Bob@example.com ', password = 'right') => {
    same(await act('account_add'), { ok: true });
    const q = await answer({ email, password });
    same([q.kind, q.email, q.only], ['signin', '', false]);
    return ended();
  };
  const run = (title, job) => { assert.ok(siboot.spawnTask('certs', title, job)); };

  beforeEach(async () => {
    signIn(A);
    put('team', `${ANN.id}\nAnn\nfree`);
    siboot = new appMod.App();
    logins = [];
    patch(gsa, 'login', async (email, password) => {
      if (password !== 'right') throw new gsa.WrongPassword('Apple rejected the email or password');
      logins.push(email);
      return [null, account(email, 't')];
    });
    patch(gsa, 'resume', async () => [null, gsa.Account.load()]);
    patch(appMod.App.prototype, 'portal', apple => ({ teams: async () => [apple[1].email === A ? ANN : BOB] }));
    patch(siboot.mobile, 'requireInternet', async () => {});
    page = await h.pageOf(siboot);
  });
  afterEach(async () => { page.stop(); await siboot.running; });

  test('add, switch and sign out', async () => {
    const both = [[A, ANN.id], [B, BOB.id]];
    same(shown(), [A, both.slice(0, 1)]);
    assert.strictEqual((await add()).result, 'Signed in as bob@example.com.');
    same([shown(), siboot.snapshot().account.free], [[B, both], false]);
    siboot.i.certs = ["Bob's"];
    same(await act('account_use', { email: A }), { ok: true });
    same(shown(), [A, both]);
    assert.strictEqual(siboot.snapshot().certs, null, "that was the other one's list");
    assert.strictEqual((await siboot.apple())[1].email, A);
    await act('account_use', { email: B });
    assert.strictEqual((await siboot.apple())[1].email, B);
    same(new appMod.App().snapshot().account.email, B);
    await act('sign_out', { email: B });
    same(shown(), [A, both.slice(0, 1)]);
    assert.strictEqual((await act('account_use', { email: B })).ok, false);
    await act('sign_out');
    same(shown(), ['', []]);
  });

  test("one that isn't in use is signed out", async () => {
    await add();
    await act('sign_out', { email: A });
    same(shown(), [B, [[B, BOB.id]]]);
  });

  test('a wrong password changes nothing', async () => {
    assert.match((await add(undefined, 'wrong')).error, /rejected/);
    same(shown(), [A, [[A, ANN.id]]]);
    assert.strictEqual((await siboot.apple())[1].email, A);
  });

  test('another one typed at a sign-in is added', async () => {
    // Before, it took over the first one's files, and its team.
    patch(gsa, 'resume', async () => { throw new Error('the sign-in expired'); });
    run('Loading', async a => (await a.apple())[1].email);
    assert.strictEqual((await answer({ email: B, password: 'right' })).email, A);
    assert.strictEqual((await ended()).result, B);
    same(shown(), [B, [[A, ANN.id], [B, '']]]);
    // A refresh asks for the one that signed the app, whatever is typed.
    run('Loading', a => a.signedInAs(A, async () => (await a.apple())[1].email));
    assert.strictEqual((await answer({ email: 'x@example.com', password: 'right' })).only, true);
    same([(await ended()).result, logins[logins.length - 1]], [A, A]);
    assert.strictEqual(shown()[0], B, 'still the one in use');
  });

  test('a new identity leaves nothing of the old sign-in', async () => {
    await add();
    put('signing-key.der', 'key 2');
    put('anisette-one.example-12345678.plist', 'identity');
    await act('account_use', { email: A });
    await act('account_use', { email: B });
    await siboot.resetAnisetteIdentity(true);
    same(shown(), ['', [[A, ANN.id]]]);
    await act('account_use', { email: A });
    accounts.changeTo(B);
    same([accounts.inUse(), state.readText('signing-key.der'), state.readText('anisette-one.example-12345678.plist')], ['', 'key 2', '']);
  });

  test('a reset forgets them all', async () => {
    await add();
    await siboot.reset();
    same([shown(), accounts.saved()], [['', []], []]);
  });

  /** Each app with the Apple ID whose team signed it. */
  describe('Refresh', () => {
    let done, shared;
    beforeEach(async () => {
      await add();
      await act('account_use', { email: A });
      done = []; shared = [];
      patch(appMod.App.prototype, 'deviceForTool', async () => ({ properties: {}, close() {} }));
      patch(appMod.App.prototype, 'loadApps', async () => '');
      patch(services, 'installedApps', async () => []);
      patch(install, 'shared', async ctx => { shared.push(ctx.team.id); return { cert: { serial: 'S' } }; });
      patch(install, 'quickPlans', (sh, todo) => todo.map(entry => ({ entry, why: '' })));
      patch(install, 'fetchQuick', async ctx => ctx.team.id);
      patch(install, 'installQuick', async (s, plans, team) => plans.map(p => { done.push([p.entry.name, team]); return ['ok', 1900000000]; }));
      install.save([['One', ANN.id], ['Two', BOB.id], ['Three', ANN.id], ['Old', '']]
        .map(([name, team]) => new install.Installed({ bundle_id: 'com.a.' + name, original_id: 'com.a', name, team })));
    });
    const refresh = (only = null) => { siboot.spawnTask('apps', 'Refreshing', a => a.refresh(only)); return ended(); };

    test('each with its own', async () => {
      assert.strictEqual((await refresh()).error, '');
      same(done.map(String).sort(), [`Old,${ANN.id}`, `One,${ANN.id}`, `Three,${ANN.id}`, `Two,${BOB.id}`]);
      same(shared.sort(), [ANN.id, BOB.id], 'one sign-in for each');
      same([shown()[0], siboot.only], [A, '']);
      done.length = 0;
      await refresh('com.a.Two');
      same([done, shown()[0]], [[['Two', BOB.id]], A]);
    });

    test("one that can't sign in doesn't stop the others", async () => {
      siboot.applePair = null;
      patch(gsa, 'resume', async () => {
        if (accounts.inUse() === B) throw new gsa.Other('no answer');
        return [null, gsa.Account.load()];
      });
      siboot.spawnTask('apps', 'Refreshing', a => a.refresh());
      assert.strictEqual((await answer({ password: 'wrong' })).only, true);
      const { error } = await ended();
      assert.ok(error.startsWith('Refreshed 3 of 4. Two: '), error);
      same(done.map(d => d[0]).sort(), ['Old', 'One', 'Three']);
      assert.strictEqual(shown()[0], A);
    });

    test('an app is signed again by its own', async () => {
      const entry = install.installed().find(e => e.name === 'Two'), used = [];
      entry.ipa = state.path('two.ipa');
      put('two.ipa', 'PK');
      install.save([entry]);
      patch(appMod.App.prototype, 'signEntryAgain', async function () { used.push((await this.team(await this.apple())).id); return 'ok'; });
      siboot.spawnTask('apps', 'Signing', a => a.signAgain(entry.bundle_id));
      same([(await ended()).error, used, shown()[0]], ['', [BOB.id], A]);
    });
  });
});
