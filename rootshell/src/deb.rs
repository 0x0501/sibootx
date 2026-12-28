//! A tweak's .deb, read for the files in it (SideInstaller's deb.rs): an `ar`
//! archive of `debian-binary`, `control.tar.*` and `data.tar.*`, of which
//! only `data.tar` matters here. What built it decides how that's
//! compressed: Theos and dpkg-deb have made gzip, xz, lzma (the old "alone"
//! format), bzip2 and zstd ones over the years.
//!
//! Only regular files are taken. A package's links point at the jailbreak's
//! own paths (/var/jb/…), which mean nothing inside an app.

use std::collections::BTreeMap;
use std::io::{Read, Write};

pub const MAGIC: &[u8] = b"!<arch>\n";
/// A broken or hostile package may not fill the memory.
const MOST: usize = 1 << 30;
const TOO_BIG: &str = "it unpacks to more than 1 GB";
const CUT: &str = "it's cut short";

/// (name, bytes) of an `ar` archive. GNU names end in `/`; BSD ones longer
/// than 16 bytes are `#1/<length>`, with the name ahead of the data.
fn members(data: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    if !data.starts_with(MAGIC) {
        return Err("it isn't a .deb (no ar archive inside)".into());
    }
    let (mut out, mut at) = (Vec::new(), MAGIC.len());
    while at + 60 <= data.len() {
        let header = &data[at..at + 60];
        let size = std::str::from_utf8(&header[48..58]).ok().and_then(|s| s.trim().parse::<usize>().ok()).filter(|_| &header[58..] == b"`\n")
            .ok_or("its archive is damaged")?;
        let start = at + 60;
        let mut body = start.checked_add(size).and_then(|end| data.get(start..end)).ok_or(CUT)?;
        let mut name = String::from_utf8_lossy(&header[..16]).trim().to_string();
        if let Some(length) = name.strip_prefix("#1/").and_then(|n| n.parse::<usize>().ok()) {
            let (long, rest) = body.split_at(length.min(body.len()));
            (name, body) = (String::from_utf8_lossy(long).trim_end_matches('\0').to_string(), rest);
        }
        out.push((name.trim_end_matches('/').to_string(), body));
        at = start + size + (size & 1);         // each starts on an even offset
    }
    Ok(out)
}

/// What's unpacked: no more than `MOST`, the page answering in between.
#[derive(Default)]
struct Out(Vec<u8>);

