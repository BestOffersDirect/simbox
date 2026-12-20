//! Validation applies equally to constructors, textual parsing and serde input.
use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ValidationError {
    #[error("expected 64 lowercase SHA-256 hex digits")]
    Digest,
    #[error("unsafe or oversized segment")]
    Segment,
    #[error("expected a canonical relative POSIX path")]
    Path,
}

#[derive(Clone, Copy, Debug, Eq)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl PartialEq for Sha256Digest {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl FromStr for Sha256Digest {
    type Err = ValidationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() != 64 || value.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(ValidationError::Digest);
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|_| ValidationError::Digest)?;
        Ok(Self(bytes))
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

// Byte predicates are shared with the bounded proofs. Reject aliases instead
// of silently collapsing ".", repeated slashes or parent references.
fn valid_segment(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 128 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    let mut dot = false;
    for &b in bytes {
        if !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) || (dot && b == b'.') {
            return false;
        }
        dot = b == b'.';
    }
    true
}

pub(crate) fn valid_path(bytes: &[u8]) -> bool {
    bytes.len() < 4096 && bytes.split(|b| *b == b'/').all(valid_segment)
}

macro_rules! checked_string {
    ($name:ident, $validate:ident, $error:ident) => {
        #[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
                Self::try_from(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValidationError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                if $validate(value.as_bytes()) {
                    Ok(Self(value))
                } else {
                    Err(ValidationError::$error)
                }
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

checked_string!(SafeSegment, valid_segment, Segment);
checked_string!(SafeRelPath, valid_path, Path);
checked_string!(WorldId, valid_segment, Segment);
checked_string!(RunId, valid_segment, Segment);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MonotonicGen(u64);

impl MonotonicGen {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

/// Evidence kinds are distinct claims. There is no ordering that turns a
/// formal proof into a hardware observation or a mock into a simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier {
    FormalProof,
    LiveHardware,
    DeterministicSim,
    SyntheticMock,
}
