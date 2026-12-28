//! SHA-256 of an app's pages, four at a time (see `super`).

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::sign::codesign::PAGE;

pub const LANES: usize = 4;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
    0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
pub const START: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

/// Each of `K` four times, a register's worth, aligned as one; by 16 rounds.
#[repr(align(16))]
struct Wide([[[u32; LANES]; 16]; 4]);
static K_WIDE: Wide = Wide({
    let mut wide = [[[0; LANES]; 16]; 4];
    let mut i = 0;
    while i < 64 {
        wide[i / 16][i % 16] = [K[i]; LANES];
        i += 1;
    }
    wide
});

/// `x` as it is, the compiler not knowing: it would otherwise turn a chain
/// of shifts back into shifts of the first value, each with a copy of it.
#[inline]
#[target_feature(enable = "sse2")]
pub fn kept(x: __m128i) -> __m128i {
    let mut x = x;
    // SAFETY: no instruction at all.
    unsafe { std::arch::asm!("/* {0} */", inout(xmm_reg) x, options(pure, nomem, nostack, preserves_flags)) };
    x
}

/// The 16 words of block `block` of each of `data`, a lane each.
///
/// # Safety
/// Each of `data` has that block, and the CPU SSE2.
#[inline]
#[target_feature(enable = "sse2")]
pub unsafe fn rows(w: &mut [__m128i; 16], data: [*const u8; LANES], block: usize) {
    for i in 0..4 {
        let row = |lane: usize| {
            // SAFETY: within the block, as the caller promised.
            let v = unsafe { _mm_loadu_si128(data[lane].add(block * 64 + i * 16).cast()) };
            // Each word's bytes the other way round.
            let v = _mm_or_si128(_mm_slli_epi32::<16>(v), _mm_srli_epi32::<16>(v));
            _mm_or_si128(_mm_slli_epi16::<8>(v), _mm_srli_epi16::<8>(v))
        };
        let (a, b, c, d) = (row(0), row(1), row(2), row(3));
        let (ab, cd) = (_mm_unpacklo_epi32(a, b), _mm_unpacklo_epi32(c, d));
        let (ab2, cd2) = (_mm_unpackhi_epi32(a, b), _mm_unpackhi_epi32(c, d));
        w[i * 4] = _mm_unpacklo_epi64(ab, cd);
        w[i * 4 + 1] = _mm_unpackhi_epi64(ab, cd);
        w[i * 4 + 2] = _mm_unpacklo_epi64(ab2, cd2);
        w[i * 4 + 3] = _mm_unpackhi_epi64(ab2, cd2);
    }
}

/// Each word of a hash's state, for every lane.
///
/// This way round, and only taken apart in functions without SSE2: when the
/// compiler has lanes to put in rows it does it with `movlhps`, `movhlps` or
/// `shufps`, and iSH gets those wrong.
pub type Lanes<const N: usize> = [[u32; LANES]; N];

/// `state` in registers, for `f`, and back.
///
/// # Safety
/// The CPU has SSE2.
#[target_feature(enable = "sse2")]
pub unsafe fn lanes<const N: usize>(state: &mut Lanes<N>, f: impl FnOnce(&mut [__m128i; N])) {
    // SAFETY: 16 bytes, each time.
    let mut wide = state.each_ref().map(|s| unsafe { _mm_loadu_si128(s.as_ptr().cast()) });
    f(&mut wide);
    for (s, w) in state.iter_mut().zip(wide) {
        // SAFETY: as above.
        unsafe { _mm_storeu_si128(s.as_mut_ptr().cast(), w) };
    }
}

