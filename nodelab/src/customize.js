'use strict';
// Customize: what the user changes in an app before it's signed (its name,
// icon, bundle identifier and version, frameworks, extensions and libraries
// left out, tweaks put in (tweaks.js), entitlements of the user's own, and the
// Info.plist switches free signing can carry). Port of
// ashell/sibootx/customize.py (SideInstaller 2.6.0's `IPACustomization`).
//
// The choices are kept for the app, by its own bundle identifier (or by which
// of iLoader X's builds it is), so a newer copy of it is signed the same way.
// What an app was installed with is kept once more, by the identifier it was
// installed under: a refresh that signs it again gives the same app, whatever
// was changed on the page since.

const fs = require('fs');
const path = require('path');
const catalog = require('./catalog');
const plist = require('./plist');
const state = require('./state');
const tweaks = require('./tweaks');
const bundle = require('./sign/bundle');
const codesign = require('./sign/codesign');
const macho = require('./sign/macho');

// Each choice and what it's when nothing is changed. `version_of`: the version the IPA had when `version` was set,
// since a newer copy of the app keeps its own rather than wear the old one. `removed`: paths in the app
// ("Frameworks/Foo.framework"); `removed_dylibs`: what its executable no longer loads. `entitlements`: the picked
// file's name; `tweaks`: theirs, in the order they load.
const FIELDS = { name: '', bundle_id: '', version: '', version_of: '', icon: false, removed: [], removed_dylibs: [], appearance: '',
  minimum_os: '', files_access: false, document_browser: false, promotion: false, game_mode: false, full_screen: false,
  no_url_schemes: false, rename_translations: true, liquid_glass: '', tweaks: [], into_extensions: false, entitlements: '' };
// The ones that say how others are done, and change nothing themselves.
const HOW = ['version_of', 'rename_translations', 'into_extensions'];
const VALUES = { appearance: ['', 'Light', 'Dark'], liquid_glass: ['', 'off', 'on'] };
// Info.plist keys a switch turns on, and what the log calls it.
const SWITCHES = [['files_access', ['LSSupportsOpeningDocumentsInPlace', 'UIFileSharingEnabled'], 'shown in Files'],
  ['document_browser', ['UISupportsDocumentBrowser'], 'document browser'],
  ['promotion', ['CADisableMinimumFrameDurationOnPhone'], 'ProMotion'],
  ['game_mode', ['GCSupportsGameMode'], 'Game Mode'],
  ['full_screen', ['UIRequiresFullScreen'], 'iPad full screen']];
// An icon's files, by the name iOS looks for and their side in pixels.
const ICON = 'SibootXCustomIcon';
const ICONS = [['60x60@2x.png', 120], ['60x60@3x.png', 180], ['76x76@2x~ipad.png', 152], ['83.5x83.5@2x~ipad.png', 167]];
// The profile alone decides these: an app signed with another App ID or team than its profile names doesn't install.
const PROFILE_ONLY = ['application-identifier', 'com.apple.developer.team-identifier'];
const NAME_KEYS = ['CFBundleDisplayName', 'CFBundleName'];
const PNG = Buffer.from('\x89PNG\r\n\x1a\n', 'latin1');

class CustomizeError extends bundle.BundleError {}

const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
const kindOf = v => (Array.isArray(v) ? 'array' : v === null ? 'null' : typeof v);
const same = (a, b) => (Array.isArray(b) ? a.length === b.length && a.every((x, i) => x === b[i]) : a === b);

/** Letters, digits, hyphens and dots, as Apple allows in one. */
const isBundleId = text => /^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*$/.test(text);

