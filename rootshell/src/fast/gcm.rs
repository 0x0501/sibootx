//! AES-GCM by tables, and rustls's cipher suites with it (see `super`).
//!
//! A table's entry is read at a place the key and the data decide, which on a
//! CPU of one's own can leak through its cache; code without tables is what
//! costs a tunnel its speed in iSH. The keys here are one connection's, and
//! whoever would time them has to be another app on the same iPhone, looking
//! through iSH's interpreter.

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::sync::{Arc, OnceLock};

use rustls::crypto::cipher::{make_tls12_aad, make_tls13_aad, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv,
                             KeyBlockShape, MessageDecrypter, MessageEncrypter, Nonce, OutboundOpaqueMessage,
                             OutboundPlainMessage, PrefixedPayload, Tls12AeadAlgorithm, Tls13AeadAlgorithm,
                             UnsupportedOperationError};
use rustls::crypto::{CipherSuiteCommon, CryptoProvider};
use rustls::{CipherSuite, ConnectionTrafficSecrets, ContentType, ProtocolVersion, SupportedCipherSuite,
             Tls12CipherSuite, Tls13CipherSuite};

const TAG: usize = 16;

const fn double(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

/// AES's S-box: the inverse in GF(2^8) (p runs through its powers of 3, q
/// through their inverses), then the affine step.
static SBOX: [u8; 256] = sbox();
const fn sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= double(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
}

/// SubBytes and MixColumns of a byte in each of a column's four places.
static ROUND: [[u32; 256]; 4] = {
    let s = sbox();
    let mut t = [[0u32; 256]; 4];
    let mut i = 0;
    while i < 256 {
        let (x, x2) = (s[i], double(s[i]));
        let column = u32::from_le_bytes([x2, x, x, x2 ^ x]);
        t[0][i] = column;
        t[1][i] = column.rotate_left(8);
        t[2][i] = column.rotate_left(16);
        t[3][i] = column.rotate_left(24);
        i += 1;
    }
    t
};

/// AES's forward direction, all GCM has use for. Blocks are four
/// little-endian words.
pub struct Aes {
    keys: [[u32; 4]; 15],
    rounds: usize,
}

impl Aes {
    /// `key`: 16 or 32 bytes.
    pub fn new(key: &[u8]) -> Aes {
        let given = key.len() / 4;
        let rounds = given + 6;
        let sub = |w: u32| u32::from_le_bytes(w.to_le_bytes().map(|b| SBOX[b as usize]));
        let mut w = [0u32; 60];
        for (w, k) in w.iter_mut().zip(key.chunks_exact(4)) {
            *w = u32::from_le_bytes(k.try_into().expect("four bytes"));
        }
        let mut constant = 1u8;
        for i in given..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % given == 0 {
                t = sub(t.rotate_right(8)) ^ u32::from(constant);
                constant = double(constant);
            } else if given > 6 && i % given == 4 {
                t = sub(t);
            }
            w[i] = w[i - given] ^ t;
        }
        let mut keys = [[0; 4]; 15];
        for (key, w) in keys.iter_mut().zip(w.chunks_exact(4)) {
            key.copy_from_slice(w);
        }
        Aes { keys, rounds }
    }

    #[inline]
    pub fn encrypt(&self, block: [u32; 4]) -> [u32; 4] {
        macro_rules! column {
            ($a:expr, $b:expr, $c:expr, $d:expr, $k:expr) => {
                ROUND[0][($a & 255) as usize] ^ ROUND[1][(($b >> 8) & 255) as usize]
                    ^ ROUND[2][(($c >> 16) & 255) as usize] ^ ROUND[3][($d >> 24) as usize] ^ $k
            };
        }
        macro_rules! last {
            ($a:expr, $b:expr, $c:expr, $d:expr, $k:expr) => {
                (u32::from(SBOX[($a & 255) as usize]) | u32::from(SBOX[(($b >> 8) & 255) as usize]) << 8
                    | u32::from(SBOX[(($c >> 16) & 255) as usize]) << 16 | u32::from(SBOX[($d >> 24) as usize]) << 24) ^ $k
            };
        }
        let k = &self.keys[0];
        let (mut a, mut b, mut c, mut d) = (block[0] ^ k[0], block[1] ^ k[1], block[2] ^ k[2], block[3] ^ k[3]);
        for k in &self.keys[1..self.rounds] {
            (a, b, c, d) = (column!(a, b, c, d, k[0]), column!(b, c, d, a, k[1]),
                            column!(c, d, a, b, k[2]), column!(d, a, b, c, k[3]));
        }
        let k = &self.keys[self.rounds];
        [last!(a, b, c, d, k[0]), last!(b, c, d, a, k[1]), last!(c, d, a, b, k[2]), last!(d, a, b, c, k[3])]
    }
}