/// Runs `blocks` blocks of 64 bytes from each of `data` through `state`, a
/// lane each.
///
/// # Safety
/// Each of `data` has `blocks * 64` bytes, and the CPU SSE2.
#[target_feature(enable = "sse2")]
pub unsafe fn compress(state: &mut [__m128i; 8], data: [*const u8; LANES], blocks: usize) {
    macro_rules! xor { ($a:expr $(, $b:expr)+) => {{ let x = $a; $(let x = _mm_xor_si128(x, $b);)+ x }} }
    macro_rules! add { ($a:expr $(, $b:expr)+) => {{ let x = $a; $(let x = _mm_add_epi32(x, $b);)+ x }} }
    // Rotations by r, r + r2 and r + r2 + r3 bits, all in one: each shift goes on from the one before.
    macro_rules! sigma {
        ($x:expr, $r:literal, $r2:literal, $r3:literal, $l:literal, $l2:literal, $l3:literal) => {{
            let r = _mm_srli_epi32::<$r>($x);
            let r2 = _mm_srli_epi32::<$r2>(kept(r));
            let r3 = _mm_srli_epi32::<$r3>(kept(r2));
            let l = _mm_slli_epi32::<$l>($x);
            let l2 = _mm_slli_epi32::<$l2>(kept(l));
            let l3 = _mm_slli_epi32::<$l3>(kept(l2));
            xor!(r, r2, r3, l, l2, l3)
        }};
    }
    // The same with the first a plain shift.
    macro_rules! small_sigma {
        ($x:expr, $r:literal, $r2:literal, $r3:literal, $l:literal, $l2:literal) => {{
            let r = _mm_srli_epi32::<$r>($x);
            let r2 = _mm_srli_epi32::<$r2>(kept(r));
            let r3 = _mm_srli_epi32::<$r3>(kept(r2));
            let l = _mm_slli_epi32::<$l>($x);
            let l2 = _mm_slli_epi32::<$l2>(kept(l));
            xor!(r, r2, r3, l, l2)
        }};
    }
    let mut w = [_mm_setzero_si128(); 16];
    for block in 0..blocks {
        // SAFETY: within the block, as the caller promised.
        unsafe { rows(&mut w, data, block) };
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        let mut bc = xor!(b, c);
        macro_rules! given { ($i:expr) => { w[$i] } }
        macro_rules! scheduled {
            ($i:expr) => {{
                let s0 = small_sigma!(w[($i + 1) & 15], 3, 4, 11, 14, 11);
                let s1 = small_sigma!(w[($i + 14) & 15], 10, 7, 2, 13, 2);
                w[$i] = add!(w[$i], s0, w[($i + 9) & 15], s1);
                w[$i]
            }};
        }
        macro_rules! round {
            ($a:ident, $b:ident, $d:ident, $e:ident, $f:ident, $g:ident, $h:ident, $k:ident, $i:expr, $w:ident) => {
                let choice = xor!($g, _mm_and_si128($e, xor!($f, $g)));
                // SAFETY: 16 bytes, aligned.
                let k = unsafe { _mm_load_si128($k[$i].as_ptr().cast()) };
                let t = add!($h, sigma!($e, 6, 5, 14, 7, 14, 5), choice, k, $w!($i));
                // The majority from a^b and b^c, which the next round has as its b^c.
                let ab = xor!($a, $b);
                let majority = xor!($b, _mm_and_si128(ab, bc));
                bc = ab;
                $d = add!($d, t);
                $h = add!(t, sigma!($a, 2, 11, 9, 10, 9, 11), majority);
            };
        }
        macro_rules! rounds {
            ($k:ident, $i:expr, $w:ident) => {
                round!(a, b, d, e, f, g, h, $k, $i, $w);
                round!(h, a, c, d, e, f, g, $k, $i + 1, $w);
                round!(g, h, b, c, d, e, f, $k, $i + 2, $w);
                round!(f, g, a, b, c, d, e, $k, $i + 3, $w);
                round!(e, f, h, a, b, c, d, $k, $i + 4, $w);
                round!(d, e, g, h, a, b, c, $k, $i + 5, $w);
                round!(c, d, f, g, h, a, b, $k, $i + 6, $w);
                round!(b, c, e, f, g, h, a, $k, $i + 7, $w);
            };
        }
        // Every index known when it's compiled: working one out costs iSH as much as a step of the round.
        let [first, rest @ ..] = &K_WIDE.0;
        rounds!(first, 0, given);
        rounds!(first, 8, given);
        for k in rest {
            rounds!(k, 0, scheduled);
            rounds!(k, 8, scheduled);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = add!(*s, v);
        }
    }
}

/// The digests of four pages.
///
/// # Safety
/// The CPU has SSE2.
unsafe fn four(pages: &[u8; LANES * PAGE]) -> [[u8; 32]; LANES] {
    // What follows a page's bytes: a bit, zeros and their count of bits.
    let mut end = [0u8; 64];
    end[0] = 0x80;
    end[56..].copy_from_slice(&(PAGE as u64 * 8).to_be_bytes());
    let mut state = START.map(|w| [w; LANES]);
    let (at, end) = (std::array::from_fn(|lane| pages[lane * PAGE..].as_ptr()), [end.as_ptr(); LANES]);
    // SAFETY: a page is `PAGE / 64` blocks, `end` one.
    unsafe {
        lanes(&mut state, |s| {
            compress(s, at, PAGE / 64);
            compress(s, end, 1);
        });
    }
    std::array::from_fn(|lane| {
        let mut digest = [0; 32];
        digest.chunks_exact_mut(4).zip(&state).for_each(|(d, s)| d.copy_from_slice(&s[lane].to_be_bytes()));
        digest
    })
}

fn plain(page: &[u8]) -> [u8; 32] {
    Sha256::digest(page).into()
}

/// Whether this CPU (iSH's) runs `four` as it should.
fn sound() -> bool {
    static SOUND: OnceLock<bool> = OnceLock::new();
    *SOUND.get_or_init(|| {
        let pages: Vec<u8> = (0..(LANES * PAGE) as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 21) as u8).collect();
        let sound = std::arch::is_x86_feature_detected!("sse2")
            // SAFETY: SSE2 is there.
            && pages.chunks_exact(PAGE).map(plain).eq(unsafe { four(pages[..].try_into().expect("four pages")) });
        if !sound {
            crate::logf!("fast: this iSH doesn't run SHA-256 four pages at a time as it should: one at a time");
        }
        sound
    })
}

/// The SHA-256 of each page of `body`; the last may be shorter.
pub fn pages(body: &[u8]) -> Vec<[u8; 32]> {
    let mut out = Vec::with_capacity(body.len().div_ceil(PAGE));
    let mut groups = body.chunks_exact(LANES * PAGE);
    if body.len() >= LANES * PAGE && sound() {
        for group in &mut groups {
            // SAFETY: `sound` looked for SSE2.
            out.extend(unsafe { four(group.try_into().expect("four pages")) });
        }
        out.extend(groups.remainder().chunks(PAGE).map(plain));
    } else {
        out.extend(body.chunks(PAGE).map(plain));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_sha2_does() {
        assert!(sound());
        let body: Vec<u8> = (0..11 * PAGE + 77).map(|_| rand::random()).collect();
        for len in [0, 1, PAGE, 4 * PAGE - 1, 4 * PAGE, 4 * PAGE + 1, 9 * PAGE, body.len()] {
            let want: Vec<[u8; 32]> = body[..len].chunks(PAGE).map(plain).collect();
            assert_eq!(pages(&body[..len]), want, "{len} bytes");
        }
    }
}
