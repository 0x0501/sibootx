'use strict';
// Puts tweaks into an app before it's signed: each library is copied into the
// app's Frameworks folder, and the app's executable made to load it. Port of
// ashell/sibootx/tweaks.py (SideInstaller's `TweakInjector`, after Feather's).
//
// A tweak comes as a .dylib, as a .deb package, or as a .framework in a .zip
// (a page can't be handed a folder; the Files app's Compress makes one). A
// package's tweak libraries (`Library/MobileSubstrate/DynamicLibraries`,
// rootless or not) are loaded, and its other libraries and frameworks only
// come along for them to use.
//
// Tweaks hook with Substrate, which isn't on an iPhone that isn't jailbroken.
// ElleKit, which offers the same functions (and libhooker's), is added as
// `CydiaSubstrate.framework` for those that need it. The jailbreak paths
// tweaks look for it at, and for libraries that came along, are pointed inside
// the app.

const plist = require('./plist');
const deb = require('./deb');
const resources = require('./resources');
const bundle = require('./sign/bundle');
const codesign = require('./sign/codesign');
const macho = require('./sign/macho');
const { ZipReader } = require('./sign/zip');

const ELLEKIT = 'CydiaSubstrate.framework';
const SUBSTRATE = '@rpath/CydiaSubstrate.framework/CydiaSubstrate';
const SUBSTRATE_LIBRARIES = ['libsubstrate.dylib', 'libellekit.dylib', 'libhooker.dylib'];
// The paths tweaks load Substrate (or ElleKit, or libhooker) from, on rootful and rootless jailbreaks.
const SUBSTRATE_PATHS = new Set([SUBSTRATE, ...SUBSTRATE_LIBRARIES.map(n => '@rpath/' + n)]);
for (const root of ['', '/var/jb']) {
  SUBSTRATE_PATHS.add(root + '/Library/Frameworks/CydiaSubstrate.framework/CydiaSubstrate');
  for (const n of SUBSTRATE_LIBRARIES) SUBSTRATE_PATHS.add(root + '/usr/lib/' + n);
}
// Where a package keeps the libraries it has the app load.
const TWEAK_FOLDERS = ['Library/MobileSubstrate/DynamicLibraries', 'usr/lib/TweakInject'];

class TweakError extends bundle.BundleError {}

const sorted = list => [...list].sort(bundle.byCodePoint);
const leaf = p => p.slice(p.lastIndexOf('/') + 1);

/** A library or a folder a tweak brings: `files` by their path in it, a library's own bytes under ''. */
class Item {
  constructor(name, files) { this.name = name; this.files = files; this.binary = files.has('') ? '' : this.executable(); }

  /** A framework's Mach-O, as its Info.plist names it, or by its own name. */
  executable() {
    let name;
    try { name = plist.loads(this.files.get('Info.plist')).CFBundleExecutable; } catch (e) { /* none */ }
    if (typeof name !== 'string') name = this.name.slice(0, this.name.lastIndexOf('.'));
    return this.files.has(name) ? name : null;
  }

  /** Its Mach-O's path under Frameworks/, as what loads it names it. */
  path() { return this.binary === null ? null : this.name + (this.binary ? '/' + this.binary : ''); }
}

/** `load`: libraries the app is made to load; `libraries`: ones they use, copied in but not loaded; `bundles`:
 *  resource folders, copied to the app's root, where Feather puts them. */
class Contents { constructor() { this.load = []; this.libraries = []; this.bundles = []; } }

const items = found => sorted(found.keys()).map(name => new Item(name, found.get(name)));
function into(found, name, path, data) {
  if (!found.has(name)) found.set(name, new Map());
  found.get(name).set(path, data);
}

/** What's directly in `folder` and named `*.kind`: an Item each, by name. */
function inFolder(files, folder, kind) {
  const found = new Map(), prefix = folder ? folder + '/' : '';
  for (const [path, data] of files) {
    if (!path.startsWith(prefix)) continue;
    const rest = path.slice(prefix.length), cut = rest.indexOf('/'), top = cut < 0 ? rest : rest.slice(0, cut);
    if (top.toLowerCase().endsWith('.' + kind) && !top.startsWith('.')) into(found, top, cut < 0 ? '' : rest.slice(cut + 1), data);
  }
  return items(found);
}
const libraries = (files, folder) => inFolder(files, folder, 'dylib').filter(i => i.binary === '');

/** Every .bundle under `folder`, not looking inside one. */
function bundlesUnder(files, folder) {
  const found = new Map();
  for (const [path, data] of files) {
    if (!path.startsWith(folder + '/')) continue;
    const parts = path.slice(folder.length + 1).split('/'), at = parts.slice(0, -1).findIndex(p => p.endsWith('.bundle'));
    if (at >= 0) into(found, parts[at], parts.slice(at + 1).join('/'), data);
  }
  return items(found);
}

