//! What an IPA's files hash to, kept for the next time the same IPA is
//! signed: a refresh, or an install again, of a file still in Downloads.
//! Hashing is most of what signing costs in iSH, and the file is the same.
//!
//! The same: its device, inode, length and time of its last change are. Kept
//! in `~/.sibootx/known/`, a file for each of the last few IPAs, with a
//! checksum of its own; an install that failed forgets them all, and the
//! next one hashes everything again.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Digests = (Vec<u8>, Vec<u8>);
pub type Pages = Arc<Vec<[u8; 32]>>;

const MAGIC: &[u8] = b"siboot X known 1\n";
/// A smaller file is hashed again sooner than looked up.
pub const LEAST: u64 = 32 * 1024;
const KEPT: usize = 6;

#[derive(Default)]
pub struct Known {
    id: String,
    /// SHA-1 and SHA-256 of files as they are in the IPA, by name.
    pub files: BTreeMap<String, Digests>,
    /// SHA-256 of each page of its executables, by name. All zeros: not known.
    pub pages: BTreeMap<String, Pages>,
}

fn dir() -> PathBuf {
    crate::state::path("known")
}

fn identity(ipa: &Path) -> Option<String> {
    let m = std::fs::metadata(ipa).ok()?;
    Some(format!("{:x}-{:x}-{:x}-{:x}-{:x}", m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

/// Forgets every IPA's.
pub fn forget() {
    let _ = std::fs::remove_dir_all(dir());
}

impl Known {
    /// What is known of the IPA at `ipa`; nothing, for one that isn't.
    pub fn of(ipa: &Path) -> Known {
        let Some(id) = identity(ipa) else { return Known::default() };
        let mut known = std::fs::read(dir().join(&id)).ok().and_then(|b| Known::parse(&b)).unwrap_or_default();
        known.id = id;
        known
    }

    fn parse(bytes: &[u8]) -> Option<Known> {
        let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(4)?)?;
        if checksum(body).to_le_bytes() != sum {
            return None;
        }
        let mut rest = body.strip_prefix(MAGIC)?;
        let mut known = Known::default();
        while !rest.is_empty() {
            let kind = take(&mut rest, 1)?[0];
            let name = part(&mut rest)?;
            let name = std::str::from_utf8(name).ok()?.to_string();
            let data = part(&mut rest)?;
            if kind == b'f' && data.len() == 52 {
                known.files.insert(name, (data[..20].to_vec(), data[20..].to_vec()));
            } else if kind == b'p' {
                known.pages.insert(name, Arc::new(data.chunks_exact(32).map(|h| h.try_into().expect("32 bytes")).collect()));
            }
        }
        Some(known)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let mut put = |kind: u8, name: &str, data: &[&[u8]]| {
            out.push(kind);
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(data.iter().map(|d| d.len()).sum::<usize>() as u32).to_le_bytes());
            data.iter().for_each(|d| out.extend_from_slice(d));
        };
        for (name, (sha1, sha256)) in &self.files {
            put(b'f', name, &[sha1, sha256]);
        }
        for (name, pages) in &self.pages {
            put(b'p', name, &[pages.as_flattened()]);
        }
        let sum = checksum(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Keeps it, and the few before it. One that can't be kept is hashed again.
    pub fn save(&self) {
        if self.id.is_empty() || (self.files.is_empty() && self.pages.is_empty()) {
            return;
        }
        let dir = dir();
        let _ = std::fs::create_dir_all(&dir);
        if crate::state::write_private(&dir.join(&self.id), &self.bytes()).is_err() {
            return;
        }
        let mut all: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        all.sort();
        for (_, old) in all.iter().rev().skip(KEPT) {
            let _ = std::fs::remove_file(old);
        }
    }
}

fn checksum(b: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(b);
    c.sum()
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, b) = rest.split_at_checked(n)?;
    *rest = b;
    Some(a)
}

fn part<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = u32::from_le_bytes(take(rest, 4)?.try_into().ok()?);
    take(rest, n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_and_forgotten() {
        let _home = crate::state::test_home();
        let ipa = crate::state::path("one.ipa");
        std::fs::create_dir_all(ipa.parent().unwrap()).unwrap();
        std::fs::write(&ipa, b"an ipa").unwrap();
        let mut known = Known::of(&ipa);
        assert!(known.files.is_empty());
        known.files.insert("Payload/A.app/é".into(), (vec![1; 20], vec![2; 32]));
        known.pages.insert("Payload/A.app/A".into(), Arc::new(vec![[3; 32], [0; 32]]));
        known.save();
        let again = Known::of(&ipa);
        assert_eq!((&again.files, &again.pages), (&known.files, &known.pages));
        // Damaged: nothing is known.
        let file = dir().join(&known.id);
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[30] ^= 1;
        std::fs::write(&file, &bytes).unwrap();
        assert!(Known::of(&ipa).files.is_empty());
        assert!(Known::parse(b"").is_none() && Known::parse(MAGIC).is_none());
        // Another file in its place: another IPA.
        known.save();
        std::fs::write(&ipa, b"another ipa").unwrap();
        assert!(Known::of(&ipa).files.is_empty());
        for i in 0..KEPT + 3 {
            Known { id: format!("x{i}"), files: known.files.clone(), pages: BTreeMap::new() }.save();
        }
        assert_eq!(std::fs::read_dir(dir()).unwrap().count(), KEPT);
        forget();
        assert!(!dir().exists());
    }
}
