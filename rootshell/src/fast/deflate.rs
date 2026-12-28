//! An executable's bytes, packed again after signing without packing them
//! all: signing changes its first pages (the load commands) and its end (the
//! signature), and what lies between is in the IPA already, packed. Deflate
//! is a row of blocks, each reaching back 32 KB at most: the blocks that
//! reach no changed byte are taken over as they are, as they lie, between a
//! new beginning and a new end. The IPA's packing is also the better one
//! (siboot X packs at level 1), so there is less to upload.

use std::io::Write;

use miniz_oxide::inflate::core::inflate_flags::{TINFL_FLAG_STOP_ON_BLOCK_BOUNDARY, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF};
use miniz_oxide::inflate::core::{decompress, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

/// How far back a block may reach.
const WINDOW: usize = 32 * 1024;
/// Less than this taken over isn't worth it.
const LEAST: usize = 256 * 1024;

/// Where a block after the first begins: (in bits of the packed bytes, in
/// bytes of the plain ones).
pub type Blocks = Vec<(usize, usize)>;

/// What `packed` holds, `size` bytes, and where its blocks begin.
pub fn unpack(packed: &[u8], size: usize) -> Option<(Vec<u8>, Blocks)> {
    let mut plain = vec![0u8; size];
    let mut blocks = Blocks::new();
    let mut state = Box::<DecompressorOxide>::default();
    let (mut read, mut wrote) = (0, 0);
    loop {
        crate::rt::check_in();
        let (status, r, w) = decompress(&mut state, &packed[read..], &mut plain, wrote,
                                        TINFL_FLAG_STOP_ON_BLOCK_BOUNDARY | TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF);
        read += r;
        wrote += w;
        match status {
            TINFLStatus::Done => return (wrote == size).then_some((plain, blocks)),
            TINFLStatus::BlockBoundary => blocks.push((read * 8 - state.block_boundary_state()?.num_bits as usize, wrote)),
            _ => return None,
        }
    }
}

/// `data` deflated, level 1.
fn pack(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut z = encoder(data)?;
    z.try_finish()?;
    Ok(std::mem::take(z.get_mut()))
}

/// `data` deflated, level 1, up to a whole byte where other blocks follow.
fn pack_open(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut z = encoder(data)?;
    z.flush()?;
    let out = std::mem::take(z.get_mut());
    // An empty stored block ends it. miniz_oxide leaves it out, and the last
    // bits with it, when the data ended with a block of its own.
    if out.ends_with(&[0, 0, 0xFF, 0xFF]) && opens(&out, data) {
        return Ok(out);
    }
    if data.len() < 2 {
        return Err(std::io::Error::other("deflate"));
    }
    let (a, b) = data.split_at(data.len() / 2);
    let mut out = pack_open(a)?;
    out.extend(pack_open(b)?);
    Ok(out)
}

fn encoder(data: &[u8]) -> std::io::Result<flate2::write::DeflateEncoder<Vec<u8>>> {
    let mut z = flate2::write::DeflateEncoder::new(Vec::with_capacity(data.len() / 2 + 64), flate2::Compression::new(1));
    for part in data.chunks(256 * 1024) {
        crate::rt::check_in();
        z.write_all(part)?;
    }
    Ok(z)
}

/// Whether `packed`, with an empty last block after it, is `data`.
fn opens(packed: &[u8], data: &[u8]) -> bool {
    let whole = [packed, &[3, 0]].concat();
    unpack(&whole, data.len()).is_some_and(|(plain, _)| plain == data)
}

/// `new` packed with the blocks of `packed` (`blocks`, of an older version
/// of it) that hold what didn't change: `same`, from where to where the two
/// are the same. None when that's too little.
pub fn repack(new: &[u8], packed: &[u8], blocks: &Blocks, same: (usize, usize)) -> Option<Vec<u8>> {
    // It has to stay where it was within its byte: a stored block, which
    // counts on whole bytes, may come later.
    let first = *blocks.iter().find(|b| b.1 >= same.0 + WINDOW && b.0 % 2 == 0)?;
    // The block a file ends with says so: the last beginning stays out.
    let end = *blocks.iter().rev().find(|b| b.1 <= same.1)?;
    if end.1 < first.1 + LEAST || end.1 > new.len() {
        return None;
    }
    let mut out = pack_open(&new[..first.1]).ok()?;
    // Empty blocks of 10 bits each (not the last, fixed codes, their end) lead there.
    let within = first.0 % 8;
    out.extend_from_slice(&[0x02, 0x08, 0x20][..within / 2]);
    let old = packed.get(first.0 / 8..end.0.div_ceil(8))?;
    let begins = out.len();
    out.extend_from_slice(old);
    out[begins] &= 0xFFu8 << within;
    // An empty stored block (three zero bits, then zeros up to a whole byte) leads back to a whole byte.
    let left = end.0 % 8;
    if left > 0 {
        *out.last_mut()? &= (1 << left) - 1;
    }
    if left == 0 || left > 5 {
        out.push(0);
    }
    out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
    out.extend(pack(&new[end.1..]).ok()?);
    Some(out)
}

/// From where to where `a` and `b` are the same around their middle.
pub fn same(a: &[u8], b: &[u8]) -> (usize, usize) {
    const STEP: usize = 4096;
    let len = a.len().min(b.len());
    let middle = len / 2;
    let mut hi = middle;
    while hi < len {
        let next = (hi + STEP).min(len);
        if a[hi..next] != b[hi..next] {
            break;
        }
        hi = next;
    }
    let mut lo = middle;
    while lo > 0 {
        let next = lo.saturating_sub(STEP);
        if a[next..lo] != b[next..lo] {
            break;
        }
        lo = next;
    }
    (lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn inflate(packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(packed).read_to_end(&mut out).unwrap();
        out
    }

    /// Something like code: words from a small stock, some noise, runs, and
    /// stretches that can't be packed (stored as they are).
    fn code(len: usize) -> Vec<u8> {
        let stock: Vec<[u8; 4]> = (0..700).map(|_| rand::random()).collect();
        let mut out = Vec::with_capacity(len + 64);
        while out.len() < len {
            match rand::random::<u8>() {
                0..=200 => out.extend_from_slice(&stock[rand::random::<usize>() % stock.len()]),
                201..=240 => out.push(rand::random()),
                255 if rand::random::<u8>() < 6 => out.extend((0..90_000).map(|_| rand::random::<u8>())),
                _ => out.extend(std::iter::repeat_n(rand::random::<u8>(), 60)),
            }
        }
        out.truncate(len);
        out
    }

    #[test]
    fn taken_over() {
        let mut taken = 0;
        for round in 0..12 {
            let old = code(1_500_000 + rand::random::<usize>() % 5000);
            let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(1 + round % 4 * 2));
            z.write_all(&old).unwrap();
            let packed = z.finish().unwrap();
            let (plain, blocks) = unpack(&packed, old.len()).unwrap();
            assert!(plain == old);
            // Nothing changed: the beginning packs to the very same blocks, at level 1.
            let whole = repack(&old, &packed, &blocks, (0, old.len()));
            assert!(whole.is_some_and(|o| inflate(&o) == old), "round {round}");
            // As signing: a few bytes near the start, the end anew and longer or shorter.
            let mut new = old.clone();
            for _ in 0..20 {
                new[rand::random::<usize>() % 9000] ^= 0x55;
            }
            new.truncate(old.len() - rand::random::<usize>() % 40_000);
            new.extend(code(rand::random::<usize>() % 90_000));
            let range = same(&old, &new);
            assert!(old[range.0..range.1] == new[range.0..range.1]);
            if let Some(out) = repack(&new, &packed, &blocks, range) {
                taken += 1;
                assert!(inflate(&out) == new, "round {round}");
            }
        }
        assert!(taken >= 9, "{taken} of 12");
    }

    #[test]
    fn too_little_or_broken() {
        let old = code(300_000);
        let packed = pack(&old).unwrap();
        let (_, blocks) = unpack(&packed, old.len()).unwrap();
        assert!(repack(&old, &packed, &blocks, (0, old.len())).is_none());
        assert!(repack(&old, &packed, &Vec::new(), (0, old.len())).is_none());
        assert!(unpack(&packed, old.len() - 1).is_none());
        assert!(unpack(&packed[..packed.len() / 2], old.len()).is_none());
        assert_eq!(same(b"", b"abc"), (0, 0));
        let (a, mut b) = (vec![1u8; 20_000], vec![1u8; 30_000]);
        assert_eq!(same(&a, &b), (0, 20_000));
        b[10_000] = 2;
        assert_eq!(same(&a, &b), (0, 10_000));
    }
}
