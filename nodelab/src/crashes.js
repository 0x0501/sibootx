'use strict';
// Settings › Crash logs: the crash reports iOS keeps (Settings › Privacy &
// Security › Analytics Data) of the app siboot X runs in and of the apps it
// installs, read through the tunnel. siboot reads them for its Report a problem
// (report.py); siboot X shows what each one says in a few lines (`brief`),
// which fit in a GitHub issue, and saves the whole one as a file. Nothing is
// removed from the iPhone. Port of ashell/sibootx/crashes.py.

const plist = require('./plist');
const { scrub } = require('./log');

// The processes whose reports are read, and the app each belongs to: LiveProcess is LiveContainer's multitasking
// extension, MadeiraJITHelper Madeira's JIT extension.
const PROCESSES = { iLoaderX: 'iLoader X', SideInstaller: 'SideInstaller', SideStore: 'SideStore', AltStore: 'AltStore',
  LiveContainer: 'LiveContainer', LiveProcess: 'LiveContainer', Madeira: 'Madeira', MadeiraJITHelper: 'Madeira', iSH: 'iSH' };
// Node.js Lab's own process, whatever its name's spaces and dots.
const LAB = /^node[ ._-]?js[ ._-]?(lab|mobile)/i;
const DAYS = 30, PER_APP = 3;
const MOST = 4 << 20;                  // of one report
const FRAMES = 12;                     // of the thread that crashed
const NAME = /^(.+)-(\d{4})-(\d{2})-(\d{2})-(\d{2})(\d{2})(\d{2})\.(?:\d+\.)?ips(?:\.synced)?$/;

const leaf = p => p.slice(p.lastIndexOf('/') + 1);
const tight = s => s.replace(/ /g, '').toLowerCase();

/** `SideStore-2026-10-17-101010.ips`: [its app, when (Unix seconds)], or null. `installed`: the names of the apps siboot
 *  X installed. */
function parse(name, installed = []) {
  const m = NAME.exec(name);
  if (!m) return null;
  const app = LAB.test(m[1]) ? 'Node.js Lab' : (Object.prototype.hasOwnProperty.call(PROCESSES, m[1]) && PROCESSES[m[1]]) ||
    installed.find(n => tight(n) === tight(m[1]));
  if (!app) return null;
  const [y, mo, d, h, mi, s] = m.slice(2).map(Number), at = new Date(y, mo - 1, d, h, mi, s);
  if (at.getMonth() !== mo - 1 || at.getDate() !== d || h > 23 || mi > 59 || s > 60) return null;
  return [app, at.getTime() / 1000];
}

/** The paths of each app's newest reports, the newest first. */
function pick(paths, installed = [], now = Date.now() / 1000) {
  const since = now - DAYS * 86400, found = new Map(), seen = new Set();
  for (const p of paths) {
    const name = leaf(p), parsed = parse(name, installed);
    if (!parsed || parsed[1] < since || seen.has(name)) continue;
    seen.add(name);
    if (!found.has(parsed[0])) found.set(parsed[0], []);
    found.get(parsed[0]).push([parsed[1], p]);
  }
  const newest = (a, b) => b[0] - a[0] || (a[1] < b[1] ? 1 : -1);
  return [...found.values()].flatMap(reports => reports.sort(newest).slice(0, PER_APP)).sort(newest).map(([, p]) => p);
}

/** A report as siboot X keeps it: without the device's stable keys and what no log line shows, still the JSON it was (it
 *  symbolicates). */
function kept(p, data, installed = []) {
  const name = leaf(p), [app, at] = parse(name, installed);
  const text = data.toString('utf8')
    .replace(/"(crashReporterKey|deviceIdentifierForVendor|sleepWakeUUID|bootSessionUUID)"\s*:\s*"[^"]*"/g, '"$1":"[hidden]"')
    .split('\n').map(scrub).join('\n');
  const lines = brief(text);
  return { name, app, date: Math.trunc(at), text, brief: lines, why: lines.split('\n')[0] };
}

const dict = v => (plist.isDict(v) ? v : {});
const list = v => (Array.isArray(v) ? v : []);

function framesOf(frames, images) {
  return list(frames).slice(0, FRAMES).map((one, n) => {
    const f = dict(one), image = dict(images[f.imageIndex]).name;
    const where = f.symbol ? `${f.symbol} + ${f.symbolLocation || 0}` : '+ ' + (f.imageOffset === undefined ? '?' : f.imageOffset);
    return `${String(n).padStart(2)}  ${image || '?'}  ${where}`;
  });
}

/** What a report says, in a few lines: why the app ended first, then its version and iOS, what it said itself, and the
 *  frames of the thread that crashed. A report that isn't in the form iOS 15 and later write gives its first lines. */
function brief(text) {
  const cut = text.indexOf('\n');
  let head, body;
  try { head = dict(JSON.parse(text.slice(0, cut))); body = dict(JSON.parse(text.slice(cut + 1))); } catch (e) {
    return text.split('\n').slice(0, FRAMES).filter(l => l.trim()).map(l => l.slice(0, 200)).join('\n') || 'an empty report';
  }
  const said = dict(body.exception), ended = dict(body.termination), there = v => v !== undefined && v !== null && v !== '';
  const first = [said.type, said.signal ? `(${said.signal})` : '', said.subtype].filter(Boolean).join(' ') ||
    [ended.namespace, ended.indicator || ended.code].filter(there).join(' ');
  const version = dict(body.bundleInfo).CFBundleShortVersionString || head.app_version;
  const out = [first || 'ended by iOS', [[body.procName || head.app_name, version].filter(Boolean).join(' '),
    head.os_version || dict(body.osVersion).train, body.modelCode].filter(Boolean).join(' · ')];
  if (first && ended.indicator && !first.includes(String(ended.indicator))) out.push(`Ended: ${ended.namespace || ''} ${ended.indicator}`);
  out.push(...list(ended.details).slice(0, 2).map(d => String(d).slice(0, 300)));
  for (const messages of Object.values(dict(body.asi))) out.push(...list(messages).slice(0, 2).map(m => String(m).slice(0, 300)));
  const images = list(body.usedImages), threads = list(body.threads), at = body.faultingThread;
  if (list(body.lastExceptionBacktrace).length) out.push('Exception:', ...framesOf(body.lastExceptionBacktrace, images));
  if (Number.isInteger(at) && at >= 0 && at < threads.length) {
    const t = dict(threads[at]), name = t.name || t.queue;
    out.push(`Thread ${at}${name ? ` (${name})` : ''}:`, ...framesOf(t.frames, images));
  }
  return out.filter(Boolean).join('\n');
}

module.exports = { PROCESSES, DAYS, MOST, parse, pick, kept, brief };