/** Choices with every field there, and none but what it may hold. */
function clean(raw) {
  const out = JSON.parse(JSON.stringify(FIELDS));
  for (const [k, v] of Object.entries(plist.isDict(raw) ? raw : {})) {
    if (!has(FIELDS, k) || kindOf(v) !== kindOf(FIELDS[k]) || (VALUES[k] && !VALUES[k].includes(v))) continue;
    out[k] = Array.isArray(v) ? [...new Set(v.filter(x => typeof x === 'string'))] : typeof v === 'string' ? v.trim() : v;
  }
  if (out.bundle_id && !isBundleId(out.bundle_id)) out.bundle_id = '';
  try { out.minimum_os = bundle.validMinIos(out.minimum_os); } catch (e) { out.minimum_os = ''; }
  return out;
}

/** Whether an app signed with these comes out as it is. */
const plain = choices => Object.keys(FIELDS).every(k => HOW.includes(k) || same(choices[k], FIELDS[k]));

/** The choices for an app of this name, identifier and version: what only repeats its own is dropped, and so is a
 *  version set for another one. */
function resolved(choices, name, bundleId, version) {
  const out = { ...choices };
  if (out.name === name) out.name = '';
  if (out.bundle_id === bundleId) out.bundle_id = '';
  if (out.version === version || out.version_of !== version) out.version = '';
  if (!out.tweaks.length) out.into_extensions = false;
  return out;
}

const plural = (what, n) => `${n} ${what}${n === 1 ? '' : 's'}`;

/** What the choices change, in a few words for the Install tab. */
function inWords(c) {
  const leftOut = c.removed.length + c.removed_dylibs.length;
  const switched = ['appearance', 'minimum_os', 'no_url_schemes', 'liquid_glass', ...SWITCHES.map(([k]) => k)].filter(k => c[k]).length;
  return [['name', c.name], ['identifier', c.bundle_id], ['version', c.version], ['icon', c.icon], [plural('tweak', c.tweaks.length), c.tweaks.length],
    [leftOut + ' left out', leftOut], ['entitlements', c.entitlements], [plural('setting', switched), switched]].filter(([, on]) => on)
    .map(([w]) => w).join(', ');
}

const safe = text => text.replace(/[^A-Za-z0-9.-]/g, '_') || 'app';
/** A picked file's name, as one siboot X can keep it under. */
// eslint-disable-next-line no-control-regex
const fileName = name => name.slice(name.lastIndexOf('/') + 1).replace(/[\0-\x1f/\\]/g, '_').replace(/^\.+/, '').slice(-120) || 'tweak';

function entitlementsIn(data) {
  try { const found = plist.loads(data); return plist.isDict(found) && Object.keys(found).length ? found : null; } catch (e) { return null; }
}

/** The choices for one app: a folder of `choices.json` and what was picked for them: the icon at each size, the
 *  entitlements file, and the tweaks. */
class Kept {
  constructor(name) { this.folder = state.path(path.join('customize', name)); }
  path(...names) { return path.join(this.folder, ...names); }

  choices() {
    try { return clean(JSON.parse(fs.readFileSync(this.path('choices.json'), 'utf8'))); } catch (e) { return clean({}); }
  }

  /** Keeps the choices, and forgets the app once they change nothing. */
  save(choices) {
    choices = clean(choices);
    if (plain(choices) && HOW.every(k => k === 'version_of' || choices[k] === FIELDS[k])) { this.forget(); return; }
    for (const name of this.tweakFiles()) if (!choices.tweaks.includes(name)) fs.unlinkSync(this.path('tweaks', name));
    state.writePrivate(this.path('choices.json'), JSON.stringify(choices, null, 2));
  }

  change(patch) { this.save({ ...this.choices(), ...patch }); }
  forget() { state.removeTree(this.folder); }

  read(...names) { try { return fs.readFileSync(this.path(...names)); } catch (e) { return null; } }
  drop(name) { try { fs.unlinkSync(this.path(name)); } catch (e) { /* none */ } }

  tweakFiles() { try { return fs.readdirSync(this.path('tweaks')).filter(n => !n.startsWith('.')); } catch (e) { return []; } }

  /** [name, bytes] of the ones kept, in the order they load. */
  tweaks() { return this.choices().tweaks.map(n => [n, this.read('tweaks', fileName(n))]).filter(([, data]) => data !== null); }