/// 16 bytes, aligned as an SSE2 register wants them.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Block([u8; 16]);

fn bytes(words: [u32; 4]) -> [u8; 16] {
    let mut out = [0; 16];
    for (o, w) in out.chunks_exact_mut(4).zip(words) {
        o.copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn words(bytes: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().expect("four bytes")))
}

pub struct Gcm {
    aes: Aes,
    /// Each value of each of a block's 16 bytes, times H (64 KB).
    table: Box<[[Block; 256]; 16]>,
}

impl Gcm {
    /// `key`: 16 or 32 bytes.
    pub fn new(key: &[u8]) -> Gcm {
        let aes = Aes::new(key);
        // H, then H times x, x^2 and so on: GCM's bits go from the first byte's highest.
        let mut power = u128::from_be_bytes(bytes(aes.encrypt([0; 4])));
        let mut table: Box<[[Block; 256]; 16]> = vec![[Block([0; 16]); 256]; 16].into_boxed_slice().try_into()
            .unwrap_or_else(|_| unreachable!("16 of them"));
        for values in table.iter_mut() {
            for bit in (0..8).rev() {
                values[1 << bit] = Block(power.to_be_bytes());
                power = (power >> 1) ^ (if power & 1 != 0 { 0xe1 << 120 } else { 0 });
            }
            for bit in 1..8 {
                let high = 1usize << bit;
                for low in 1..high {
                    let sum = u128::from_ne_bytes(values[high].0) ^ u128::from_ne_bytes(values[low].0);
                    values[high + low] = Block(sum.to_ne_bytes());
                }
            }
        }
        Gcm { aes, table }
    }

    /// Takes `data`, filled up with zeros to whole blocks, into the hash.
    ///
    /// # Safety
    /// The CPU has SSE2.
    #[target_feature(enable = "sse2")]
    unsafe fn hash(&self, sum: &mut Block, data: &[u8]) {
        // SAFETY: 16 bytes each time, aligned where the call wants them so.
        unsafe {
            let mut now = _mm_load_si128(sum.0.as_ptr().cast());
            let mut take = |block: *const u8| {
                let mut x = Block([0; 16]);
                _mm_store_si128(x.0.as_mut_ptr().cast(), _mm_xor_si128(now, _mm_loadu_si128(block.cast())));
                let at = |i: usize| _mm_load_si128(self.table[i][x.0[i] as usize].0.as_ptr().cast());
                let mut next = at(0);
                macro_rules! rest { ($($i:literal)*) => { $(next = _mm_xor_si128(next, at($i));)* } }
                rest!(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15);
                now = next;
            };
            let mut blocks = data.chunks_exact(16);
            for block in &mut blocks {
                take(block.as_ptr());
            }
            let rest = blocks.remainder();
            if !rest.is_empty() {
                let mut last = [0u8; 16];
                last[..rest.len()].copy_from_slice(rest);
                take(last.as_ptr());
            }
            _mm_store_si128(sum.0.as_mut_ptr().cast(), now);
        }
    }

    /// Encrypts, or decrypts, `data`: the key stream from block 2 on (1 is the tag's).
    fn stream(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut counter = words(&start(nonce));
        for (block, n) in data.chunks_mut(16).zip(2u32..) {
            counter[3] = n.swap_bytes();
            let key = self.aes.encrypt(counter);
            if let Ok(block) = <&mut [u8; 16]>::try_from(&mut *block) {
                let mut w = words(block);
                for (w, k) in w.iter_mut().zip(key) {
                    *w ^= k;
                }
                *block = bytes(w);
            } else {
                for (b, k) in block.iter_mut().zip(bytes(key)) {
                    *b ^= k;
                }
            }
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> [u8; TAG] {
        let mut sum = Block([0; 16]);
        let mut lengths = [0u8; 16];
        lengths[..8].copy_from_slice(&(aad.len() as u64 * 8).to_be_bytes());
        lengths[8..].copy_from_slice(&(sealed.len() as u64 * 8).to_be_bytes());
        for part in [aad, sealed, &lengths] {
            // SAFETY: `sound` looked for SSE2 before the first `Gcm` was put to use.
            unsafe { self.hash(&mut sum, part) };
        }
        let key = bytes(self.aes.encrypt(words(&start(nonce))));
        std::array::from_fn(|i| sum.0[i] ^ key[i])
    }

    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; TAG] {
        self.stream(nonce, data);
        self.tag(nonce, aad, data)
    }

    /// Whether `tag` is right: `data` is decrypted then, else left as it came.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
        if !crate::srp::same(&self.tag(nonce, aad, data), tag) {
            return false;
        }
        self.stream(nonce, data);
        true
    }
}