impl Write for Out {
    fn write(&mut self, piece: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + piece.len() > MOST {
            return Err(std::io::Error::other(TOO_BIG));
        }
        crate::rt::check_in();
        self.0.extend_from_slice(piece);
        Ok(piece.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn said(e: impl std::fmt::Display + std::fmt::Debug) -> String {
    let (e, all) = (e.to_string(), format!("{e:?}"));
    if all.contains(TOO_BIG) {
        return TOO_BIG.into();
    }
    if ["UnexpectedEof", "UnexpectedEnd"].iter().any(|w| all.contains(w)) || e.contains("failed to fill whole buffer") {
        return CUT.into();
    }
    format!("its data couldn't be decompressed ({e})")
}

/// Everything `one` gets out of `data`, one stream after another: each takes
/// what it reads off the front.
fn whole(mut data: &[u8], one: impl Fn(&mut &[u8], &mut Out) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let mut out = Out::default();
    while !data.is_empty() {
        one(&mut data, &mut out)?;
        data = &data[data.iter().take_while(|b| **b == 0).count()..];
    }
    Ok(out.0)
}

/// `data` decompressed as its member's name says.
fn decompress(name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let read = |from: &mut dyn Read, out: &mut Out| std::io::copy(from, out).map(|_| ()).map_err(said);
    match name.rsplit('.').next().unwrap_or("") {
        "tar" => Ok(data.to_vec()),
        "gz" => whole(data, |d, out| if d.starts_with(&[0x1f, 0x8b][..d.len().min(2)]) {
            read(&mut flate2::bufread::GzDecoder::new(d), out)
        } else {
            Err("its data couldn't be decompressed (not gzip)".into())
        }),
        "xz" => whole(data, |d, out| lzma_rs::xz_decompress(d, out).map_err(said)),
        "lzma" => whole(data, |d, out| lzma_rs::lzma_decompress(d, out).map_err(said)),
        "bz2" => whole(data, |d, out| {
            let done = read(&mut bzip2_rs::DecoderReader::new(&mut *d), out);
            *d = &[];
            done
        }),
        "zst" => whole(data, |d, out| {
            use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
            match ruzstd::decoding::StreamingDecoder::new(&mut *d) {
                Ok(mut frame) => read(&mut frame, out),
                // One that holds nothing for a decompressor.
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame { length, .. })) => {
                    *d = d.get(length as usize..).ok_or(CUT)?;
                    Ok(())
                }
                Err(e) => Err(said(e)),
            }
        }),
        kind => Err(format!("its data is compressed as .{kind}, which siboot X can't read")),
    }
}

/// (name, whether it's a regular file, bytes) of a tar's entries, with the
/// long names GNU tar and POSIX's pax give ahead of one.
fn entries(tar: &[u8]) -> Result<Vec<(String, bool, &[u8])>, String> {
    let damaged = |what: &str| format!("its file list is damaged ({what})");
    let text = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b"")).into_owned();
    let number = |b: &[u8]| -> Option<usize> {
        if b[0] & 0x80 != 0 {           // GNU's, in base 256
            return b[b.len() - 8..].iter().try_fold(0usize, |n, c| n.checked_mul(256)?.checked_add(*c as usize));
        }
        let digits = text(b);
        if digits.trim().is_empty() { Some(0) } else { usize::from_str_radix(digits.trim(), 8).ok() }
    };
    let (mut out, mut at, mut long) = (Vec::new(), 0, None);
    while let Some(h) = tar.get(at..at + 512) {
        if h.iter().all(|b| *b == 0) {
            return Ok(out);
        }
        let sum: usize = h.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as usize }).sum();
        if number(&h[148..156]) != Some(sum) {
            return Err(damaged("a header's checksum"));
        }
        let size = number(&h[124..136]).ok_or_else(|| damaged("a size"))?;
        let body = (at + 512).checked_add(size).and_then(|end| tar.get(at + 512..end)).ok_or_else(|| damaged("it ends early"))?;
        at += 512 + size.div_ceil(512) * 512;
        match h[156] {
            b'L' => long = Some(text(body)),
            b'x' => long = pax_path(body).or(long),
            b'g' | b'K' => {}
            kind => {
                let prefix = if &h[257..263] == b"ustar\0" { text(&h[345..500]) } else { String::new() };
                let own = if prefix.is_empty() { text(&h[..100]) } else { format!("{prefix}/{}", text(&h[..100])) };
                let name = long.take().unwrap_or(own);
                let regular = matches!(kind, 0 | b'0' | b'7') && !name.ends_with('/');
                out.push((name, regular, body));
            }
        }
    }
    Ok(out)
}

/// The path in a pax header: lines of `<length> <key>=<value>\n`.
fn pax_path(mut data: &[u8]) -> Option<String> {
    let mut found = None;
    while let Some(space) = data.iter().position(|b| *b == b' ') {
        let length: usize = std::str::from_utf8(&data[..space]).ok()?.parse().ok()?;
        let line = data.get(space + 1..length.checked_sub(1)?)?;
        if let Some(path) = line.strip_prefix(b"path=") {
            found = Some(String::from_utf8_lossy(path).into_owned());
        }
        data = &data[length..];
    }
    found
}