  /** Keeps the file at `from` as the tweak `name`, loaded last; one of the same name gives way. */
  addTweak(name, from) {
    name = fileName(name);
    fs.mkdirSync(this.path('tweaks'), { recursive: true });
    fs.renameSync(from, this.path('tweaks', name));
    this.change({ tweaks: this.choices().tweaks.filter(n => n !== name).concat([name]) });
  }

  hasIcon() { return fs.existsSync(this.path('icon-180.png')); }
  icon(side = 180) { return this.choices().icon ? this.read(`icon-${side}.png`) : null; }

  /** `pictures`: a PNG by its side in pixels, one for each of ICONS; {} for the app's own again. */
  setIcon(pictures) {
    const any = Object.keys(pictures).length > 0;
    for (const [, side] of any ? ICONS : []) {
      const data = pictures[side] || Buffer.alloc(0);
      if (data.length < 24 || !data.subarray(0, 8).equals(PNG) || data.readUInt32BE(16) !== side || data.readUInt32BE(20) !== side) {
        throw new CustomizeError("That picture couldn't be made into an icon.");
      }
    }
    for (const [, side] of ICONS) {
      if (any) state.writePrivate(this.path(`icon-${side}.png`), pictures[side]); else this.drop(`icon-${side}.png`);
    }
    this.change({ icon: any });
  }

  entitlements() { return this.choices().entitlements ? entitlementsIn(this.read('entitlements.plist') || Buffer.alloc(0)) : null; }

  /** A file of entitlements, or the profile's alone again with no name. */
  setEntitlements(name, data) {
    if (name) {
      if (!entitlementsIn(data)) throw new CustomizeError(`${name} isn't a list of entitlements.`);
      state.writePrivate(this.path('entitlements.plist'), data);
    } else this.drop('entitlements.plist');
    this.change({ entitlements: name });
  }

  /** The same choices for `other`, in place of its own. */
  copyTo(other) {
    other.forget();
    const choices = this.choices();
    if (plain(choices)) return;
    const files = [['entitlements.plist'], ...ICONS.map(([, side]) => [`icon-${side}.png`]), ...choices.tweaks.map(n => ['tweaks', fileName(n)])];
    for (const names of files) {
      const data = this.read(...names);
      if (data !== null) state.writePrivate(other.path(...names), data);
    }
    state.writePrivate(other.path('choices.json'), JSON.stringify(choices, null, 2));
  }
}

/** The choices for an app by its own identifier; one of SideInstaller's builds has its own, whichever channel or file
 *  it comes from. */
const ofApp = (bundleId, build = null) => new Kept(build ? 'build-' + build : 'app-' + safe(bundleId));
/** What the app installed as `bundleId` was signed with. */
const ofInstalled = bundleId => new Kept('installed-' + safe(bundleId));

/** An entitlement's value, for the page. */
function told(v) {
  if (Array.isArray(v)) return v.length && v.every(x => typeof x === 'string') ? v.join(', ') : plural('item', v.length);
  if (Buffer.isBuffer(v)) return v.length + ' bytes';
  if (plist.isDict(v)) return plural('key', Object.keys(v).length);
  return v instanceof plist.Real ? String(v.value) : v instanceof Date ? v.toISOString() : String(v);
}

// ------------------------------------------------------- What an IPA holds

const shownPng = data => 'data:image/png;base64,' + data.toString('base64');

/** The biggest PNG of an icon's name: "AppIcon60x60" is there as AppIcon60x60@2x.png, @3x, ~ipad… `loose`: any that
 *  starts with it, for an asset catalog's name. */
function picture(z, files, base, loose = false) {
  const stem = base.toLowerCase().endsWith('.png') ? base.slice(0, -4) : base;
  if (!stem) return '';
  const fits = [...files].filter(([p, i]) => !p.includes('/') && p.startsWith(stem) && p.toLowerCase().endsWith('.png') &&
    (loose || '@~.'.includes(p[stem.length])) && i.fileSize < 2 << 20).map(([, i]) => i);
  for (const info of fits.sort((a, b) => b.fileSize - a.fileSize)) {
    const data = z.read(info);
    if (data.subarray(0, 8).equals(PNG)) return shownPng(data);
  }
  return '';
}

