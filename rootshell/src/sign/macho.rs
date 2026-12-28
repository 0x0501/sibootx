//! What a Mach-O loads, read and changed before it's signed (SideInstaller's
//! `MachOEditor`): the libraries it no longer loads, the ones it loads as
//! well (tweaks), the ones it finds somewhere else, a run path, and the SDK
//! it says it was built with.
//!
//! Load commands sit between the header and the first section's bytes, and
//! only point at offsets elsewhere, never at each other: they are rewritten
//! in place, and grow into the padding the linker leaves after them.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;

use super::codesign;

pub const LC_LOAD_DYLIB: u32 = 0xC;
pub const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
/// Those, and the ones re-exported, lazily loaded and loaded upward.
const LOADS: [u32; 5] = [LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, 0x8000_001F, 0x20, 0x8000_0023];
pub const LC_RPATH: u32 = 0x8000_001C;
pub const LC_BUILD_VERSION: u32 = 0x32;
const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
pub const ARM64: u32 = 0x0100_000C;
const ARM64E: u32 = 2;
const THIN: [u8; 4] = [0xCF, 0xFA, 0xED, 0xFE];
/// The most of a Mach-O's load commands siboot X reads.
const MOST_COMMANDS: usize = 4 << 20;
/// What a library that only keeps its place is pointed at: nothing is there.
const NOWHERE: &str = "/-";

fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

pub fn is_thin(data: &[u8]) -> bool {
    data.starts_with(&THIN)
}

/// (command, its bytes) of a thin 64-bit Mach-O, from its first bytes; none
/// when it's none, or its load commands aren't all there.
pub fn commands(head: &[u8]) -> Vec<(u32, &[u8])> {
    if !is_thin(head) || head.len() < 32 {
        return vec![];
    }
    let (count, end) = (le32(head, 16), 32usize.saturating_add(le32(head, 20) as usize));
    let (mut out, mut at) = (vec![], 32);
    if end > head.len() {
        return vec![];
    }
    for _ in 0..count {
        if at + 8 > end {
            return vec![];
        }
        let length = le32(head, at + 4) as usize;
        if length < 8 || length > end - at {
            return vec![];
        }
        out.push((le32(head, at), &head[at..at + length]));
        at += length;
    }
    out
}

/// The path a dylib or run path command names, at the offset it gives.
fn text(command: &[u8]) -> Option<&str> {
    if command.len() < 12 {
        return None;
    }
    let at = le32(command, 8) as usize;
    let named = command.get(at..).filter(|n| at >= 12 && !n.is_empty())?;
    std::str::from_utf8(named.split(|b| *b == 0).next()?).ok()
}

fn named_by(head: &[u8], which: &[u32]) -> Vec<String> {
    commands(head).iter().filter(|(c, _)| which.contains(c)).filter_map(|(_, c)| text(c)).map(str::to_string).collect()
}

/// The libraries it loads, in load order.
pub fn dylibs(head: &[u8]) -> Vec<String> {
    named_by(head, &LOADS)
}

pub fn rpaths(head: &[u8]) -> Vec<String> {
    named_by(head, &[LC_RPATH])
}

/// A load command: its number and size, `middle`, then `path` padded to 8.
fn named(cmd: u32, middle: &[u8], path: &str) -> Vec<u8> {
    let at = 12 + middle.len();
    let size = (at + path.len() + 1 + 7) & !7;
    let mut out: Vec<u8> = [cmd, size as u32, at as u32].iter().flat_map(|v| v.to_le_bytes()).collect();
    out.extend_from_slice(middle);
    out.extend_from_slice(path.as_bytes());
    out.resize(size, 0);
    out
}