/// The counter block of the tag.
fn start(nonce: &[u8; 12]) -> [u8; 16] {
    let mut block = [0; 16];
    block[..12].copy_from_slice(nonce);
    block[15] = 1;
    block
}

/// Whether this CPU (iSH's) does it as RustCrypto does.
fn sound() -> bool {
    static SOUND: OnceLock<bool> = OnceLock::new();
    *SOUND.get_or_init(|| {
        use aes_gcm::aead::{AeadInPlace, KeyInit};
        let key: [u8; 32] = std::array::from_fn(|i| (i * 7 + 1) as u8);
        let nonce = [5u8; 12];
        let given: [u8; 333] = std::array::from_fn(|i| (i * i) as u8);
        let agrees = |bits: usize| {
            let (mut want, mut got) = (given, given);
            let tag = if bits == 128 {
                aes_gcm::Aes128Gcm::new_from_slice(&key[..16]).ok()?.encrypt_in_place_detached(&nonce.into(), b"siboot X", &mut want)
            } else {
                aes_gcm::Aes256Gcm::new_from_slice(&key).ok()?.encrypt_in_place_detached(&nonce.into(), b"siboot X", &mut want)
            }.ok()?;
            let ours = Gcm::new(&key[..bits / 8]);
            let sealed = ours.seal(&nonce, b"siboot X", &mut got);
            Some(got == want && sealed == tag[..] && ours.open(&nonce, b"siboot X", &mut got, &sealed) && got == given)
        };
        let sound = std::arch::is_x86_feature_detected!("sse2") && agrees(128) == Some(true) && agrees(256) == Some(true);
        if !sound {
            crate::logf!("fast: this iSH doesn't run AES-GCM by tables as it should: RustCrypto's instead");
        }
        sound
    })
}

// --- in rustls -------------------------------------------------------------------------------

/// An AES-GCM suite's AEAD, with a key of this many bytes.
struct Aead(usize);

struct Tls13(Gcm, Iv);
/// The explicit part of TLS 1.2's nonce, before each record.
const EXPLICIT: usize = 8;
struct Tls12Out(Gcm, Iv);
struct Tls12In(Gcm, [u8; 4]);

impl Tls13AeadAlgorithm for Aead {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        Box::new(Tls13(Gcm::new(key.as_ref()), iv))
    }
    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        Box::new(Tls13(Gcm::new(key.as_ref()), iv))
    }
    fn key_len(&self) -> usize {
        self.0
    }
    fn extract_keys(&self, _: AeadKey, _: Iv) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Err(UnsupportedOperationError)
    }
}

impl MessageEncrypter for Tls13 {
    fn encrypt(&mut self, m: OutboundPlainMessage<'_>, seq: u64) -> Result<OutboundOpaqueMessage, rustls::Error> {
        let len = self.encrypted_payload_len(m.payload.len());
        let mut payload = PrefixedPayload::with_capacity(len);
        payload.extend_from_chunks(&m.payload);
        payload.extend_from_slice(&m.typ.to_array());
        let tag = self.0.seal(&Nonce::new(&self.1, seq).0, &make_tls13_aad(len), payload.as_mut());
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(ContentType::ApplicationData, ProtocolVersion::TLSv1_2, payload))
    }
    fn encrypted_payload_len(&self, len: usize) -> usize {
        len + 1 + TAG
    }
}

impl MessageDecrypter for Tls13 {
    fn decrypt<'a>(&mut self, mut m: InboundOpaqueMessage<'a>, seq: u64) -> Result<InboundPlainMessage<'a>, rustls::Error> {
        let payload = &mut m.payload;
        let aad = make_tls13_aad(payload.len());
        let len = payload.len().checked_sub(TAG).ok_or(rustls::Error::DecryptError)?;
        let (data, tag) = payload.split_at_mut(len);
        if !self.0.open(&Nonce::new(&self.1, seq).0, &aad, data, tag) {
            return Err(rustls::Error::DecryptError);
        }
        payload.truncate(len);
        m.into_tls13_unpadded_message()
    }
}