/** What the Customize page shows of the IPA at `p`, read without unpacking it: the app's own values, its icon and the
 *  other icons it has as PNGs, what's in Frameworks/, PlugIns/ and Extensions/, and the libraries its executable loads
 *  from inside the app. */
async function contents(p) {
  const peek = bundle.peek(p), z = bundle.archive(p);
  try {
    const plistName = bundle.mainInfoName(z.namelist()), root = plistName.slice(0, -'Info.plist'.length);
    const info = plist.loads(z.read(plistName));
    const files = new Map(z.infolist().filter(i => i.filename.startsWith(root) && !i.isDir()).map(i => [i.filename.slice(root.length), i]));
    const dict = v => (plist.isDict(v) ? v : {}), strings = v => (Array.isArray(v) ? v.filter(x => typeof x === 'string') : []);
    const icons = dict(info.CFBundleIcons), primary = dict(icons.CFBundlePrimaryIcon);
    const own = [...strings(primary.CFBundleIconFiles).reverse(), ...strings(info.CFBundleIconFiles), info.CFBundleIconFile];
    const first = (names, loose) => {
      for (const n of names) { const found = typeof n === 'string' && picture(z, files, n, loose); if (found) return found; }
      return '';
    };
    const icon = first(own) || first([primary.CFBundleIconName, 'AppIcon'], true), others = [], alternate = dict(icons.CFBundleAlternateIcons);
    for (const name of Object.keys(alternate).sort(bundle.byCodePoint).slice(0, 60)) {
      const shown = first(strings(dict(alternate[name]).CFBundleIconFiles).reverse());
      if (shown) others.push({ name, icon: shown });
    }
    const listed = (folder, only = '') => {
      const sizes = new Map();
      for (const [f, i] of files) {
        const top = f.startsWith(folder + '/') ? f.slice(folder.length + 1).split('/')[0] : '';
        if (top && top.endsWith(only)) sizes.set(top, (sizes.get(top) || 0) + i.fileSize);
      }
      return [...sizes.keys()].sort((a, b) => bundle.byCodePoint(a.toLowerCase(), b.toLowerCase()))
        .map(n => ({ path: `${folder}/${n}`, size: sizes.get(n) }));
    };
    let loads = [];
    const executable = files.get(info.CFBundleExecutable);
    if (executable) {
      const f = z.open(executable);
      try { loads = macho.dylibs((await codesign.firstHead(f, executable.fileSize))[0]); } finally { f.close(); }
    }
    return { name: peek.name, bundle_id: peek.id, version: peek.version, minimum_os: peek.minimumOs, icon, icons: others,
      frameworks: listed('Frameworks'), plugins: [...listed('PlugIns'), ...listed('Extensions', '.appex')],
      dylibs: loads.filter(l => !l.startsWith('/')), system: loads.filter(l => l.startsWith('/')).length,
      url_schemes: Array.isArray(info.CFBundleURLTypes) && info.CFBundleURLTypes.length > 0 };
  } finally { z.close(); }
}

// ------------------------------------------------------ Changing the app

/** Changes the app in `ipa` (a bundle.Ipa) as `kept` says, before it's signed: [what it changed, for the log; the
 *  entitlements to sign it with as well, or null]. Nothing is asked of Apple before this has gone well. */