function packaged(files) {
  const found = new Contents();
  // Rootful packages install at /, rootless ones under /var/jb.
  for (const root of ['', 'var/jb/']) {
    for (const folder of TWEAK_FOLDERS) found.load.push(...libraries(files, root + folder));
    found.libraries.push(...inFolder(files, root + 'Library/Frameworks', 'framework').filter(i => i.name !== ELLEKIT),
      ...libraries(files, root + 'usr/lib').filter(i => !SUBSTRATE_LIBRARIES.includes(i.name)));
    found.bundles.push(...bundlesUnder(files, root + 'Library/Application Support'));
  }
  if (!found.load.length) {     // a package of frameworks alone is loaded as it is
    found.load = found.libraries.filter(i => i.name.toLowerCase().endsWith('.framework'));
    found.libraries = found.libraries.filter(i => !found.load.includes(i));
  }
  return found;
}

/** A .zip's frameworks and libraries, wherever they are in it. */
function zipped(data) {
  const files = new Map();
  try {
    const z = new ZipReader(data);
    for (const info of z.infolist()) {
      const name = info.filename.replace(/^\/+|\/+$/g, '');
      if (info.isDir() || name.split('/').includes('..') || name.startsWith('__MACOSX/') || leaf(name) === '.DS_Store' ||
        ((info.externalAttr >>> 16) & 0o170000) === 0o120000) continue;
      const body = z.read(info);
      if (leaf(name).startsWith('._') && body.subarray(0, 4).equals(bundle.APPLE_DOUBLE)) continue;
      files.set(name, body);
    }
  } catch (e) { throw new deb.DebError(`it can't be read (${e.message})`); }
  const found = new Contents(), folders = new Set(['']);
  for (const p of files.keys()) for (let f = p; f.includes('/');) { f = f.slice(0, f.lastIndexOf('/')); folders.add(f); }
  const depth = f => f.split('/').length - (f ? 0 : 1);
  for (const folder of sorted(folders).sort((a, b) => depth(a) - depth(b))) {
    if (folder.split('/').some(part => /\.(framework|bundle)$/i.test(part))) continue;
    for (const item of [...inFolder(files, folder, 'framework'), ...libraries(files, folder)]) {
      if (item.name !== ELLEKIT && !found.load.some(i => i.name === item.name)) found.load.push(item);
    }
    for (const item of inFolder(files, folder, 'bundle')) if (!found.bundles.some(b => b.name === item.name)) found.bundles.push(item);
  }
  return found;
}

/** What the tweak file `name` holds, by what it is: a .deb, a .zip, or a library. */
function contents(name, data) {
  let found;
  try {
    if (data.subarray(0, 8).equals(deb.MAGIC)) found = packaged(deb.files(data));
    else if (data.subarray(0, 4).toString('latin1') === 'PK\x03\x04') found = zipped(data);
    else if (codesign.isMacho(data)) {
      found = new Contents();
      found.load = [new Item(name.toLowerCase().endsWith('.dylib') ? name : name + '.dylib', new Map([['', data]]))];
    } else throw new TweakError(`${name} isn't a .deb, a .dylib or a zipped .framework.`);
  } catch (e) {
    if (e instanceof deb.DebError) throw new TweakError(`Couldn't unpack ${name}: ${e.message}.`);
    throw e;
  }
  if (!found.load.some(i => i.binary !== null)) throw new TweakError(`${name} has no tweak library in it.`);
  return found;
}

/** Whether `path` is one only a jailbroken iPhone has. */
const jailbreak = path => ['/var/jb/', '/Library/', '/usr/lib/TweakInject/', '/usr/local/'].some(p => path.startsWith(p));

/** What `path` would be called in Frameworks/: "X.framework/X" for a framework, the file's name for a library. */
function insideName(path) {
  const parts = path.split('/');
  return parts.slice(parts.length > 1 && parts[parts.length - 2].endsWith('.framework') ? -2 : -1).join('/');
}

/** An item's Mach-O, its arm64 slice alone. */
function arm64(item) {
  const data = macho.arm64(item.files.get(item.binary));
  if (!data) throw new TweakError(`${item.name} isn't built for this iPhone (arm64).`);
  return data;
}

/** What a tweak does to an app, for the page: the libraries it has the app load, how many more it brings, whether it
 *  needs ElleKit, and the jailbreak libraries it loads that it doesn't bring. */
