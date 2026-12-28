//! SHA-1 and SHA-256 of many files, for the app's seal: four at a time, the
//! next one taking the place of one that ended (see `super`).

use std::sync::OnceLock;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::sha256::{lanes, Lanes, LANES};
use super::{sha1 as one, sha256 as two};

/// One of the two hashes, its state `N` words.
trait Hash<const N: usize> {
    const START: [u32; N];
    /// # Safety
    /// Each of `data` has `blocks * 64` bytes, and the CPU SSE2.
    unsafe fn four(state: &mut Lanes<N>, data: [*const u8; LANES], blocks: usize);
    fn alone(state: &mut [u32; N], data: &[u8]);
}

impl Hash<5> for Sha1 {
    const START: [u32; 5] = one::START;
    unsafe fn four(state: &mut Lanes<5>, data: [*const u8; LANES], blocks: usize) {
        // SAFETY: as the caller promised.
        unsafe { lanes(state, |s| one::compress(s, data, blocks)) }
    }
    fn alone(state: &mut [u32; 5], data: &[u8]) {
        data.chunks_exact(64).for_each(|b| sha1::compress(state, std::slice::from_ref(b.into())));
    }
}

impl Hash<8> for Sha256 {
    const START: [u32; 8] = two::START;
    unsafe fn four(state: &mut Lanes<8>, data: [*const u8; LANES], blocks: usize) {
        // SAFETY: as the caller promised.
        unsafe { lanes(state, |s| two::compress(s, data, blocks)) }
    }
    fn alone(state: &mut [u32; 8], data: &[u8]) {
        data.chunks_exact(64).for_each(|b| sha2::compress256(state, std::slice::from_ref(b.into())));
    }
}

/// A file on its way through a lane: its whole blocks, then its end.
struct Lane<'a> {
    /// Its place among the files; None once there's none left.
    file: Option<usize>,
    rest: &'a [u8],
    end: Vec<u8>,
    ending: bool,
}

/// What follows a file's whole blocks: its last bytes, a bit, zeros and its
/// length in bits.
fn end_of(data: &[u8]) -> Vec<u8> {
    let mut end = data[data.len() / 64 * 64..].to_vec();
    end.push(0x80);
    end.resize((data.len() % 64 + 9).next_multiple_of(64), 0);
    let at = end.len() - 8;
    end[at..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    end
}

/// At most this much between two looks at the page.
const STEP: usize = 256;

fn hash<H: Hash<N>, const N: usize>(files: &[&[u8]]) -> Vec<[u32; N]> {
    // The longest first: the last ones then end at about the same time.
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(files[*i].len()));
    let mut order = order.into_iter();
    let mut out = vec![H::START; files.len()];
    let mut state = H::START.map(|w| [w; LANES]);
    let mut next = |state: &mut Lanes<N>, lane: usize| {
        state.iter_mut().zip(H::START).for_each(|(s, w)| s[lane] = w);
        let file = order.next();
        let data = file.map_or(&[][..], |i| files[i]);
        Lane { file, rest: &data[..data.len() / 64 * 64], end: end_of(data), ending: false }
    };
    let mut lane: [Lane; LANES] = std::array::from_fn(|i| next(&mut state, i));
    loop {
        crate::rt::check_in();
        for l in &mut lane {
            l.ending |= l.file.is_some() && l.rest.is_empty();
        }
        // What each has to give now, borrowed anew: a lane's end is its own.
        let given: [&[u8]; LANES] = std::array::from_fn(|i| if lane[i].ending { &lane[i].end[..] } else { lane[i].rest });
        let busy: Vec<usize> = (0..LANES).filter(|i| lane[*i].file.is_some()).collect();
        let Some(&first) = busy.first() else { return out };
        let blocks = busy.iter().map(|i| given[*i].len() / 64).min().unwrap_or(0).min(STEP);
        if busy.len() == 1 {
            let mut one = state.map(|w| w[first]);
            H::alone(&mut one, &given[first][..blocks * 64]);
            state.iter_mut().zip(one).for_each(|(s, w)| s[first] = w);
        } else {
            // A lane without a file goes along with another's bytes.
            let data = std::array::from_fn(|i| given[if lane[i].file.is_some() { i } else { first }].as_ptr());
            // SAFETY: `blocks` is what the shortest of them has; `sound` looked for SSE2.
            unsafe { H::four(&mut state, data, blocks) };
        }
        for i in busy {
            let l = &mut lane[i];
            if l.ending {
                l.end.drain(..blocks * 64);
                if l.end.is_empty() {
                    out[l.file.expect("a busy lane's")] = state.map(|w| w[i]);
                    *l = next(&mut state, i);
                }
            } else {
                l.rest = &l.rest[blocks * 64..];
            }
        }
    }
}

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

fn plain(data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    (Sha1::digest(data).to_vec(), Sha256::digest(data).to_vec())
}

fn both(files: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
    enum Half {
        One(Vec<[u32; 5]>),
        Two(Vec<[u32; 8]>),
    }
    let mut halves = crate::rt::side_by_side(&[true, false], &|| {}, |two| {
        if *two { Half::Two(hash::<Sha256, 8>(files)) } else { Half::One(hash::<Sha1, 5>(files)) }
    }).into_iter();
    match (halves.next(), halves.next()) {
        (Some(Half::Two(two)), Some(Half::One(one))) => one.iter().zip(&two).map(|(a, b)| (bytes(a), bytes(b))).collect(),
        _ => unreachable!("both, in their order"),
    }
}

fn sound() -> bool {
    static SOUND: OnceLock<bool> = OnceLock::new();
    *SOUND.get_or_init(|| {
        let data: Vec<u8> = (0..700u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 21) as u8).collect();
        let files: Vec<&[u8]> = [700, 64, 0, 119, 333, 56].iter().map(|n| &data[..*n]).collect();
        let sound = std::arch::is_x86_feature_detected!("sse2") && both(&files).into_iter().eq(files.iter().map(|f| plain(f)));
        if !sound {
            crate::logf!("fast: this iSH doesn't hash four files at a time as it should: one at a time");
        }
        sound
    })
}

/// SHA-1 and SHA-256 of each of `files`.
pub fn digests(files: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
    if files.len() > 1 && sound() { both(files) } else { files.iter().map(|f| plain(f)).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_the_crates_do() {
        assert!(sound());
        let data: Vec<u8> = (0..70_000).map(|_| rand::random()).collect();
        for n in 0..260 {
            assert_eq!(end_of(&data[..n]).len(), (n % 64 + 9).next_multiple_of(64), "{n}");
        }
        for count in [0usize, 1, 2, 3, 4, 5, 9, 40] {
            let files: Vec<&[u8]> = (0..count).map(|i| {
                let len = match i % 4 { 0 => rand::random::<usize>() % 70_000, 1 => i, 2 => 55 + i % 12, _ => 64 * i };
                &data[..len]
            }).collect();
            let want: Vec<_> = files.iter().map(|f| plain(f)).collect();
            assert!(digests(&files) == want, "{count} files");
        }
    }
}