async function apply(ipa, kept) {
  const main = ipa.mainApp(), c = resolved(kept.choices(), main.name, main.id, main.version);
  if (plain(c)) return [[], null];
  const info = { ...main.info }, done = [];
  for (const p of c.removed) {      // first, so nothing below changes what goes
    const its = p.replace(/^\/+|\/+$/g, '');
    if (its && !its.split('/').includes('..') && ipa.remove(main.dir + '/' + its)) done.push('removed ' + p);
  }
  if (c.bundle_id) {
    const moved = moveIdentifiers(ipa, main, c.bundle_id);
    info.CFBundleIdentifier = c.bundle_id;
    done.push(`identifier ${main.id} → ${c.bundle_id}${moved ? ` (and ${plural('extension', moved)})` : ''}`);
  }
  if (c.name) {
    for (const k of NAME_KEYS) info[k] = c.name;
    done.push('name → ' + c.name);
    const renamed = c.rename_translations ? renameTranslations(ipa, main.dir, c.name) : 0;
    if (renamed) done.push('name written over ' + plural('translation', renamed));
  }
  if (c.version) {
    info.CFBundleShortVersionString = info.CFBundleVersion = c.version;
    done.push('version → ' + c.version);
  }
  if (c.icon) { newIcon(ipa, main.dir, info, kept); done.push('new icon'); }
  if (c.appearance) { info.UIUserInterfaceStyle = c.appearance; done.push('appearance → ' + c.appearance); }
  if (c.minimum_os) {
    info.MinimumOSVersion = c.minimum_os;
    const lowered = lowerExtensions(ipa, main, c.minimum_os);
    done.push(`minimum iOS → ${c.minimum_os}${lowered ? ` (and ${plural('extension', lowered)})` : ''}`);
  }
  for (const [key, names, what] of SWITCHES) {
    if (!c[key]) continue;
    for (const n of names) info[n] = true;
    done.push(what);
  }
  if (c.no_url_schemes && has(info, 'CFBundleURLTypes')) { delete info.CFBundleURLTypes; done.push('URL schemes removed'); }
  // A list of devices keeps the app off any iPhone it doesn't name; Feather drops it every time.
  if (has(info, 'UISupportedDevices')) { delete info.UISupportedDevices; done.push('device list removed'); }
  const executable = main.dir + '/' + main.executable, glass = c.liquid_glass;
  if (c.removed_dylibs.length || glass === 'on') {
    const loaded = macho.dylibs(await codesign.firstSlice(ipa.files.get(executable).data));
    ipa.changeBinary(executable, { remove: c.removed_dylibs, sdk: glass === 'on' ? 26 : null });
    for (const p of c.removed_dylibs) if (loaded.includes(p)) done.push('no longer loads ' + p);
  }
  if (glass) { info.UIDesignRequiresCompatibility = glass === 'off'; done.push('Liquid Glass ' + glass); }
  ipa.writeInfo(main.dir, info);
  done.push(...tweaks.inject(ipa, main, kept.tweaks(), c.into_extensions));
  const extra = kept.entitlements();
  if (extra) done.push('the entitlements in ' + c.entitlements);
  return [done, extra];
}

/** Lowers the minimum iOS of what's inside the app where it's higher, or its extensions would stay off on the iOS it now
 *  runs on; how many were. */
function lowerExtensions(ipa, main, minimum) {
  let count = 0;
  for (const b of ipa.bundles()) {
    const now = b.info.MinimumOSVersion;
    if (b.dir === main.dir || b.kind === bundle.FRAMEWORK || typeof now !== 'string' ||
        bundle.compareKeys(bundle.versionKey(now), bundle.versionKey(minimum)) <= 0) continue;
    ipa.writeInfo(b.dir, { ...b.info, MinimumOSVersion: minimum });
    count++;
  }
  return count;
}

/** Moves every app and extension inside the app from under its old identifier to `to`, with the keys that name the app
 *  they belong to; how many moved. */