/// A library's timestamp, current and compatibility version.
fn versions() -> Vec<u8> {
    [2u32, 0x10000, 0x10000].iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// What changes in a Mach-O's load commands.
#[derive(Default)]
pub struct Changes<'a> {
    /// Libraries it stops loading.
    pub remove: &'a [String],
    /// Another path for a library, or None.
    pub repoint: Option<&'a dyn Fn(&str) -> Option<String>>,
    /// A run path it has from now on.
    pub rpath: Option<&'a str>,
    /// Libraries it loads as well, last, so none already there changes place.
    pub add: &'a [String],
    /// The SDK it says it was built with, raised to this when lower.
    pub sdk: Option<u32>,
}

/// The thin Mach-O `data` with its load commands changed: as many bytes, the
/// same ones when nothing changes.
///
/// Symbols are bound to libraries by their place in the load order, so
/// taking out one that others follow, as zsign does, would bind theirs to
/// the wrong library: those at the end, where tweaks are injected, are taken
/// out, and one further up becomes a weak load of a path that isn't there,
/// which dyld skips, in its place.
///
/// dyld refuses a binary that names a library twice ("duplicate linked
/// dylib", for one built with a recent SDK), so where two would become the
/// same path, the second is written another way: `/./-`, `@rpath/./X`.
fn changed(data: &[u8], name: &str, c: &Changes) -> Result<Vec<u8>, String> {
    let (old, first_section) = codesign::commands_room(data)?;
    let listed = commands(data);
    let gone_by = |p: Option<&str>| p.is_some_and(|p| c.remove.iter().any(|r| r == p));
    let loads: Vec<usize> = (0..listed.len()).filter(|i| LOADS.contains(&listed[*i].0)).collect();
    let gone: HashSet<usize> = loads.iter().rev().copied().take_while(|i| gone_by(text(listed[*i].1))).collect();
    // Each library that stays: its path now, and from now on.
    let paths: BTreeMap<usize, (&str, String)> = loads.iter().filter(|i| !gone.contains(i)).filter_map(|i| {
        let path = text(listed[*i].1)?;
        let after = if gone_by(Some(path)) { NOWHERE.into() } else { c.repoint.and_then(|r| r(path)).unwrap_or_else(|| path.into()) };
        Some((*i, (path, after)))
    }).collect();
    let mut taken: HashSet<String> = paths.values().filter(|(now, after)| now == after).map(|p| p.1.clone()).collect();
    let mut out: Vec<Vec<u8>> = Vec::new();
    for (i, (cmd, bytes)) in listed.iter().enumerate() {
        if gone.contains(&i) {
            continue;
        }
        if let Some((now, after)) = paths.get(&i).filter(|(now, after)| now != after) {
            let mut path = after.clone();
            while taken.contains(&path) {
                path = path.replacen('/', "/./", 1);
            }
            out.push(if gone_by(Some(now)) { named(LC_LOAD_WEAK_DYLIB, &versions(), &path) }
                     else { named(*cmd, bytes.get(12..24).ok_or("a load command is too short")?, &path) });
            taken.insert(path);
            continue;
        }
        let mut bytes = bytes.to_vec();
        if let (Some(sdk), LC_BUILD_VERSION | LC_VERSION_MIN_IPHONEOS) = (c.sdk, *cmd) {
            // After the platform and minimum; after the minimum.
            let at = if *cmd == LC_BUILD_VERSION { 16 } else { 12 };
            if bytes.len() >= at + 4 && le32(&bytes, at) < sdk << 16 {
                bytes[at..at + 4].copy_from_slice(&(sdk << 16).to_le_bytes());
            }
        }
        out.push(bytes);
    }
    if let Some(rpath) = c.rpath.filter(|r| !rpaths(data).iter().any(|p| p == r)) {
        out.push(named(LC_RPATH, &[], rpath));
    }
    for path in c.add {
        if taken.insert(path.clone()) {
            out.push(named(LC_LOAD_DYLIB, &versions(), path));
        }
    }
    let count = out.len() as u32;
    let body = out.concat();
    let end = 32 + body.len();
    if end > old && (first_section.is_none_or(|f| end > f.min(data.len())) || data[old..end].iter().any(|b| *b != 0)) {
        return Err(format!("{name} has no room left for another library to load."));
    }
    let mut new = data.to_vec();
    new[32..end].copy_from_slice(&body);
    if old > end {
        new[end..old].fill(0);
    }
    new[16..20].copy_from_slice(&count.to_le_bytes());
    new[20..24].copy_from_slice(&(body.len() as u32).to_le_bytes());
    Ok(new)
}