function summary(name, data) {
  const found = contents(name, data), its = [...found.load, ...found.libraries].filter(i => i.binary !== null);
  const brought = new Set(its.map(i => i.path())), missing = new Set();
  let needs = false;
  for (const item of its) {
    for (const path of macho.dylibs(codesign.headOf(arm64(item)))) {
      if (SUBSTRATE_PATHS.has(path)) needs = true;
      else if (jailbreak(path) && !brought.has(insideName(path))) missing.add(leaf(path));
    }
  }
  return { loads: found.load.map(i => i.name), libraries: found.libraries.length, substrate: needs, missing: sorted(missing) };
}

/** Copies `tweaks` ([name, bytes] each) into the app `main` of `ipa` and makes it load them; its extensions too with
 *  `intoExtensions`. What it did, for the log. */
function inject(ipa, main, tweaks, intoExtensions) {
  if (!tweaks.length) return [];
  const frameworks = main.dir + '/Frameworks/', done = [], loads = new Set(), binaries = new Set();

  const place = (item, folder) => {
    ipa.remove(folder + item.name);
    for (const [path, body] of item.files) {
      const its = path === item.binary;
      ipa.put(folder + item.name + (path ? '/' + path : ''), !codesign.isMacho(body) ? body : its ? arm64(item) : macho.arm64(body) || body,
        its ? 0o755 : 0o644);
    }
  };

  for (const [name, data] of tweaks) {
    const found = contents(name, data);
    for (const item of [...found.load, ...found.libraries]) {
      place(item, frameworks);
      if (item.binary === null) continue;
      binaries.add(frameworks + item.path());
      if (found.load.includes(item)) loads.add('@rpath/' + item.path());
    }
    for (const item of found.bundles) place(item, main.dir + '/');
    done.push('added tweak ' + name);
  }

  // Jailbreak paths become paths inside the app.
  let needs = false;
  for (const binary of binaries) {
    const its = leaf(binary), moved = [];
    ipa.changeBinary(binary, { repoint: path => {
      let to;
      if (SUBSTRATE_PATHS.has(path)) { needs = true; to = SUBSTRATE; } else if (jailbreak(path) || /^(@rpath\/|\/usr\/lib\/)/.test(path)) {
        if (!ipa.files.has(frameworks + insideName(path))) {
          if (jailbreak(path)) done.push(`${its} loads ${path}, which no tweak added`);
          return null;
        }
        to = '@rpath/' + insideName(path);
      } else return null;
      if (to !== path) moved.push(path);
      return to;
    } });
    if (moved.length) done.push(`${its} now finds ${moved.join(', ')} inside the app`);
  }
  if (needs) {
    if ([...ipa.files.keys()].some(p => p.startsWith(frameworks + ELLEKIT + '/'))) done.push("kept the app's own " + ELLEKIT);
    else { addEllekit(ipa, frameworks + ELLEKIT); done.push('added ElleKit as ' + ELLEKIT); }
  }

  // The app loads them, last in its load order.
  const add = [...loads];
  ipa.changeBinary(main.dir + '/' + main.executable, { rpath: '@executable_path/Frameworks', add });
  done.push(`${main.executable} loads ${add.map(p => p.slice('@rpath/'.length)).join(', ')}`);
  if (intoExtensions) {
    let count = 0;
    for (const b of ipa.bundles()) {
      if (b.kind !== bundle.EXTENSION || !['/PlugIns/', '/Extensions/'].some(f => b.dir.startsWith(main.dir + f))) continue;
      ipa.changeBinary(b.dir + '/' + b.executable, { rpath: '@executable_path/../../Frameworks', add });
      count++;
    }
    if (count) done.push(count === 1 ? '1 extension loads them too' : `${count} extensions load them too`);
  }
  return done;
}

/** ElleKit as a framework at `folder`, its license with it, which asks for that. */
function addEllekit(ipa, folder) {
  ipa.put(folder + '/CydiaSubstrate', resources.get('assets/CydiaSubstrate'), 0o755);
  ipa.put(folder + '/LICENSE.txt', resources.get('assets/ElleKit-LICENSE.txt'));
  ipa.put(folder + '/Info.plist', plist.dumps({ CFBundleDevelopmentRegion: 'en', CFBundleExecutable: 'CydiaSubstrate',
    CFBundleIdentifier: 'com.evelyneee.ellekit', CFBundleInfoDictionaryVersion: '6.0', CFBundleName: 'CydiaSubstrate', CFBundlePackageType: 'FMWK',
    CFBundleShortVersionString: '1.0', CFBundleVersion: '1', MinimumOSVersion: '15.0' }));
}

module.exports = { ELLEKIT, SUBSTRATE, SUBSTRATE_PATHS, TweakError, contents, summary, inject };