function moveIdentifiers(ipa, main, to) {
  const old = main.id;
  let count = 0;
  const moved = v => (typeof v === 'string' && (v === old || v.startsWith(old + '.')) ? to + v.slice(old.length) : v);
  for (const b of ipa.bundles()) {
    if (b.dir === main.dir || b.kind === bundle.FRAMEWORK) continue;
    const info = { ...b.info };
    let changed = false;
    const set = (o, k, v) => { if (o[k] !== v) { o[k] = v; changed = true; } };
    for (const key of ['CFBundleIdentifier', 'WKCompanionAppBundleIdentifier']) if (has(info, key)) set(info, key, moved(info[key]));
    if (plist.isDict(info.NSExtension)) {
      const extension = { ...info.NSExtension };
      if (plist.isDict(extension.NSExtensionAttributes) && has(extension.NSExtensionAttributes, 'WKAppBundleIdentifier')) {
        const attributes = { ...extension.NSExtensionAttributes };
        set(attributes, 'WKAppBundleIdentifier', moved(attributes.WKAppBundleIdentifier));
        extension.NSExtensionAttributes = attributes;
      }
      const group = extension.NSExtensionFileProviderDocumentGroup;
      if (typeof group === 'string') set(extension, 'NSExtensionFileProviderDocumentGroup', group.split(old).join(to));
      info.NSExtension = extension;
    }
    if (!changed) continue;
    if (info.CFBundleIdentifier !== b.id) count++;
    ipa.writeInfo(b.dir, info);
  }
  return count;
}

// A name's line in a .strings file that's text: `"CFBundleDisplayName" = "Maps";`
const NAME_LINE = new RegExp(`("?)(${NAME_KEYS.join('|')})\\1(\\s*=\\s*)("(?:[^"\\\\]|\\\\[^\\n])*"|[^\\s;"=]+)`, 'g');

