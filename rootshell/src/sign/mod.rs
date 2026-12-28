//! Re-signing an IPA for this device with the user's free development
//! certificate and per-bundle profiles.

pub mod bundle;
pub mod codesign;
pub mod macho;
#[cfg(feature = "ish")]
pub mod known;
pub mod p12;