impl Tls12AeadAlgorithm for Aead {
    fn encrypter(&self, key: AeadKey, iv: &[u8], explicit: &[u8]) -> Box<dyn MessageEncrypter> {
        let mut whole = [0u8; 12];
        whole[..4].copy_from_slice(iv);
        whole[4..].copy_from_slice(explicit);
        Box::new(Tls12Out(Gcm::new(key.as_ref()), Iv::new(whole)))
    }
    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        Box::new(Tls12In(Gcm::new(key.as_ref()), iv.try_into().expect("four bytes, as key_block_shape says")))
    }
    fn key_block_shape(&self) -> KeyBlockShape {
        KeyBlockShape { enc_key_len: self.0, fixed_iv_len: 4, explicit_nonce_len: EXPLICIT }
    }
    fn extract_keys(&self, _: AeadKey, _: &[u8], _: &[u8]) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Err(UnsupportedOperationError)
    }
}

impl MessageEncrypter for Tls12Out {
    fn encrypt(&mut self, m: OutboundPlainMessage<'_>, seq: u64) -> Result<OutboundOpaqueMessage, rustls::Error> {
        let mut payload = PrefixedPayload::with_capacity(self.encrypted_payload_len(m.payload.len()));
        let nonce = Nonce::new(&self.1, seq).0;
        payload.extend_from_slice(&nonce[4..]);
        payload.extend_from_chunks(&m.payload);
        let aad = make_tls12_aad(seq, m.typ, m.version, m.payload.len());
        let tag = self.0.seal(&nonce, &aad, &mut payload.as_mut()[EXPLICIT..]);
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(m.typ, m.version, payload))
    }
    fn encrypted_payload_len(&self, len: usize) -> usize {
        EXPLICIT + len + TAG
    }
}

impl MessageDecrypter for Tls12In {
    fn decrypt<'a>(&mut self, mut m: InboundOpaqueMessage<'a>, seq: u64) -> Result<InboundPlainMessage<'a>, rustls::Error> {
        let payload = &mut m.payload;
        let len = payload.len().checked_sub(EXPLICIT + TAG).ok_or(rustls::Error::DecryptError)?;
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&self.1);
        nonce[4..].copy_from_slice(&payload[..EXPLICIT]);
        let (data, tag) = payload[EXPLICIT..].split_at_mut(len);
        if !self.0.open(&nonce, &make_tls12_aad(seq, m.typ, m.version, len), data, tag) {
            return Err(rustls::Error::DecryptError);
        }
        payload.copy_within(EXPLICIT..EXPLICIT + len, 0);
        payload.truncate(len);
        Ok(m.into_plain_message())
    }
}

/// `suite` with this module's AES-GCM, when it's one of AES-GCM's.
fn faster(suite: SupportedCipherSuite) -> SupportedCipherSuite {
    static AES_128: Aead = Aead(16);
    static AES_256: Aead = Aead(32);
    use CipherSuite as S;
    let aead = match suite.suite() {
        S::TLS13_AES_128_GCM_SHA256 | S::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        | S::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => &AES_128,
        S::TLS13_AES_256_GCM_SHA384 | S::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        | S::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => &AES_256,
        _ => return suite,
    };
    let common = |c: &CipherSuiteCommon| CipherSuiteCommon {
        suite: c.suite, hash_provider: c.hash_provider, confidentiality_limit: c.confidentiality_limit,
    };
    match suite {
        SupportedCipherSuite::Tls13(s) => SupportedCipherSuite::Tls13(Box::leak(Box::new(Tls13CipherSuite {
            common: common(&s.common), hkdf_provider: s.hkdf_provider, aead_alg: aead, quic: None,
        }))),
        SupportedCipherSuite::Tls12(s) => SupportedCipherSuite::Tls12(Box::leak(Box::new(Tls12CipherSuite {
            common: common(&s.common), prf_provider: s.prf_provider, kx: s.kx, sign: s.sign, aead_alg: aead,
        }))),
    }
}