/** An InfoPlist.strings with the app's name in it replaced, as the plist or the text it is; null when it names none. */
function renameStrings(data, name) {
  if (/^(bplist00|<\?xml)/.test(data.toString('latin1', 0, 8))) {
    let table;
    try { table = plist.loads(data); } catch (e) { return null; }
    const keys = plist.isDict(table) ? NAME_KEYS.filter(k => has(table, k)) : [];
    for (const k of keys) table[k] = name;
    return keys.length ? plist.dumps(table, { binary: true }) : null;
  }
  const decoded = bundle.decodeStrings(data);
  if (!decoded) return null;
  const [text, encoding, bom] = decoded, quoted = `"${name.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  let count = 0;
  const out = text.replace(NAME_LINE, (_, q, key, equals) => { count++; return q + key + q + equals + quoted; });
  return count ? Buffer.concat([bom, bundle.encodeStrings(out, encoding)]) : null;
}

/** Writes the name over the one in each translation, which the Home Screen shows ahead of the app's own; how many had
 *  one. */
function renameTranslations(ipa, app, name) {
  let count = 0;
  for (const p of [...ipa.files.keys()]) {
    if (!p.startsWith(app + '/') || !p.endsWith('.lproj/InfoPlist.strings') || p.split('/').length !== app.split('/').length + 2) continue;
    const data = renameStrings(ipa.read(p), name);
    if (data !== null) { ipa.put(p, data, ipa.files.get(p).mode); count++; }
  }
  // Newer builds can keep every language in one table.
  const table = app + '/InfoPlist.loctable';
  if (!ipa.files.has(table)) return count;
  let languages;
  try { languages = plist.loads(ipa.read(table)); } catch (e) { return count; }
  const named = Object.values(languages).filter(v => plist.isDict(v) && NAME_KEYS.some(k => has(v, k)));
  for (const strings of named) for (const k of NAME_KEYS) if (has(strings, k)) strings[k] = name;
  if (named.length) ipa.put(table, plist.dumps(languages, { binary: true }), ipa.files.get(table).mode);
  return count + named.length;
}

/** The icon's files, and the keys that point at them. Its name matches nothing in the asset catalog, so iOS takes the
 *  files; the app's alternate icons stay. */
function newIcon(ipa, app, info, kept) {
  for (const [name, side] of ICONS) {
    const data = kept.icon(side);
    if (data === null) throw new CustomizeError('The icon picked for it is gone. Pick it again.');
    ipa.put(`${app}/${ICON}${name}`, data);
  }
  const phone = [ICON + '60x60'], pad = [ICON + '60x60', ICON + '76x76', ICON + '83.5x83.5'];
  for (const [key, files] of [['CFBundleIcons', phone], ['CFBundleIcons~ipad', pad]]) {
    info[key] = { ...(plist.isDict(info[key]) ? info[key] : {}), CFBundlePrimaryIcon: { CFBundleIconFiles: files, CFBundleIconName: ICON } };
  }
}

/** `extra`'s entitlements over the profile's `base`, but for its App ID and team. A team in front of a value becomes
 *  this one: Xcode's $(AppIdentifierPrefix), or another team's, as in a file taken from someone else's app. One the
 *  profile doesn't grant stops the app installing, which is the user's to weigh. */
function mergeEntitlements(base, extra, team) {
  const ours = v => {
    if (typeof v === 'string') {
      return v.split('$(AppIdentifierPrefix)').join(team + '.').split('$(TeamIdentifierPrefix)').join(team + '.')
        .replace(/^[A-Z0-9]{10}\.(?=.)/, () => team + '.');
    }
    if (Array.isArray(v)) return v.map(ours);
    return plist.isDict(v) ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, ours(x)])) : v;
  };
  return { ...base, ...Object.fromEntries(Object.entries(extra).filter(([k]) => !PROFILE_ONLY.includes(k)).map(([k, v]) => [k, ours(v)])) };
}

// ------------------------------------------------------ The Customize page

function fromBase64(text) {
  const t = typeof text === 'string' ? text : '!';
  return /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(t) ? Buffer.from(t, 'base64') : null;
}

const markOf = p => { const s = fs.statSync(p); return `${s.size} ${s.mtimeMs}`; };

/** The Customize page's hand in an app.App. `key` says which app: "custom" (the IPA picked), or one of iLoader X's
 *  builds, whose choices are kept apart from any other app's. */
class Editor {
  constructor(app) {
    this.app = app;
    this.last = null;           // [path, its size and time, contents] of the IPA read last
    this.tweaks = new Map();    // path -> [its size and time, tweaks.summary, which unpacks it]
    this.words = new Map();     // key -> [which app, what its choices change], for the page's state
  }

  /** The choices `key` is installed with. */
  kept(key) {
    if (key !== catalog.CUSTOM) return ofApp('', key);
    const { custom } = this.app.i;
    if (!custom) throw new CustomizeError('Choose an IPA first.');
    return ofApp(custom.bundle_id, custom.recognized);
  }

  /** {key: what its choices change, in words}, for the page's state. */
  changed() {
    const out = {};
    for (const key of catalog.ALL) {
      const custom = key === catalog.CUSTOM ? this.app.i.custom : null;
      if (key === catalog.CUSTOM && !custom) continue;
      const its = custom ? JSON.stringify([custom.bundle_id, custom.name, custom.version]) : '';
      if (!this.words.has(key) || this.words.get(key)[0] !== its) {
        let choices = this.kept(key).choices();
        if (custom) choices = resolved(choices, custom.name, custom.bundle_id, custom.version);
        this.words.set(key, [its, inWords(choices)]);
      }
      if (this.words.get(key)[1]) out[key] = this.words.get(key)[1];
    }
    return out;
  }

  /** The IPA `key` would be installed from, or else any copy of that build kept; null when there's none yet. */
  ipa(key) {
    if (key === catalog.CUSTOM) {
      const { custom } = this.app.i;
      return custom && fs.existsSync(custom.path) ? custom.path : null;
    }
    const c = this.app.choiceNow();
    if (c.build === key) {
      const p = catalog.keptPath(key, c.channel, c.version ? c.version.version : null);
      if (catalog.kept(p)) return p;
    }
    const any = catalog.allKept().find(([, k]) => k.build === key);
    return any ? any[0] : null;
  }

  async contents(p) {
    const mark = markOf(p);
    if (!this.last || this.last[0] !== p || this.last[1] !== mark) this.last = [p, mark, await contents(p)];
    return this.last[2];
  }

  /** What the page shows: the app's own values and what's changed in it. With no IPA yet, only that (`missing`):
   *  siboot X gets the build first (`fetch`). */
  async open(key) {
    const p = this.ipa(key);
    if (!p) return { missing: true };
    return { ...this.now(key), contents: await this.contents(p), file: path.basename(p), icon_sides: ICONS.map(([, side]) => side) };
  }

  now(key) {
    const kept = this.kept(key), choices = kept.choices(), icon = kept.icon(), entitlements = kept.entitlements() || {};
    return { choices, tweaks: choices.tweaks.map(name => {
      try { return { ...this.summary(name, kept.path('tweaks', fileName(name))), name }; } catch (e) { return { name, error: e.message }; }
    }), icon: icon ? shownPng(icon) : '',
    entitlements: Object.keys(entitlements).sort(bundle.byCodePoint).map(k => [k, told(entitlements[k])]) };
  }

  /** What the tweak in the file at `p` does to an app, read once. */
  summary(name, p) {
    const mark = markOf(p), known = this.tweaks.get(p);
    if (known && known[0] === mark) return known[1];
    const its = tweaks.summary(name, fs.readFileSync(p));
    this.tweaks.set(p, [mark, its]);
    return its;
  }

  /** Not while an install reads them. */
  change(key, change) {
    if (this.app.i.run.running) throw new CustomizeError('Wait for the install to end first.');
    change(this.kept(key));
    this.words.delete(key);
    return this.now(key);
  }

  /** Changes some of the choices. The version is remembered with the one it replaces. */
  async set(key, patch) {
    patch = Object.fromEntries(Object.entries(patch).filter(([k]) => has(FIELDS, k) && !['icon', 'entitlements', 'version_of'].includes(k)));
    if (patch.bundle_id && !isBundleId(String(patch.bundle_id).trim())) {
      throw new CustomizeError('An identifier has only letters, digits, hyphens and dots.');
    }
    if (typeof patch.minimum_os === 'string') {
      try { bundle.validMinIos(patch.minimum_os); } catch (e) { throw new CustomizeError(e.message); }
    }
    const p = this.ipa(key);
    if (patch.version && p) patch.version_of = (await this.contents(p)).version;
    return this.change(key, kept => kept.change(patch));
  }

  /** `pictures`: {side in pixels: a PNG in base64}, or none for the app's own icon. */
  setIcon(key, pictures) {
    const data = {};
    for (const [side, v] of Object.entries(pictures)) {
      data[side] = fromBase64(v);
      if (!data[side]) throw new CustomizeError("That picture couldn't be made into an icon.");
    }
    return this.change(key, kept => kept.setIcon(data));
  }

  setEntitlements(key, name, data) {
    const raw = fromBase64(data);
    if (!raw) throw new CustomizeError("The file wasn't received whole.");
    return this.change(key, kept => kept.setEntitlements(name ? fileName(name) : '', raw));
  }

  /** Refuses what's no tweak. */
  addTweak(key, name, p) {
    name = fileName(name);
    this.summary(name, p);
    const read = this.tweaks.get(p);
    this.tweaks.delete(p);
    return this.change(key, kept => {
      kept.addTweak(name, p);
      this.tweaks.set(kept.path('tweaks', name), read);       // moved there, it has the same size and time
    });
  }

  reset(key) { return this.change(key, kept => kept.forget()); }

  /** Gets the build to customize, as an install would. */
  async fetch(key) {
    const c = this.app.choiceNow();
    if (key === catalog.CUSTOM || c.build !== key) throw new CustomizeError('Pick it on the Install tab first.');
    await this.app.getBuild(key, c, this.app.ios());
    return '';
  }
}

module.exports = { FIELDS, SWITCHES, ICON, ICONS, PNG, CustomizeError, clean, plain, resolved, inWords, Kept, ofApp, ofInstalled, told, contents, apply,
  mergeEntitlements, Editor };
