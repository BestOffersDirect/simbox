//! Versioned formats and a lexical preflight for a fresh, private extraction root.
//! Adapters must enforce the same limits on streamed bytes and use no-follow I/O.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{RunId, SafeRelPath, Sha256Digest, WorldId};

/// Only closed, integer-only schemas enter this encoder. Sort recursively even
/// if another workspace member enables serde_json's preserve_order feature.
pub(crate) fn canonical_json(value: &impl Serialize) -> Result<Vec<u8>, serde_json::Error> {
    let mut json = serde_json::to_value(value)?;
    json.sort_all_objects();
    serde_json::to_vec(&json)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    pub path: SafeRelPath,
    pub bytes: u64,
    pub sha256: Sha256Digest,
}

/// Array order is significant. A root checkpoint has no parent. Each fork
/// references its immutable parent by digest, never by a mutable display ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", deny_unknown_fields)]
pub enum Manifest {
    #[serde(rename = "simworld.v1")]
    World {
        world_id: WorldId,
        parent_world_sha256: Option<Sha256Digest>,
        files: Vec<FileEntry>,
    },
    #[serde(rename = "simtrace.v1")]
    Trace {
        run_id: RunId,
        world_sha256: Sha256Digest,
        spec_sha256: Sha256Digest,
        files: Vec<FileEntry>,
    },
    #[serde(rename = "simspec.v1")]
    Spec {
        world_sha256: Sha256Digest,
        seed: u64,
        files: Vec<FileEntry>,
    },
}

impl Manifest {
    pub fn files(&self) -> &[FileEntry] {
        match self {
            Self::World { files, .. } | Self::Trace { files, .. } | Self::Spec { files, .. } => {
                files
            }
        }
    }

    pub fn canonical_bytes(&self, limits: ArchiveLimits) -> Result<Vec<u8>, ManifestError> {
        verify_archive(
            self.files().iter().map(|entry| ArchiveMember {
                path: entry.path.as_str(),
                kind: MemberKind::File,
                bytes: entry.bytes,
            }),
            limits,
        )?;
        Ok(canonical_json(self)?)
    }

    pub fn digest(&self, limits: ArchiveLimits) -> Result<Sha256Digest, ManifestError> {
        Ok(Sha256Digest::of(&self.canonical_bytes(limits)?))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ArchiveLimits {
    pub max_members: usize,
    pub max_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum MemberKind {
    File,
    Directory,
    Symlink,
    Hardlink,
    Special,
}

#[derive(Clone, Copy, Debug)]
pub struct ArchiveMember<'a> {
    pub path: &'a str,
    pub kind: MemberKind,
    /// Uncompressed bytes, including sparse regions.
    pub bytes: u64,
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("invalid or noncanonical archive path")]
    InvalidPath,
    #[error("duplicate member or regular file used as a directory")]
    Conflict,
    #[error("links, special files and directory payloads are forbidden")]
    Unsupported,
    #[error("too many members or too many uncompressed bytes")]
    Limit,
    #[error("cannot encode manifest")]
    Encoding(#[from] serde_json::Error),
}

fn account(total: u64, size: u64, cap: u64) -> Result<u64, ManifestError> {
    total
        .checked_add(size)
        .filter(|&n| n <= cap)
        .ok_or(ManifestError::Limit)
}

fn check_member(kind: MemberKind, size: u64, path: &[u8]) -> Result<(), ManifestError> {
    match kind {
        MemberKind::File => {}
        MemberKind::Directory if size == 0 => {}
        _ => return Err(ManifestError::Unsupported),
    }
    if crate::types::valid_path(path) {
        Ok(())
    } else {
        Err(ManifestError::InvalidPath)
    }
}

/// Accept only the canonical spelling of each path. Forbid links entirely
/// so there is no archive-controlled indirection, even via an earlier member.
/// The returned total is the expected number of uncompressed bytes.
pub fn verify_archive<'a>(
    members: impl IntoIterator<Item = ArchiveMember<'a>>,
    limits: ArchiveLimits,
) -> Result<u64, ManifestError> {
    let mut seen = BTreeMap::new();
    let mut total = 0;
    for member in members {
        if seen.len() >= limits.max_members {
            return Err(ManifestError::Limit);
        }
        let path = member.path;
        check_member(member.kind, member.bytes, path.as_bytes())?;
        total = account(total, member.bytes, limits.max_bytes)?;
        if seen.insert(path, member.kind).is_some() {
            return Err(ManifestError::Conflict);
        }
    }
    // Checking after the scan catches conflicts in either input order.
    for path in seen.keys() {
        for (i, _) in path.match_indices('/') {
            if seen.get(&path[..i]) == Some(&MemberKind::File) {
                return Err(ManifestError::Conflict);
            }
        }
    }
    Ok(total)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn byte_budget_never_wraps() {
        let (a, b, cap): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        let sum = u128::from(a) + u128::from(b);
        let result = account(a, b, cap);
        assert_eq!(result.is_ok(), sum <= u128::from(cap));
        if let Ok(total) = result {
            assert_eq!(u128::from(total), sum);
        }
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn accepted_paths_stay_relative() {
        let input: [u8; 8] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= input.len());
        let bytes = &input[..len];
        let kind = kani::any();
        let size = kani::any();
        if check_member(kind, size, bytes).is_ok() {
            assert!(kind == MemberKind::File || (kind == MemberKind::Directory && size == 0));
            assert!(len > 0 && bytes[0] != b'/' && bytes[len - 1] != b'/');
            for i in 0..len {
                let b = bytes[i];
                assert!(b.is_ascii_graphic() && b != b'\\' && b != b':');
                if i == 0 || bytes[i - 1] == b'/' {
                    assert!(b.is_ascii_alphanumeric());
                }
                if b == b'.' && i > 0 {
                    assert_ne!(bytes[i - 1], b'.');
                }
            }
        }
    }
}
