//! SHA-1 of four files at once, as `sha256`'s of four pages.

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

use super::sha256::{kept, rows, LANES};

pub const START: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];

/// Runs `blocks` blocks of 64 bytes from each of `data` through `state`, a
/// lane each.
///
/// # Safety
/// Each of `data` has `blocks * 64` bytes, and the CPU SSE2.
#[target_feature(enable = "sse2")]
pub unsafe fn compress(state: &mut [__m128i; 5], data: [*const u8; LANES], blocks: usize) {
    macro_rules! xor { ($a:expr $(, $b:expr)+) => {{ let x = $a; $(let x = _mm_xor_si128(x, $b);)+ x }} }
    macro_rules! add { ($a:expr $(, $b:expr)+) => {{ let x = $a; $(let x = _mm_add_epi32(x, $b);)+ x }} }
    macro_rules! left { ($x:expr, $n:literal, $r:literal) => {{ let x = $x; xor!(_mm_slli_epi32::<$n>(x), _mm_srli_epi32::<$r>(kept(x))) }} }
    macro_rules! choice { ($b:expr, $c:expr, $d:expr) => { xor!($d, _mm_and_si128($b, xor!($c, $d))) } }
    macro_rules! parity { ($b:expr, $c:expr, $d:expr) => { xor!($b, $c, $d) } }
    macro_rules! majority { ($b:expr, $c:expr, $d:expr) => { xor!($c, _mm_and_si128(xor!($b, $c), xor!($c, $d))) } }
    let mut w = [_mm_setzero_si128(); 16];
    let k = [0x5a827999u32, 0x6ed9eba1, 0x8f1bbcdc, 0xca62c1d6].map(|k| _mm_set1_epi32(k as i32));
    for block in 0..blocks {
        // SAFETY: within the block, as the caller promised.
        unsafe { rows(&mut w, data, block) };
        let [mut a, mut b, mut c, mut d, mut e] = *state;
        macro_rules! given { ($i:expr) => { w[$i] } }
        macro_rules! scheduled {
            ($i:expr) => {{
                w[$i] = left!(xor!(w[($i + 13) & 15], w[($i + 8) & 15], w[($i + 2) & 15], w[$i]), 1, 31);
                w[$i]
            }};
        }
        macro_rules! round {
            ($a:ident, $b:ident, $c:ident, $d:ident, $e:ident, $f:ident, $k:expr, $i:expr, $w:ident) => {
                $e = add!($e, $w!($i), k[$k], $f!($b, $c, $d), left!($a, 5, 27));
                $b = left!($b, 30, 2);
            };
        }
        macro_rules! five {
            ($f:ident, $k:expr, $w:ident, $i:expr, $j:expr, $l:expr, $m:expr, $n:expr) => {
                round!(a, b, c, d, e, $f, $k, $i, $w);
                round!(e, a, b, c, d, $f, $k, $j, $w);
                round!(d, e, a, b, c, $f, $k, $l, $w);
                round!(c, d, e, a, b, $f, $k, $m, $w);
                round!(b, c, d, e, a, $f, $k, $n, $w);
            };
        }
        five!(choice, 0, given, 0, 1, 2, 3, 4);
        five!(choice, 0, given, 5, 6, 7, 8, 9);
        five!(choice, 0, given, 10, 11, 12, 13, 14);
        round!(a, b, c, d, e, choice, 0, 15, given);
        round!(e, a, b, c, d, choice, 0, 0, scheduled);
        round!(d, e, a, b, c, choice, 0, 1, scheduled);
        round!(c, d, e, a, b, choice, 0, 2, scheduled);
        round!(b, c, d, e, a, choice, 0, 3, scheduled);
        five!(parity, 1, scheduled, 4, 5, 6, 7, 8);
        five!(parity, 1, scheduled, 9, 10, 11, 12, 13);
        five!(parity, 1, scheduled, 14, 15, 0, 1, 2);
        five!(parity, 1, scheduled, 3, 4, 5, 6, 7);
        five!(majority, 2, scheduled, 8, 9, 10, 11, 12);
        five!(majority, 2, scheduled, 13, 14, 15, 0, 1);
        five!(majority, 2, scheduled, 2, 3, 4, 5, 6);
        five!(majority, 2, scheduled, 7, 8, 9, 10, 11);
        five!(parity, 3, scheduled, 12, 13, 14, 15, 0);
        five!(parity, 3, scheduled, 1, 2, 3, 4, 5);
        five!(parity, 3, scheduled, 6, 7, 8, 9, 10);
        five!(parity, 3, scheduled, 11, 12, 13, 14, 15);
        for (s, v) in state.iter_mut().zip([a, b, c, d, e]) {
            *s = add!(*s, v);
        }
    }
}
