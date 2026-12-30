//! siboot X's own hashing, encryption and packing for iSH, which interprets
//! each instruction of a 32-bit x86: the code RustCrypto has for a CPU without
//! AES or SHA instructions keeps every bit in registers a real one has plenty
//! of, and takes thousands of instructions a block there. Measured in iSH
//! (December 2026, MB/s, before and after):
//!
//! | | before | now |
//! |---|---|---|
//! | AES-128-GCM (every tunnel and download in TLS) | 0.33 | 7 |
//! | SHA-256 of an app's pages (its signature) | 1.2 | 6 |
//!
//! * `sha256`: four pages at once, a word of each in one SSE2 register. iSH
//!   runs an SSE2 instruction as one call, whatever it carries.
//! * `sha1` and `files`: both hashes of four files at once, for the app's seal.
//! * `gcm`: AES and GHASH by tables.
//! * `deflate`: what signing didn't change in an executable stays packed as
//!   it was in the IPA.
//!
//! iSH runs only part of SSE2, and gets some of what it runs wrong. So each
//! is asked first for something RustCrypto works out too (`sound`): one that
//! differs isn't used, and RustCrypto's takes its place.

pub mod deflate;
#[cfg(ish_x86)]
pub mod files;
#[cfg(ish_x86)]
pub mod gcm;
#[cfg(ish_x86)]
pub mod sha1;
#[cfg(ish_x86)]
pub mod sha256;