/// RustCrypto's provider, AES-GCM this module's: made once, for lockdownd's
/// TLS and the web's alike.
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER.get_or_init(|| {
        let mut provider = rustls_rustcrypto::provider();
        if sound() {
            for suite in &mut provider.cipher_suites {
                *suite = faster(*suite);
            }
        }
        Arc::new(provider)
    }).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::{AeadInPlace, KeyInit};

    #[test]
    fn as_rustcrypto_does() {
        assert!(sound());
        for _ in 0..8 {
            let key: [u8; 32] = rand::random();
            let nonce: [u8; 12] = rand::random();
            for len in [0usize, 1, 15, 16, 17, 255, 256, 16_384] {
                let aad: Vec<u8> = (0..len % 37).map(|_| rand::random()).collect();
                let given: Vec<u8> = (0..len).map(|_| rand::random()).collect();
                for bits in [128, 256] {
                    let ours = Gcm::new(&key[..bits / 8]);
                    let (mut want, mut got) = (given.clone(), given.clone());
                    let tag = if bits == 128 {
                        aes_gcm::Aes128Gcm::new_from_slice(&key[..16]).unwrap().encrypt_in_place_detached(&nonce.into(), &aad, &mut want)
                    } else {
                        aes_gcm::Aes256Gcm::new_from_slice(&key).unwrap().encrypt_in_place_detached(&nonce.into(), &aad, &mut want)
                    }.unwrap();
                    let mut mine = ours.seal(&nonce, &aad, &mut got);
                    assert_eq!((&got, &mine[..]), (&want, &tag[..]), "{bits} bits, {len} bytes");
                    assert!(ours.open(&nonce, &aad, &mut got, &mine));
                    assert_eq!(got, given);
                    mine[len % 16] ^= 1;
                    assert!(!ours.open(&nonce, &aad, &mut want, &mine), "a wrong tag");
                    assert_eq!(want.len(), len);
                }
            }
        }
    }

    /// Each AES-GCM suite against RustCrypto's own on the other side, both
    /// ways round, and nothing else changed in the provider.
    #[test]
    fn suites() {
        use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
        use std::io::{Read, Write};
        let Some(certs) = crate::device::lockdown::tests::certs() else { return };
        let (ours, theirs) = (provider(), Arc::new(rustls_rustcrypto::provider()));
        let names = |p: &CryptoProvider| p.cipher_suites.iter().map(|s| s.suite()).collect::<Vec<_>>();
        assert_eq!(names(&ours), names(&theirs));
        let mut tried = 0;
        for suite in names(&ours) {
            if !format!("{suite:?}").contains("AES") || format!("{suite:?}").contains("ECDSA") {
                continue; // the certificate is an RSA one
            }
            for (client, server) in [(&ours, &theirs), (&theirs, &ours)] {
                let only = |p: &CryptoProvider| {
                    let mut p = p.clone();
                    p.cipher_suites.retain(|s| s.suite() == suite);
                    Arc::new(p)
                };
                let mut roots = rustls::RootCertStore::empty();
                roots.add(CertificateDer::from_pem_slice(&certs.root).unwrap()).unwrap();
                let versions = if format!("{suite:?}").starts_with("TLS13") { &[&rustls::version::TLS13][..] } else { &[&rustls::version::TLS12][..] };
                let server = rustls::ServerConfig::builder_with_provider(only(server)).with_protocol_versions(versions).unwrap()
                    .with_no_client_auth().with_single_cert(vec![CertificateDer::from_pem_slice(&certs.device_cert).unwrap()],
                                                            PrivateKeyDer::from_pem_slice(&certs.device_key).unwrap()).unwrap();
                let mut client = rustls::ClientConfig::builder_with_provider(only(client)).with_protocol_versions(versions).unwrap()
                    .with_root_certificates(roots).with_no_client_auth();
                client.dangerous().set_certificate_verifier(crate::device::lockdown::any_certificate());
                let mut s = rustls::ServerConnection::new(Arc::new(server)).unwrap();
                let mut c = rustls::ClientConnection::new(Arc::new(client), ServerName::try_from("iphone").unwrap()).unwrap();
                let data: Vec<u8> = (0..50_001).map(|_| rand::random()).collect();
                c.writer().write_all(&data).unwrap();
                let (mut there, mut back) = (Vec::new(), Vec::new());
                let mut answered = false;
                for _ in 0..200 {
                    let mut wire = Vec::new();
                    while c.wants_write() { c.write_tls(&mut wire).unwrap(); }
                    let mut wire = &wire[..];
                    while !wire.is_empty() {
                        s.read_tls(&mut wire).unwrap();
                        s.process_new_packets().unwrap();
                        let _ = s.reader().read_to_end(&mut there);
                    }
                    if there.len() == data.len() && !answered {
                        answered = true;
                        s.writer().write_all(&there).unwrap();
                    }
                    let mut wire = Vec::new();
                    while s.wants_write() { s.write_tls(&mut wire).unwrap(); }
                    let mut wire = &wire[..];
                    while !wire.is_empty() {
                        c.read_tls(&mut wire).unwrap();
                        c.process_new_packets().unwrap();
                        let _ = c.reader().read_to_end(&mut back);
                    }
                    if back.len() == data.len() { break; }
                }
                assert_eq!(c.negotiated_cipher_suite().unwrap().suite(), suite);
                assert!(back == data, "{suite:?}");
                tried += 1;
            }
        }
        assert_eq!(tried, 8, "both key sizes, TLS 1.2 and 1.3, both ways");
    }
}