/// The regular files a .deb installs, by path without its leading `./` or
/// `/`. Left out: links, a path that climbs out with `..`, and the `._` files
/// of a package made on a Mac, which a signed app mustn't have.
pub fn files(data: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let (name, packed) = members(data)?.into_iter().find(|(n, _)| n.starts_with("data.tar"))
        .ok_or("it has no data.tar, so it isn't a package of files")?;
    let tar = decompress(&name, packed)?;
    Ok(entries(&tar)?.into_iter().filter_map(|(name, regular, body)| {
        let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        let keep = regular && !parts.contains(&"..") && parts.last().is_some_and(|l| !l.starts_with("._"));
        keep.then(|| (parts.join("/"), body.to_vec()))
    }).collect())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use base64::Engine;

    pub fn archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for (name, data) in members {
            out.extend(format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 100644, data.len()).bytes());
            out.extend_from_slice(data);
            out.resize(out.len() + data.len() % 2, b'\n');
        }
        out
    }

    fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            let mut h = [0u8; 512];
            let mut put = |at: usize, s: &str| h[at..at + s.len()].copy_from_slice(s.as_bytes());
            put(0, &format!("./{name}"));
            put(100, "0000644\0");
            put(124, &format!("{:011o}\0", data.len()));
            put(148, "        ");
            put(156, "0");
            put(257, "ustar\x0000");
            let sum: usize = h.iter().map(|b| *b as usize).sum();
            h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(data).unwrap();
        z.finish().unwrap()
    }

    pub fn packed(files: &[(&str, &[u8])]) -> Vec<u8> {
        archive(&[("debian-binary", b"2.0\n"), ("data.tar.gz", &gzip(&tar(files)))])
    }

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../nodelab/test/vectors/deb.json")).unwrap()
    }

    fn vector(kind: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(vectors()[kind].as_str().unwrap()).unwrap()
    }

    #[test]
    fn a_deb_of_every_compression_is_read() {
        let want: BTreeMap<String, Vec<u8>> = [("Library/MobileSubstrate/DynamicLibraries/T.dylib".to_string(), b"dylib".repeat(3000)),
                                               ("usr/share/x".to_string(), vec![])].into();
        for kind in ["tar", "gz", "xz", "lzma", "bz2"] {
            assert_eq!(files(&vector(kind)).unwrap(), want, "{kind}");
        }
        let long = format!("Library/Application Support/{}/x", "n".repeat(120));
        for (kind, name) in [("gnu", &long), ("pax", &long), ("ustar", &format!("Library/{}/{}", "n".repeat(90), "m".repeat(60)))] {
            let found = files(&vector(&format!("tar-{kind}"))).unwrap();
            assert_eq!(found, [(name.clone(), b"abc".to_vec())].into(), "{kind}");
        }
        assert_eq!(files(&packed(&[("a", b"x"), ("../escape", b"x"), ("Library/._T.dylib", b"x")])).unwrap().keys().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn frames_the_zstd_tool_made() {
        let text: String = (0..400).map(|n| format!("tweak {n} loads {}\n", n * n % 97)).collect();
        let small = |b: &str| decompress("data.tar.zst", &base64::engine::general_purpose::STANDARD.decode(b).unwrap());
        assert_eq!((small("KLUv/SQAAQAAmenYUQ==").unwrap(), small("KLUv/QRYCQAAeCMRBIM=").unwrap()), (vec![], b"x".to_vec()));
        let data = include_bytes!("../../ashell/tests/tweak.zst");
        assert_eq!(decompress("data.tar.zst", data).unwrap(), text.as_bytes());
        // Two frames, with one to skip between them.
        let skip: Vec<u8> = [&0x184D2A50u32.to_le_bytes()[..], &3u32.to_le_bytes(), b"abc"].concat();
        assert_eq!(decompress("data.tar.zst", &[&data[..], &skip, data].concat()).unwrap(), text.repeat(2).as_bytes());
        for bad in [&data[..data.len() - 9], b"nothing"] {
            assert!(decompress("data.tar.zst", bad).is_err());
        }
    }

    #[test]
    fn what_is_wrong_with_a_package_is_said() {
        let gz = vector("gz");
        for (data, why) in [(b"PK\x03\x04".to_vec(), "isn't a .deb"), (archive(&[("debian-binary", b"2.0\n")]), "no data.tar"),
                            (archive(&[("data.tar.rar", b"x")]), ".rar"), (gz[..200].to_vec(), "cut short"),
                            (archive(&[("data.tar.gz", &gzip(&[b'x'; 99])[..14])]), "cut short"),
                            (archive(&[("data.tar.gz", b"garbage")]), "couldn't be decompressed")] {
            let said = files(&data).unwrap_err();
            assert!(said.contains(why), "{why}: {said}");
        }
        // Cut anywhere, it ends in words.
        for kind in ["gz", "xz", "lzma", "bz2"] {
            let data = decompressed_part(&vector(kind));
            for at in [0, 1, 5, 13, data.1.len() / 2, data.1.len() - 1] {
                let _ = decompress(&data.0, &data.1[..at]);
            }
        }
    }

    fn decompressed_part(deb: &[u8]) -> (String, Vec<u8>) {
        members(deb).unwrap().into_iter().find(|m| m.0.starts_with("data.tar")).map(|(n, d)| (n, d.to_vec())).unwrap()
    }
}
