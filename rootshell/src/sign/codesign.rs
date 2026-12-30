//! Mach-O code signatures, written the way the device-verified BariStore
//! Python signer did (and Apple's codesign does): an embedded SuperBlob with a
//! CodeDirectory v0x20400 (SHA-256, 16 KiB pages), the designated requirement,
//! XML + DER entitlements, and a detached CMS SignedData carrying Apple's
//! 1.2.840.113635.100.9.1/.2 cdhash attributes.

use plist::{Dictionary, Value};
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::Digest;

use crate::der;
use sha2::Sha256;

pub const PAGE_SHIFT: u8 = 14;
pub const PAGE: usize = 1 << PAGE_SHIFT;

const LC_SEGMENT_64: u32 = 0x19;
const LC_CODE_SIGNATURE: u32 = 0x1D;
const LC_UUID: u32 = 0x1B;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const MH_EXECUTE: u32 = 2;

const CSMAGIC_REQUIREMENT: u32 = 0xFADE0C00;
const CSMAGIC_REQUIREMENTS: u32 = 0xFADE0C01;
const CSMAGIC_CODEDIRECTORY: u32 = 0xFADE0C02;
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xFADE0CC0;
const CSMAGIC_ENTITLEMENTS: u32 = 0xFADE7171;
const CSMAGIC_DER_ENTITLEMENTS: u32 = 0xFADE7172;
const CSMAGIC_BLOBWRAPPER: u32 = 0xFADE0B01;

const SLOT_CODEDIRECTORY: u32 = 0;
const SLOT_INFO: u32 = 1;
const SLOT_REQUIREMENTS: u32 = 2;
const SLOT_RESOURCES: u32 = 3;
const SLOT_ENTITLEMENTS: u32 = 5;
const SLOT_DER_ENTITLEMENTS: u32 = 7;
const SLOT_SIGNATURE: u32 = 0x10000;

/// What signs: the leaf certificate, its chain, the key, and the team.
pub struct Identity {
    pub leaf: Vec<u8>,
    pub chain: Vec<Vec<u8>>,
    pub key: RsaPrivateKey,
    pub team: String,
    pub common_name: String,
}

/// Per-binary inputs.
pub struct Target<'a> {
    pub identifier: &'a str,
    pub entitlements: Option<&'a Dictionary>,
    pub info_plist: Option<&'a [u8]>,
    pub code_resources: Option<&'a [u8]>,
    /// A library it's made to load as well (`weak_load`).
    pub load: Option<&'a str>,
    /// What's known of its pages' hashes.
    pub pages: Option<&'a Pages<'a>>,
}

/// The page hashes of the bytes a binary came with, for those that are still
/// as they came, and the hashes of all its pages once it's signed.
pub struct Pages<'a> {
    /// By page; all zeros: not known.
    pub came: &'a [[u8; 32]],
    /// From where to where the bytes to sign are as they came.
    pub same: (usize, usize),
    pub signed: std::sync::OnceLock<Vec<[u8; 32]>>,
}

impl Pages<'_> {
    fn known(&self, i: usize) -> Option<[u8; 32]> {
        let inside = self.same.0 <= i * PAGE && (i + 1) * PAGE <= self.same.1;
        self.came.get(i).copied().filter(|h| inside && *h != [0; 32])
    }
}

/// Code iOS loads: a program, a library or a bundle, thin or fat, by its
/// first 16 bytes. Not a Java class (it starts as a fat one does; its version
/// stands where the count of slices would), an object file or a dSYM's:
/// those are sealed as any other file (BariStore 1.6.4).
pub fn is_macho(data: &[u8]) -> bool {
    let Some(head) = data.get(..16) else { return false };
    let word = |at: usize| [head[at], head[at + 1], head[at + 2], head[at + 3]];
    match word(0) {
        [0xCA, 0xFE, 0xBA, 0xBE | 0xBF] => (1..=16).contains(&u32::from_be_bytes(word(4))),
        [0xCE | 0xCF, 0xFA, 0xED, 0xFE] => matches!(u32::from_le_bytes(word(12)), 2 | 6 | 8),
        [0xFE, 0xED, 0xFA, 0xCE | 0xCF] => matches!(u32::from_be_bytes(word(12)), 2 | 6 | 8),
        _ => false,
    }
}

#[derive(Clone, Copy)]
struct Segment {
    vmsize: u64,
    fileoff: u64,
    filesize: u64,
    cmd_offset: usize,
}

struct Thin<'a> {
    data: &'a [u8],
    filetype: u32,
    ncmds: u32,
    sizeofcmds: u32,
    text: Segment,
    linkedit: Segment,
    last_fileoff: u64,
    first_section: Option<u32>,
    signature: Option<(usize, u32, u32)>, // (cmd offset, dataoff, datasize)
    uuid: Option<String>,
    /// Where the last piece of the file a command names ends, the signature left out.
    named: u64,
}

/// The commands that name one piece of __LINKEDIT (linkedit_data_command), the
/// signature's left out: split info, function starts, data in code, the
/// libraries' requirements, the linker's hints, exports, fixups, atoms.
const LINKEDIT_DATA: [u32; 8] = [0x1E, 0x26, 0x29, 0x2B, 0x2E, 0x33, 0x34, 0x36];

/// (where, how long) of what the load command at `off` names in __LINKEDIT.
fn pieces(data: &[u8], off: usize, cmd: u32, size: usize) -> Vec<(u64, u64)> {
    let n = |i: usize| u64::from(le32(data, off + i));
    match cmd {
        c if LINKEDIT_DATA.contains(&c) && size >= 16 => vec![(n(8), n(12))],
        // LC_SYMTAB
        0x2 if size >= 24 => vec![(n(8), n(12) * 16), (n(16), n(20))],
        // LC_DYSYMTAB: contents, modules, references, indirect symbols, relocations
        0xB if size >= 80 => [(32, 8), (40, 56), (48, 4), (56, 4), (64, 8), (72, 8)].iter().map(|&(at, each)| (n(at), n(at + 4) * each)).collect(),
        // LC_DYLD_INFO, LC_DYLD_INFO_ONLY
        0x22 | 0x8000_0022 if size >= 48 => (8..48).step_by(8).map(|at| (n(at), n(at + 4))).collect(),
        // LC_NOTE
        0x31 if size >= 40 => vec![(le64(data, off + 24), le64(data, off + 32))],
        _ => vec![],
    }
}

fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
fn le64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

impl<'a> Thin<'a> {
    fn parse(data: &'a [u8]) -> Result<Thin<'a>, String> {
        if data.len() < 32 {
            return Err("truncated Mach-O".into());
        }
        match &data[..4] {
            [0xCF, 0xFA, 0xED, 0xFE] => {}
            [0xCE, 0xFA, 0xED, 0xFE] | [0xFE, 0xED, 0xFA, 0xCE] => return Err("this IPA contains a 32-bit binary; iOS 27 cannot run it".into()),
            _ => return Err("not a little-endian 64-bit Mach-O".into()),
        }
        let (filetype, ncmds, sizeofcmds) = (le32(data, 12), le32(data, 16), le32(data, 20));
        let end = 32 + sizeofcmds as usize;
        if end > data.len() {
            return Err("Mach-O load commands run past the file".into());
        }
        let (mut text, mut linkedit, mut last, mut first_section, mut signature, mut uuid) = (None, None, 0u64, None, None, None);
        let mut named = 0u64;
        let mut off = 32;
        for _ in 0..ncmds {
            if off + 8 > end {
                return Err("truncated load command".into());
            }
            let (cmd, size) = (le32(data, off), le32(data, off + 4) as usize);
            if size < 8 || off + size > end {
                return Err("bad load command size".into());
            }
            match cmd {
                LC_SEGMENT_64 => {
                    let name = &data[off + 8..off + 24];
                    let seg = Segment { vmsize: le64(data, off + 32), fileoff: le64(data, off + 40),
                                        filesize: le64(data, off + 48), cmd_offset: off };
                    if seg.filesize > 0 {
                        last = last.max(seg.fileoff);
                    }
                    let nsects = le32(data, off + 64) as usize;
                    let mut first = |o: u32| if o != 0 {
                        first_section = Some(first_section.map_or(o, |f: u32| f.min(o)));
                    };
                    for i in 0..nsects {
                        let s = off + 72 + i * 80;
                        if s + 80 > off + size {
                            break;
                        }
                        // Zero-filled ones take no room in the file.
                        if !matches!(le32(data, s + 64) & 0xFF, 0x1 | 0xC | 0x12) {
                            first(le32(data, s + 48));
                        }
                    }
                    if nsects == 0 && seg.filesize > 0 {
                        first(u32::try_from(seg.fileoff).unwrap_or(0));
                    }
                    if name.starts_with(b"__TEXT\0") {
                        text = Some(seg);
                    } else if name.starts_with(b"__LINKEDIT\0") {
                        linkedit = Some(seg);
                    }
                }
                LC_CODE_SIGNATURE if size >= 16 => signature = Some((off, le32(data, off + 8), le32(data, off + 12))),
                LC_UUID if size >= 24 => uuid = Some(hex::encode_upper(&data[off + 8..off + 24])),
                _ => {
                    for (at, n) in pieces(data, off, cmd, size) {
                        if at != 0 && n != 0 {
                            named = named.max(at.saturating_add(n));
                        }
                    }
                }
            }
            off += size;
        }
        Ok(Thin {
            data, filetype, ncmds, sizeofcmds,
            text: text.ok_or("no __TEXT segment")?,
            linkedit: linkedit.ok_or("no __LINKEDIT segment")?,
            last_fileoff: last, first_section, signature, uuid, named,
        })
    }

    /// Where the code to sign ends and its signature goes: over the one it has.
    /// Tools that change a library often leave that one badly: with bytes after
    /// it, shorter than the file, empty, or cut off (BariStore's issue 133). It
    /// is replaced all the same when nothing a load command names lies behind
    /// it, as ldid and SideStore do; bytes after __LINKEDIT, which nothing
    /// loads, are left out.
    fn code_end(&self) -> Result<usize, String> {
        if self.linkedit.fileoff != self.last_fileoff {
            return Err("__LINKEDIT is not the last segment; this binary cannot be re-signed safely".into());
        }
        let len = self.data.len() as u64;
        let linkedit_end = self.linkedit.fileoff.saturating_add(self.linkedit.filesize);
        if let Some((_, dataoff, datasize)) = self.signature {
            let dataoff = u64::from(dataoff);
            if dataoff + u64::from(datasize) == len && linkedit_end == len {
                return Ok(dataoff as usize);
            }
            if self.linkedit.fileoff <= dataoff && dataoff <= len && self.named <= dataoff {
                return Ok(dataoff as usize);
            }
        }
        let end = linkedit_end.max(self.named);
        if end > len {
            return Err("the binary ends early".into());
        }
        Ok(end as usize)
    }

    fn patched(&self, dataoff: usize, datasize: usize) -> Result<Vec<u8>, String> {
        let mut d = self.data.to_vec();
        match self.signature {
            Some((off, _, _)) => {
                d[off + 8..off + 12].copy_from_slice(&(dataoff as u32).to_le_bytes());
                d[off + 12..off + 16].copy_from_slice(&(datasize as u32).to_le_bytes());
            }
            None => {
                let at = 32 + self.sizeofcmds as usize;
                if self.first_section.map_or(true, |f| (f as usize) < at + 16) {
                    return Err("no room for a signature load command".into());
                }
                d[16..20].copy_from_slice(&(self.ncmds + 1).to_le_bytes());
                d[20..24].copy_from_slice(&(self.sizeofcmds + 16).to_le_bytes());
                for (i, v) in [LC_CODE_SIGNATURE, 16, dataoff as u32, datasize as u32].iter().enumerate() {
                    d[at + i * 4..at + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        let size = (dataoff as u64 - self.linkedit.fileoff) + datasize as u64;
        let vmsize = self.linkedit.vmsize.max((size + 16383) & !16383);
        let c = self.linkedit.cmd_offset;
        d[c + 32..c + 40].copy_from_slice(&vmsize.to_le_bytes());
        d[c + 48..c + 56].copy_from_slice(&size.to_le_bytes());
        Ok(d)
    }
}

/// `data`, a thin Mach-O, loading the library at `path` too: last, so that no
/// library already there changes place, and weakly, so that the program still
/// opens without it. An error when it has no room.
pub fn weak_load(data: &[u8], path: &str) -> Result<Vec<u8>, String> {
    let mach = Thin::parse(data)?;
    let size = (24 + path.len() + 1 + 7) & !7;
    let at = 32 + mach.sizeofcmds as usize;
    // Room for a signature's command too, which `patched` may add.
    let end = at + size + 16;
    if mach.first_section.is_none_or(|f| (f as usize) < end) || !data.get(at..end).is_some_and(|d| d[..size].iter().all(|b| *b == 0)) {
        return Err("no room for another library to load".into());
    }
    let mut d = data.to_vec();
    d[16..20].copy_from_slice(&(mach.ncmds + 1).to_le_bytes());
    d[20..24].copy_from_slice(&(mach.sizeofcmds + size as u32).to_le_bytes());
    // The name after 24 bytes, a timestamp, and the versions the library has: 1.0 and 1.0.
    for (i, v) in [LC_LOAD_WEAK_DYLIB, size as u32, 24, 2, 0x10000, 0x10000].iter().enumerate() {
        d[at + i * 4..at + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    d[at + 24..at + 24 + path.len()].copy_from_slice(path.as_bytes());
    Ok(d)
}

/// (where its load commands end, where its first section's bytes start) of a
/// thin Mach-O.
pub fn commands_room(data: &[u8]) -> Result<(usize, Option<usize>), String> {
    let m = Thin::parse(data)?;
    Ok((32 + m.sizeofcmds as usize, m.first_section.map(|f| f as usize)))
}

pub fn macho_uuid(data: &[u8]) -> Option<String> {
    Thin::parse(data).ok().and_then(|t| t.uuid)
}

fn blob(magic: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = magic.to_be_bytes().to_vec();
    out.extend_from_slice(&(payload.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn padded(raw: &[u8]) -> Vec<u8> {
    let mut out = (raw.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(raw);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// identifier "X" and anchor apple generic and certificate leaf[subject.CN] = "CN"
/// and certificate 1[field.1.2.840.113635.100.6.2.1] exists
pub fn requirements(identifier: &str, common_name: &str) -> Vec<u8> {
    let wwdr = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x63, 0x64, 0x06, 0x02, 0x01];
    let mut e = Vec::new();
    let w = |e: &mut Vec<u8>, v: u32| e.extend_from_slice(&v.to_be_bytes());
    w(&mut e, 1);
    w(&mut e, 6); w(&mut e, 2); e.extend(padded(identifier.as_bytes()));
    w(&mut e, 6); w(&mut e, 15);
    w(&mut e, 6); w(&mut e, 11); w(&mut e, 0);
    e.extend(padded(b"subject.CN")); w(&mut e, 1); e.extend(padded(common_name.as_bytes()));
    w(&mut e, 14); w(&mut e, 1); e.extend(padded(&wwdr)); w(&mut e, 0);
    let inner = blob(CSMAGIC_REQUIREMENT, &e);
    let mut out = Vec::new();
    for v in [CSMAGIC_REQUIREMENTS, 20 + inner.len() as u32, 1, 3, 20] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend(inner);
    out
}

/// Dictionary with keys sorted (recursively), as codesign writes plists.
pub fn sorted(d: &Dictionary) -> Dictionary {
    let mut keys: Vec<&String> = d.keys().collect();
    keys.sort();
    let mut out = Dictionary::new();
    for k in keys {
        let v = match &d[k] {
            Value::Dictionary(inner) => Value::Dictionary(sorted(inner)),
            other => other.clone(),
        };
        out.insert(k.clone(), v);
    }
    out
}

pub fn plist_xml(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    plist::to_writer_xml(&mut out, value).expect("plist to memory");
    out
}

fn der_value(v: &Value) -> Result<Vec<u8>, String> {
    Ok(match v {
        Value::Boolean(b) => der::tlv(0x01, &[if *b { 0xFF } else { 0 }]),
        Value::String(s) => der::utf8(s),
        Value::Integer(i) => der::int(i.as_unsigned().ok_or("negative entitlement integer")?),
        Value::Data(d) => der::octets(d),
        Value::Array(items) => der::tlv(0x30, &items.iter().map(der_value).collect::<Result<Vec<_>, _>>()?.concat()),
        Value::Dictionary(d) => der::tlv(0xB0, &der_entries(d)?),
        other => return Err(format!("entitlement value {other:?} cannot be encoded")),
    })
}

fn der_entries(d: &Dictionary) -> Result<Vec<u8>, String> {
    let mut keys: Vec<&String> = d.keys().collect();
    keys.sort();
    let mut out = Vec::new();
    for k in keys {
        out.extend(der::seq(&[der::utf8(k), der_value(&d[k])?]));
    }
    Ok(out)
}

pub fn der_entitlements(d: &Dictionary) -> Result<Vec<u8>, String> {
    Ok(der::tlv(0x70, &[der::int(1), der::tlv(0xB0, &der_entries(d)?)].concat()))
}

#[allow(clippy::too_many_arguments)]
fn code_directory(identifier: &str, team: &str, code_limit: usize, specials: &[(u32, [u8; 32])],
                  pages: &[[u8; 32]], exec_base: u64, exec_limit: u64, exec_flags: u64) -> Vec<u8> {
    let mut ident = identifier.as_bytes().to_vec();
    ident.push(0);
    let mut team_bytes = Vec::new();
    if !team.is_empty() {
        team_bytes.extend_from_slice(team.as_bytes());
        team_bytes.push(0);
    }
    let highest = specials.iter().map(|(s, _)| *s).max().unwrap_or(0);
    let header = 0x58usize;
    let team_offset = if team.is_empty() { 0 } else { header + ident.len() };
    let hash_offset = header + ident.len() + team_bytes.len() + highest as usize * 32;
    let total = hash_offset + pages.len() * 32;
    let mut d = Vec::with_capacity(total);
    for v in [CSMAGIC_CODEDIRECTORY, total as u32, 0x20400, 0, hash_offset as u32, header as u32,
              highest, pages.len() as u32, code_limit as u32] {
        d.extend_from_slice(&v.to_be_bytes());
    }
    d.extend_from_slice(&[32, 2, 0, PAGE_SHIFT]);
    for v in [0u32, 0, team_offset as u32, 0] {
        d.extend_from_slice(&v.to_be_bytes());
    }
    for v in [0u64, exec_base, exec_limit, exec_flags] {
        d.extend_from_slice(&v.to_be_bytes());
    }
    debug_assert_eq!(d.len(), header);
    d.extend(ident);
    d.extend(team_bytes);
    for slot in (1..=highest).rev() {
        let hash = specials.iter().find(|(s, _)| *s == slot).map(|(_, h)| *h).unwrap_or([0; 32]);
        d.extend_from_slice(&hash);
    }
    for p in pages {
        d.extend_from_slice(p);
    }
    d
}

fn superblob(mut blobs: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    blobs.sort_by_key(|(slot, _)| *slot);
    let index_size = 12 + 8 * blobs.len();
    let mut index = Vec::new();
    let mut body = Vec::new();
    for (slot, payload) in &blobs {
        index.extend_from_slice(&slot.to_be_bytes());
        index.extend_from_slice(&((index_size + body.len()) as u32).to_be_bytes());
        body.extend_from_slice(payload);
    }
    let mut out = Vec::new();
    for v in [CSMAGIC_EMBEDDED_SIGNATURE, (index_size + body.len()) as u32, blobs.len() as u32] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend(index);
    out.extend(body);
    out
}

fn attribute(oid: &str, values: &[Vec<u8>]) -> Vec<u8> {
    der::seq(&[der::oid(oid), der::set(values)])
}

fn algorithm(oid: &str) -> Vec<u8> {
    der::seq(&[der::oid(oid), der::null()])
}

/// Detached CMS SignedData over the CodeDirectory. `sign` false: the same
/// structure with a blank signature, to learn its size without the RSA
/// operation (an RSA signature is as long as the key, the time a
/// fixed-width UTCTime: the size never depends on what is signed).
pub fn cms(code_directory: &[u8], id: &Identity, sign: bool) -> Result<Vec<u8>, String> {
    let digest = Sha256::digest(code_directory);
    let info = der::cert_info(&id.leaf)?;
    let issuer_and_serial = der::seq(&[info.issuer.to_vec(), info.serial.to_vec()]);
    let mut cdhashes = Dictionary::new();
    cdhashes.insert("cdhashes".into(), Value::Array(vec![Value::Data(digest[..20].to_vec())]));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let attributes = vec![
        attribute("1.2.840.113549.1.9.3", &[der::oid("1.2.840.113549.1.7.1")]),
        attribute("1.2.840.113549.1.9.5", &[der::utc_time(now)]),
        attribute("1.2.840.113549.1.9.4", &[der::octets(&digest)]),
        attribute("1.2.840.113635.100.9.2", &[der::seq(&[der::oid("2.16.840.1.101.3.4.2.1"), der::octets(&digest)])]),
        attribute("1.2.840.113635.100.9.1", &[der::octets(&plist_xml(&Value::Dictionary(cdhashes)))]),
    ];
    let mut sorted_attrs = attributes;
    sorted_attrs.sort();
    let signed = der::set(&sorted_attrs);
    let signature = if sign {
        id.key.sign(Pkcs1v15Sign::new::<sha2::Sha256>(), &Sha256::digest(&signed))
            .map_err(|e| format!("RSA signing failed: {e}"))?
    } else {
        vec![0; rsa::traits::PublicKeyParts::size(&id.key)]
    };
    let signer = der::seq(&[
        der::int(1),
        issuer_and_serial,
        algorithm("2.16.840.1.101.3.4.2.1"),
        der::ctx(0, &sorted_attrs.concat()),
        algorithm("1.2.840.113549.1.1.1"),
        der::octets(&signature),
    ]);
    let mut certs: Vec<Vec<u8>> = std::iter::once(id.leaf.clone()).chain(id.chain.iter().cloned()).collect();
    certs.sort();
    let signed_data = der::seq(&[
        der::int(1),
        der::set(&[algorithm("2.16.840.1.101.3.4.2.1")]),
        der::seq(&[der::oid("1.2.840.113549.1.7.1")]),
        der::ctx(0, &certs.concat()),
        der::set(&[signer]),
    ]);
    Ok(der::seq(&[der::oid("1.2.840.113549.1.7.2"), der::ctx(0, &signed_data)]))
}

/// Signs one architecture in one pass. The signature's size is known before
/// any page is hashed (the CMS has the same size whatever it signs), so the
/// header that announces it is written first, every page hashed once, and
/// one RSA signature made (it took up to four rounds, each signed).
fn sign_thin(data: &[u8], t: &Target, id: &Identity) -> Result<Vec<u8>, String> {
    let before = data;
    let loading;
    let data = match t.load {
        Some(path) => {
            loading = weak_load(data, path)?;
            &loading[..]
        }
        None => data,
    };
    let mach = Thin::parse(data)?;
    let code_end = mach.code_end()?;
    let dataoff = (code_end + 15) & !15;
    let sha = |b: &[u8]| -> [u8; 32] { Sha256::digest(b).into() };
    let req = requirements(t.identifier, &id.common_name);
    let mut specials = vec![(SLOT_REQUIREMENTS, sha(&req))];
    if let Some(info) = t.info_plist {
        specials.push((SLOT_INFO, sha(info)));
    }
    if let Some(res) = t.code_resources {
        specials.push((SLOT_RESOURCES, sha(res)));
    }
    let mut blobs = vec![(SLOT_REQUIREMENTS, req)];
    if let Some(ent) = t.entitlements {
        let xml = blob(CSMAGIC_ENTITLEMENTS, &plist_xml(&Value::Dictionary(sorted(ent))));
        let der_ent = blob(CSMAGIC_DER_ENTITLEMENTS, &der_entitlements(ent)?);
        specials.push((SLOT_ENTITLEMENTS, sha(&xml)));
        specials.push((SLOT_DER_ENTITLEMENTS, sha(&der_ent)));
        blobs.push((SLOT_ENTITLEMENTS, xml));
        blobs.push((SLOT_DER_ENTITLEMENTS, der_ent));
    }
    let mut flags = 0u64;
    if mach.filetype == MH_EXECUTE {
        flags = 1;
        if let Some(ent) = t.entitlements {
            let on = |k: &str| ent.get(k).and_then(Value::as_boolean) == Some(true);
            if on("com.apple.private.amfi.can-load-cdhash") { flags |= 0x100; }
            if on("com.apple.private.amfi.can-execute-cdhash") { flags |= 0x200; }
        }
    }
    let (exec_base, exec_limit) = (mach.text.fileoff, mach.text.fileoff + mach.text.filesize);
    let directory = |pages: &[[u8; 32]]| code_directory(t.identifier, &id.team, dataoff, &specials, pages, exec_base,
                                                        exec_limit, flags);
    let blank = directory(&vec![[0; 32]; dataoff.div_ceil(PAGE)]);
    let wrapper_len = 8 + cms(&blank, id, false)?.len();
    let size = (12 + 8 * (blobs.len() + 2) + blank.len() + wrapper_len
        + blobs.iter().map(|(_, b)| b.len()).sum::<usize>() + 15) & !15;
    let mut out = mach.patched(dataoff, size)?;
    out.truncate(code_end);
    out.resize(dataoff, 0);
    let pages = page_hashes(&out, |i| {
        let at = i * PAGE..(i + 1) * PAGE;
        t.pages.and_then(|p| p.known(i)).filter(|_| out.get(at.clone()).is_some_and(|new| before.get(at) == Some(new)))
    });
    let cd = directory(&pages);
    if let Some(p) = t.pages {
        let _ = p.signed.set(pages);
    }
    blobs.push((SLOT_SIGNATURE, blob(CSMAGIC_BLOBWRAPPER, &cms(&cd, id, true)?)));
    blobs.push((SLOT_CODEDIRECTORY, cd));
    let mut sb = superblob(blobs);
    sb.resize((sb.len() + 15) & !15, 0);
    if sb.len() != size {
        return Err(format!("the signature of {} came out at {} bytes, not {size}", t.identifier, sb.len()));
    }
    out.extend(sb);
    Ok(out)
}

/// SHA-256 of each page of `body`, the page answering every 64 pages. In iSH
/// four pages at a time (`crate::fast`), on several threads, and only those
/// `known` has none for.
#[cfg(feature = "ish")]
pub fn page_hashes(body: &[u8], known: impl Fn(usize) -> Option<[u8; 32]>) -> Vec<[u8; 32]> {
    let mut out: Vec<Option<[u8; 32]>> = (0..body.len().div_ceil(PAGE)).map(known).collect();
    // The runs still to hash, 64 pages each at most.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for i in (0..out.len()).filter(|i| out[*i].is_none()) {
        match runs.last_mut() {
            Some(r) if r.1 == i && r.1 - r.0 < 64 => r.1 += 1,
            _ => runs.push((i, i + 1)),
        }
    }
    let hashed = crate::rt::side_by_side(&runs, &|| {}, |&(from, to)| {
        crate::rt::check_in();
        let pages = &body[from * PAGE..(to * PAGE).min(body.len())];
        #[cfg(ish_x86)]
        return crate::fast::sha256::pages(pages);
        #[cfg(not(ish_x86))]
        pages.chunks(PAGE).map(|page| <[u8; 32]>::from(Sha256::digest(page))).collect::<Vec<_>>()
    });
    for (&(from, _), hashes) in runs.iter().zip(hashed) {
        for (i, h) in hashes.into_iter().enumerate() {
            out[from + i] = Some(h);
        }
    }
    out.into_iter().map(|h| h.expect("every page hashed")).collect()
}

#[cfg(not(feature = "ish"))]
pub fn page_hashes(body: &[u8], _: impl Fn(usize) -> Option<[u8; 32]>) -> Vec<[u8; 32]> {
    (0..body.len().div_ceil(PAGE)).map(|i| {
        if i % 64 == 0 {
            crate::rt::check_in();
        }
        Sha256::digest(&body[i * PAGE..((i + 1) * PAGE).min(body.len())]).into()
    }).collect()
}

/// The JIT requests an app makes of a debugger, as the little-endian words
/// of their instructions: `brk #0xf00d` (StikDebug's universal.js) and
/// `brk #0x69` (legacy.js). Found in an app's code when it is signed, they
/// say how to answer its JIT when StikDebug's lists do not name it
/// (device/jit.rs).
pub const JIT_REQUESTS: [([u8; 4], &str); 2] = [([0xa0, 0x01, 0x3e, 0xd4], "universal"), ([0x20, 0x0d, 0x20, 0xd4], "legacy")];

/// The kinds of JIT request in a Mach-O's code (its __TEXT; a fat one's
/// first slice of 64 bits), sorted.
pub fn jit_requests(data: &[u8]) -> Vec<String> {
    let thin = if data.starts_with(&[0xCA, 0xFE, 0xBA]) {
        match fat_slices(data).ok().and_then(|s| s.iter().find(|s| !is_32bit(s.3)).map(|s| s.3)) {
            Some(slice) => slice,
            None => return Vec::new(),
        }
    } else {
        data
    };
    let Ok(mach) = Thin::parse(thin) else { return Vec::new() };
    let start = mach.text.fileoff as usize;
    let end = (start + mach.text.filesize as usize).min(thin.len());
    let code = thin.get(start..end).unwrap_or(&[]);
    let mut found: Vec<String> = JIT_REQUESTS.iter()
        .filter(|(word, _)| code.chunks_exact(4).any(|w| w == word)).map(|(_, kind)| kind.to_string()).collect();
    found.sort();
    found
}

/// (cpu, subtype, align, bytes) of each slice of a fat Mach-O, with the
/// 32-bit header or the 64-bit one (FAT_MAGIC_64: offsets and sizes of 64
/// bits).
fn fat_slices(data: &[u8]) -> Result<Vec<(u32, u32, u32, &[u8])>, String> {
    let be = |o: usize| u32::from_be_bytes(data[o..o + 4].try_into().unwrap());
    let wide = data.starts_with(&[0xCA, 0xFE, 0xBA, 0xBF]);
    let step = if wide { 32 } else { 20 };
    let count = if data.len() >= 8 { be(4) as usize } else { 0 };
    if !(1..=16).contains(&count) || data.len() < 8 + count * step {
        return Err("bad fat header".into());
    }
    (0..count).map(|i| {
        let b = 8 + i * step;
        let long = |o: usize| u64::from(be(b + o)) << 32 | u64::from(be(b + o + 4));
        let (off, size, align) = if wide { (long(8), long(16), be(b + 24)) }
                                 else { (be(b + 8).into(), be(b + 12).into(), be(b + 16)) };
        let end = off.checked_add(size).filter(|e| *e <= data.len() as u64).ok_or("fat slice runs past the file")?;
        Ok((be(b), be(b + 4), align, &data[off as usize..end as usize]))
    }).collect()
}

fn is_32bit(data: &[u8]) -> bool {
    data.starts_with(&[0xCE, 0xFA, 0xED, 0xFE]) || data.starts_with(&[0xFE, 0xED, 0xFA, 0xCE])
}

/// `is_macho` of a whole file that iOS can load: a fat one's slices are code
/// too, one of 64 bits at least. A fat static library, a broken header or
/// 32-bit code alone is sealed as any other file.
pub fn is_loadable(data: &[u8]) -> bool {
    if !is_macho(data) || data[0] != 0xCA {
        return is_macho(data) && !is_32bit(data);
    }
    fat_slices(data).is_ok_and(|all| all.iter().all(|s| is_macho(s.3)) && !all.iter().all(|s| is_32bit(s.3)))
}

/// Signs a thin or fat Mach-O. A fat one gets the 32-bit header, which iOS
/// reads everywhere; it had the 64-bit one only for room an IPA's binaries
/// never need. Its 32-bit slices are left out: no iOS since 11 runs them.
pub fn sign_macho(data: &[u8], t: &Target, id: &Identity) -> Result<Vec<u8>, String> {
    let magic = u32::from_be_bytes(data.get(..4).ok_or("empty binary")?.try_into().unwrap());
    if magic != 0xCAFEBABE && magic != 0xCAFEBABF {
        return sign_thin(data, t, id);
    }
    let mut slices = Vec::new();
    let mut listed = fat_slices(data)?;
    if !listed.iter().all(|s| is_32bit(s.3)) {
        listed.retain(|s| !is_32bit(s.3));
    }
    for (cpu, sub, align, slice) in listed {
        if align > 24 {
            return Err("bad fat header".into());
        }
        slices.push((cpu, sub, align.max(4), sign_thin(slice, &Target { pages: None, ..*t }, id)?));
    }
    let count = slices.len();
    let mut out = (0xCAFEBABEu32).to_be_bytes().to_vec();
    out.extend_from_slice(&(count as u32).to_be_bytes());
    let mut pos = 8 + count * 20;
    let mut placed = Vec::new();
    for (_, _, align, d) in &slices {
        let boundary = 1usize << align;
        pos = (pos + boundary - 1) & !(boundary - 1);
        placed.push(pos);
        pos += d.len();
    }
    for ((cpu, sub, align, d), at) in slices.iter().zip(&placed) {
        for v in [*cpu, *sub, *at as u32, d.len() as u32, *align] {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    for ((_, _, _, d), at) in slices.iter().zip(&placed) {
        out.resize(*at, 0);
        out.extend_from_slice(d);
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A thin arm64 executable: __TEXT (one section at 0x1000, a pattern)
    /// and an empty __LINKEDIT at the end, unsigned.
    pub fn macho(text: usize) -> Vec<u8> {
        let mut d = vec![0u8; text + 0x4000];
        let put32 = |d: &mut [u8], at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |d: &mut [u8], at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (i, v) in [0xFEED_FACF, 0x0100_000C, 0, MH_EXECUTE, 2, 152 + 72, 0, 0].into_iter().enumerate() {
            put32(&mut d, i * 4, v);
        }
        let segment = |d: &mut Vec<u8>, at: usize, size: u32, name: &[u8], fileoff: u64, filesize: u64, nsects: u32| {
            put32(d, at, LC_SEGMENT_64);
            put32(d, at + 4, size);
            d[at + 8..at + 8 + name.len()].copy_from_slice(name);
            put64(d, at + 24, 0x1_0000_0000 + fileoff);
            put64(d, at + 32, filesize);
            put64(d, at + 40, fileoff);
            put64(d, at + 48, filesize);
            put32(d, at + 64, nsects);
        };
        segment(&mut d, 32, 152, b"__TEXT", 0, text as u64, 1);
        d[104..110].copy_from_slice(b"__text");
        d[120..126].copy_from_slice(b"__TEXT");
        put32(&mut d, 104 + 48, 0x1000);
        segment(&mut d, 184, 72, b"__LINKEDIT", text as u64, 0x4000, 0);
        for (i, b) in d[0x1000..text].iter_mut().enumerate() {
            *b = (i * 13 / 7) as u8;
        }
        d
    }

    /// A self-signed identity from openssl (its key and certificate).
    pub fn identity() -> Identity {
        let dir = crate::state::scratch("id");
        std::fs::create_dir_all(&dir).unwrap();
        let (key, cert) = (dir.join("k.pem"), dir.join("c.der"));
        assert!(std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=Apple Development: Test/OU=TEAMID1234",
                   "-days", "1", "-outform", "DER", "-keyout", key.to_str().unwrap(), "-out", cert.to_str().unwrap()])
            .output().unwrap().status.success());
        use rsa::pkcs8::DecodePrivateKey;
        let id = Identity {
            leaf: std::fs::read(&cert).unwrap(),
            chain: vec![],
            key: RsaPrivateKey::from_pkcs8_pem(&std::fs::read_to_string(&key).unwrap()).unwrap(),
            team: "TEAMID1234".into(),
            common_name: "Apple Development: Test".into(),
        };
        let _ = std::fs::remove_dir_all(&dir);
        id
    }

    /// The blob at `slot` of a signed binary's superblob.
    pub fn blob_at(signed: &[u8], slot: u32) -> Option<Vec<u8>> {
        let (_, dataoff, _) = Thin::parse(signed).ok()?.signature?;
        let sb = &signed[dataoff as usize..];
        let be = |o: usize| u32::from_be_bytes(sb[o..o + 4].try_into().unwrap()) as usize;
        (0..be(8)).find(|i| be(12 + i * 8) == slot as usize).map(|i| {
            let at = be(16 + i * 8);
            sb[at..at + be(at + 4)].to_vec()
        })
    }

    /// One pass gives a signature of the size its load command announces,
    /// page hashes of the final bytes, and a CMS OpenSSL verifies.
    #[test]
    fn a_library_is_loaded_weakly() {
        const PATH: &str = "@loader_path/Frameworks/SignInCourier.dylib";
        let exe = macho(0x8000);
        let d = weak_load(&exe, PATH).unwrap();
        assert_eq!(d.len(), exe.len());
        let (before, after) = (Thin::parse(&exe).unwrap(), Thin::parse(&d).unwrap());
        assert_eq!((after.ncmds, after.sizeofcmds), (before.ncmds + 1, before.sizeofcmds + 72));
        let at = 32 + before.sizeofcmds as usize;
        assert_eq!([0, 4, 8, 12, 16, 20].map(|o| le32(&d, at + o)), [LC_LOAD_WEAK_DYLIB, 72, 24, 2, 0x10000, 0x10000]);
        assert_eq!(&d[at + 24..at + 24 + PATH.len() + 1], format!("{PATH}\0").as_bytes());
        assert_eq!((&d[at + 72..], &d[32..at]), (&exe[at + 72..], &exe[32..at]), "nothing else changes");
        assert!(weak_load(&exe, &"x".repeat(5000)).is_err());
        let mut full = exe.clone();
        full[104 + 48..104 + 52].copy_from_slice(&(at as u32 + 40).to_le_bytes()); // the code starts right after
        assert!(weak_load(&full, PATH).is_err());
    }

    /// BariStore's issue 133: a signature with bytes after it, of a wrong length, empty or cut off is replaced, and
    /// nothing a load command names is lost.
    #[test]
    fn a_signature_left_badly_is_replaced() {
        let id = identity();
        let target = Target { identifier: "WCDuoStyle.dylib", entitlements: None, info_plist: None, code_resources: None, load: None, pages: None };
        let sign = |d: &[u8]| sign_macho(d, &target, &id);
        let changed = |d: &[u8], values: &[(usize, u32)]| {
            let mut d = d.to_vec();
            for &(o, v) in values {
                d[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
            d
        };
        let longer = |d: &[u8]| [d, &[0u8; 16][..]].concat();
        let good = sign(&macho(0x8000)).unwrap();
        let (command, at, size) = Thin::parse(&good).unwrap().signature.unwrap();
        let at = at as usize;
        for bad in [longer(&good), changed(&good, &[(command + 12, size - 8)]), changed(&good, &[(command + 12, size + 8)]),
                    good[..at + 100].to_vec(), good[..at].to_vec()] {
            assert_eq!(sign(&bad).unwrap()[..at], good[..at]);
        }
        let empty = changed(&good, &[(command + 8, 0), (command + 12, 0)]);
        for bad in [longer(&empty), empty, longer(&macho(0x8000))] {
            let signed = sign(&bad).unwrap();
            let (_, from, length) = Thin::parse(&signed).unwrap().signature.unwrap();
            assert_eq!((from + length) as usize, signed.len());
        }
        // A symbol table behind the old signature stays.
        let plain = macho(0x8000);
        let n = le32(&plain, 20) as usize;
        let symbols = changed(&plain, &[(16, 3), (20, n as u32 + 24), (32 + n, 2), (36 + n, 24), (40 + n, 0x8000), (44 + n, 4),
                                        (48 + n, 0xBFF0), (52 + n, 16)]);
        let signed = sign(&symbols).unwrap();
        let (command, from, _) = Thin::parse(&signed).unwrap().signature.unwrap();
        assert_eq!((Thin::parse(&signed).unwrap().named, from), (0xC000, 0xC000));
        let early = sign(&changed(&signed, &[(command + 8, 0x9000)])).unwrap();
        assert_eq!(early[0x8000..0xC000], signed[0x8000..0xC000]);
        for cut in [&symbols[..0xBFF8], &signed[..0xBFF8], &macho(0x8000)[..0xB000]] {
            assert!(sign(cut).unwrap_err().contains("ends early"));
        }
    }

    /// A fat file, a slice each 0x4000: armv7 for a 32-bit one, else arm64.
    pub fn fat(slices: &[Vec<u8>], wide: bool) -> Vec<u8> {
        let (mut table, mut body, first) = (Vec::new(), Vec::new(), 0x4000usize);
        for d in slices {
            let (cpu, at) = (if is_32bit(d) { 12u32 } else { 0x0100_000C }, first + body.len());
            table.extend([cpu, 0].iter().flat_map(|v| v.to_be_bytes()));
            for v in [at, d.len()] {
                if wide { table.extend((v as u64).to_be_bytes()) } else { table.extend((v as u32).to_be_bytes()) }
            }
            table.extend(14u32.to_be_bytes());
            if wide { table.extend([0; 4]) }
            body.extend(d);
            body.resize(body.len().next_multiple_of(0x4000), 0);
        }
        let mut out = [if wide { 0xCAFEBABFu32 } else { 0xCAFEBABE }, slices.len() as u32].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>();
        out.extend(table);
        out.resize(first, 0);
        out.extend(body);
        out
    }

    /// The 64-bit fat header is signed as the 32-bit one is, an old file's
    /// armv7 slice left out; what iOS can't load is sealed as it is.
    #[test]
    fn fat_kinds() {
        let (id, m) = (identity(), macho(0x8000));
        let armv7 = [vec![0xCE, 0xFA, 0xED, 0xFE, 12, 0, 0, 0, 9, 0, 0, 0, 6, 0, 0, 0], vec![0; 0x1000]].concat();
        let target = Target { identifier: "x", entitlements: None, info_plist: None, code_resources: None, load: None, pages: None };
        let sign = |d: &[u8]| sign_macho(d, &target, &id);
        // The CMS has the time in it: up to the signature.
        let same = |d: &[u8]| d[..0x4000 + 0x8000].to_vec();
        let plain = sign(&fat(&[m.clone()], false)).unwrap();
        for d in [fat(&[m.clone()], true), fat(&[armv7.clone(), m.clone()], false), fat(&[armv7.clone(), m.clone()], true),
                  fat(&[m.clone(), armv7.clone()], true)] {
            assert!(is_loadable(&d));
            let signed = sign(&d).unwrap();
            assert_eq!((signed.len(), same(&signed)), (plain.len(), same(&plain)));
            assert_eq!(crate::sign::macho::first_slice(&d), m);
            assert_eq!(crate::sign::macho::first_head(&mut &d[..], d.len()).unwrap()[..32], m[..32]);
        }
        let two = sign(&fat(&[m.clone(), macho(0xC000)], true)).unwrap();
        let slices = fat_slices(&two).unwrap();
        assert_eq!(slices.len(), 2);
        assert!(slices.iter().all(|s| Thin::parse(s.3).unwrap().signature.is_some()));
        let archive = b"!<arch>\n".repeat(200);
        for d in [fat(&[archive], false), fat(&[armv7.clone()], false), armv7.clone(), fat(&[m.clone()], true)[..0x5000].to_vec(),
                  [&[0xCA, 0xFE, 0xBA, 0xBF][..], &[0xFF; 60]].concat()] {
            assert!(!is_loadable(&d));
        }
        assert!(sign(&fat(&[armv7], false)).unwrap_err().contains("32-bit"));
    }

    #[test]
    fn signature_in_one_pass() {
        let id = identity();
        let mut ent = Dictionary::new();
        ent.insert("get-task-allow".into(), Value::Boolean(true));
        let target = Target { identifier: "com.example.test", entitlements: Some(&ent), info_plist: Some(b"info"),
                              code_resources: Some(b"resources"), load: None, pages: None };
        let macho = macho(0x4_8000);
        let signed = sign_macho(&macho, &target, &id).unwrap();
        let thin = Thin::parse(&signed).unwrap();
        let (_, dataoff, datasize) = thin.signature.unwrap();
        assert_eq!(dataoff as usize, macho.len());
        assert_eq!(dataoff as usize + datasize as usize, signed.len());
        assert_eq!(thin.linkedit.fileoff + thin.linkedit.filesize, signed.len() as u64);
        let cd = blob_at(&signed, SLOT_CODEDIRECTORY).unwrap();
        let be = |o: usize| u32::from_be_bytes(cd[o..o + 4].try_into().unwrap()) as usize;
        let (hashes, slots, limit) = (be(16), be(28), be(32));
        assert_eq!(limit, dataoff as usize);
        assert_eq!(slots, limit.div_ceil(PAGE));
        for i in 0..slots {
            let page = &signed[i * PAGE..((i + 1) * PAGE).min(limit)];
            assert_eq!(&cd[hashes + i * 32..hashes + i * 32 + 32], &Sha256::digest(page)[..], "page {i}");
        }
        assert_eq!(&cd[hashes - 32..hashes], &Sha256::digest(b"info")[..]);
        assert_eq!(&cd[hashes - 96..hashes - 64], &Sha256::digest(b"resources")[..]);
        // Signed again: same size, the old signature replaced.
        let again = sign_macho(&signed, &target, &id).unwrap();
        assert_eq!(again.len(), signed.len());
        let wrapper = blob_at(&signed, SLOT_SIGNATURE).unwrap();
        let dir = crate::state::scratch("cms");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cd"), &cd).unwrap();
        std::fs::write(dir.join("sig"), &wrapper[8..]).unwrap();
        let out = std::process::Command::new("openssl")
            .args(["cms", "-verify", "-binary", "-inform", "DER", "-noverify", "-in", dir.join("sig").to_str().unwrap(),
                   "-content", dir.join("cd").to_str().unwrap(), "-out", "/dev/null"])
            .output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