struct Slice {
    cpu: u32,
    subtype: u32,
    at: usize,
    size: usize,
}

/// The slices of a fat Mach-O; none for anything else, and for one whose
/// slices don't lie inside `length`.
fn slices(head: &[u8], length: usize) -> Vec<Slice> {
    let wide = match head.get(..4) {
        Some([0xCA, 0xFE, 0xBA, 0xBE]) => false,
        Some([0xCA, 0xFE, 0xBA, 0xBF]) => true,
        _ => return vec![],
    };
    let be = |o: usize| head.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let long = |o: usize| if wide { Some(u64::from(be(o)?) << 32 | u64::from(be(o + 4)?)) } else { be(o).map(u64::from) };
    let (count, step, width) = (be(4).unwrap_or(0) as usize, if wide { 32 } else { 20 }, if wide { 8 } else { 4 });
    if !(1..=16).contains(&count) {
        return vec![];
    }
    let read = |i: usize| {
        let b = 8 + i * step;
        let (at, size) = (long(b + 8)?, long(b + 8 + width)?);
        at.checked_add(size).filter(|end| *end <= length as u64)?;
        Some(Slice { cpu: be(b)?, subtype: be(b + 4)?, at: at as usize, size: size as usize })
    };
    (0..count).map(read).collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// A whole Mach-O, thin or fat, with every 64-bit slice's load commands
/// changed.
pub fn changed_file(data: &[u8], name: &str, c: &Changes) -> Result<Vec<u8>, String> {
    if is_thin(data) {
        return changed(data, name, c);
    }
    let mut out = data.to_vec();
    for s in slices(data, data.len()) {
        let piece = &data[s.at..s.at + s.size];
        if is_thin(piece) {
            out[s.at..s.at + s.size].copy_from_slice(&changed(piece, name, c)?);
        }
    }
    Ok(out)
}

/// A library cut down to its arm64 slice, the one an app's process loads.
/// The others only add size, and an arm64e slice of the old ABI makes iOS 26
/// refuse the whole file ("does not match fat header"). None when it has
/// none: arm64e alone, 32-bit, or no Mach-O.
pub fn arm64(data: &[u8]) -> Option<&[u8]> {
    let is = |cpu: u32, subtype: u32| cpu == ARM64 && subtype & 0xFF_FFFF != ARM64E;
    if is_thin(data) && data.len() >= 12 {
        return is(le32(data, 4), le32(data, 8)).then_some(data);
    }
    slices(data, data.len()).iter().find(|s| is(s.cpu, s.subtype)).map(|s| &data[s.at..s.at + s.size])
}

/// A Mach-O's architecture iOS runs, the first of 64 bits (else the first).
pub fn first_slice(data: &[u8]) -> &[u8] {
    if is_thin(data) {
        return data;
    }
    runs(&slices(data, data.len())).map_or(&[], |s| &data[s.at..s.at + s.size])
}

/// The slice iOS runs: the first of 64 bits, else the first.
fn runs(slices: &[Slice]) -> Option<&Slice> {
    slices.iter().find(|s| s.cpu & 0x0100_0000 != 0).or(slices.first())
}

/// The first bytes of a Mach-O's first architecture with all its load
/// commands, read from its start and no further.
pub fn first_head(f: &mut dyn Read, length: usize) -> Result<Vec<u8>, String> {
    let read = |f: &mut dyn Read, n: usize| {
        let mut b = vec![0; n];
        f.read_exact(&mut b).map(|_| b).map_err(|e| e.to_string())
    };
    let mut head = read(f, 32)?;
    if !is_thin(&head) {
        let count = u32::from_be_bytes(head[4..8].try_into().unwrap()) as usize;
        if !head.starts_with(&[0xCA, 0xFE, 0xBA]) || !(1..=16).contains(&count) {
            return Ok(vec![]);
        }
        let table = 8 + count * if head[3] == 0xBF { 32 } else { 20 };
        head.extend(read(f, table.saturating_sub(head.len()))?);
        let Some(first) = runs(&slices(&head, length)).map(|s| s.at).filter(|at| *at >= head.len()) else { return Ok(vec![]) };
        std::io::copy(&mut f.take((first - head.len()) as u64), &mut std::io::sink()).map_err(|e| e.to_string())?;
        head = read(f, 32)?;
    }
    if is_thin(&head) {
        head.extend(read(f, (le32(&head, 20) as usize).min(MOST_COMMANDS))?);
    }
    Ok(head)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::sign::codesign::tests::macho;

    pub const SYSTEM: &str = "/usr/lib/libSystem.B.dylib";

    pub struct Made<'a> {
        pub rpaths: &'a [&'a str],
        pub sdk: u32,
        pub sub: u32,
        pub room: u32,
    }

    impl Default for Made<'_> {
        fn default() -> Self {
            Made { rpaths: &[], sdk: 18 << 16, sub: 0, room: 0x4000 }
        }
    }

    /// A thin arm64 Mach-O that loads `loads`, its first section at `room`.
    pub fn binary(loads: &[&str], made: &Made) -> Vec<u8> {
        let mut m = macho(0x8000);
        let at = 32 + le32(&m, 20) as usize;
        let mut extra: Vec<u8> = loads.iter().flat_map(|p| named(LC_LOAD_DYLIB, &versions(), p)).collect();
        extra.extend(made.rpaths.iter().flat_map(|p| named(LC_RPATH, &[], p)));
        extra.extend([LC_BUILD_VERSION, 24, 2, 0x110000, made.sdk, 0].iter().flat_map(|v| v.to_le_bytes()));
        m[at..0x4000].fill(0);
        m[at..at + extra.len()].copy_from_slice(&extra);
        let mut put = |at: usize, v: u32| m[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(8, made.sub);
        put(16, (3 + loads.len() + made.rpaths.len()) as u32);
        put(20, (at - 32 + extra.len()) as u32);
        put(104 + 48, made.room);
        m
    }

    pub fn plain(loads: &[&str]) -> Vec<u8> {
        binary(loads, &Made::default())
    }

    /// One arm64 slice in a fat file.
    pub fn fat(m: &[u8]) -> Vec<u8> {
        let mut head: Vec<u8> = [0xCAFEBABEu32, 1, ARM64, 0, 0x4000, m.len() as u32, 14].iter().flat_map(|v| v.to_be_bytes()).collect();
        head.resize(0x4000, 0);
        [&head[..], m].concat()
    }

    pub fn sdk_of(data: &[u8]) -> u32 {
        commands(data).iter().find(|(c, _)| *c == LC_BUILD_VERSION).map_or(0, |(_, c)| le32(c, 16) >> 16)
    }

    fn all(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn load_commands_are_read() {
        let m = binary(&["@rpath/A.dylib", SYSTEM], &Made { rpaths: &["@executable_path/Frameworks"], ..Made::default() });
        assert_eq!((dylibs(&m), rpaths(&m)), (all(&["@rpath/A.dylib", SYSTEM]), all(&["@executable_path/Frameworks"])));
        for cut in [0, 8, 31, 200] {
            assert!(dylibs(&m[..cut]).is_empty());
        }
        for file in [m.clone(), fat(&m)] {
            assert_eq!(dylibs(&first_head(&mut &file[..], file.len()).unwrap()), dylibs(&m));
            assert_eq!(dylibs(first_slice(&file)), dylibs(&m));
        }
    }

    #[test]
    fn a_library_is_added_last_and_taken_out_again() {
        let m = plain(&["@rpath/A.dylib", SYSTEM]);
        let add = all(&["@rpath/T.dylib"]);
        let change = Changes { rpath: Some("@executable_path/Frameworks"), add: &add, ..Default::default() };
        let more = changed_file(&m, "A", &change).unwrap();
        assert_eq!((more.len(), dylibs(&more), rpaths(&more)), (m.len(), all(&["@rpath/A.dylib", SYSTEM, "@rpath/T.dylib"]), all(&["@executable_path/Frameworks"])));
        assert_eq!(changed_file(&more, "A", &change).unwrap(), more);           // the same again changes nothing
        assert_eq!(dylibs(&changed_file(&more, "A", &Changes { remove: &add, ..Default::default() }).unwrap()), all(&["@rpath/A.dylib", SYSTEM]));
        // Every slice is changed, and the one an app loads is kept.
        assert_eq!(dylibs(&changed_file(&fat(&m), "A", &change).unwrap()[0x4000..]), dylibs(&more));
        assert_eq!((arm64(&m), arm64(&fat(&m))), (Some(&m[..]), Some(&m[..])));
        assert_eq!(arm64(&binary(&[SYSTEM], &Made { sub: 0x8000_0002, ..Made::default() })), None);     // arm64e
        assert_eq!(arm64(b"not a Mach-O at all"), None);
        let mut cut = fat(&m);
        cut[20..24].copy_from_slice(&(1u32 << 30).to_be_bytes());
        assert_eq!(arm64(&cut), None);
    }

    #[test]
    fn one_taken_from_the_middle_keeps_its_place_in_the_load_order() {
        let m = plain(&["@rpath/One.dylib", "@rpath/A.dylib", "@rpath/Two.dylib", SYSTEM]);
        let remove = |l: &[&str], m: &[u8]| changed_file(m, "A", &Changes { remove: &all(l), ..Default::default() }).unwrap();
        let out = remove(&["@rpath/One.dylib", "@rpath/Two.dylib", "@rpath/NotThere.dylib"], &m);
        assert_eq!(dylibs(&out), all(&["/-", "@rpath/A.dylib", "/./-", SYSTEM]));
        assert_eq!((commands(&out).iter().filter(|(c, _)| *c == LC_LOAD_WEAK_DYLIB).count(), out.len()), (2, m.len()));
        assert_eq!(dylibs(&remove(&["@rpath/A.dylib"], &out)), all(&["/-", "/././-", "/./-", SYSTEM]));
        // Two that become one are written apart.
        let m = plain(&["/usr/lib/libsubstrate.dylib", "/usr/lib/libhooker.dylib", SYSTEM]);
        let new = |p: &str| (p != SYSTEM).then(|| "@rpath/S.framework/S".to_string());
        let out = changed_file(&m, "A", &Changes { repoint: Some(&new), ..Default::default() }).unwrap();
        assert_eq!(dylibs(&out), all(&["@rpath/S.framework/S", "@rpath/./S.framework/S", SYSTEM]));
        // The SDK only goes up.
        let glass = Changes { sdk: Some(26), ..Default::default() };
        assert_eq!(sdk_of(&changed_file(&plain(&[SYSTEM]), "A", &glass).unwrap()), 26);
        assert_eq!(sdk_of(&changed_file(&binary(&[SYSTEM], &Made { sdk: 27 << 16, ..Made::default() }), "A", &glass).unwrap()), 27);
    }

    #[test]
    fn commands_never_grow_into_the_first_section_or_over_something() {
        let end = 32 + le32(&plain(&[SYSTEM]), 20);
        let add = all(&["@rpath/T.dylib"]);
        let add = Changes { add: &add, ..Default::default() };
        let tight = binary(&[SYSTEM], &Made { room: end + 16, ..Made::default() });
        assert!(changed_file(&tight, "A", &add).unwrap_err().contains("A has no room left"));
        let mut used = plain(&[SYSTEM]);
        used[end as usize + 3] = 1;
        assert!(changed_file(&used, "A", &add).unwrap_err().contains("no room"));
    }
}
