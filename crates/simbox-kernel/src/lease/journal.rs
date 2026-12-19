//! Append-only, checksummed JSON lines. The adapter owns path resolution,
//! creation with mode 0600, parent fsync and retention of the stable inode.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use crate::Sha256Digest;

use super::{Journal, LeaseError, Transition};

/// A locked handle to a pre-opened, private, regular read/write file.
/// Never replace or truncate it while in use. Checksums detect torn records,
/// not malicious rollback. Store the file under trusted access control.
pub struct FileJournal {
    file: File,
    bytes: u64,
    max_bytes: u64,
}

fn uncertain(_: std::io::Error) -> LeaseError {
    LeaseError::Uncertain
}

impl FileJournal {
    /// The caller sets a trusted allocation budget for the entire log.
    /// Exhaustion requires an operator to increase the budget before retry.
    pub fn lock(file: File, max_bytes: u64) -> Result<Self, LeaseError> {
        file.try_lock().map_err(|_| LeaseError::Uncertain)?;
        let meta = file.metadata().map_err(uncertain)?;
        if !meta.is_file() || meta.len() > max_bytes {
            return Err(LeaseError::InvalidLog);
        }
        // A previous writer may have crashed between write and fsync.
        file.sync_all().map_err(uncertain)?;
        Ok(Self {
            file,
            bytes: meta.len(),
            max_bytes,
        })
    }
}

impl Journal for FileJournal {
    fn load(&self) -> Result<Vec<Transition>, LeaseError> {
        let mut file = &self.file;
        file.rewind().map_err(uncertain)?;
        let mut data = Vec::new();
        file.take(self.bytes)
            .read_to_end(&mut data)
            .map_err(uncertain)?;
        if data.len() as u64 != self.bytes
            || file.metadata().map_err(uncertain)?.len() != self.bytes
        {
            return Err(LeaseError::Uncertain);
        }
        let mut entries = Vec::new();
        for line in data.split_inclusive(|b| *b == b'\n') {
            let record = line.strip_suffix(b"\n").ok_or(LeaseError::InvalidLog)?;
            let (checksum, json) = record.split_at_checked(64).ok_or(LeaseError::InvalidLog)?;
            let expected = std::str::from_utf8(checksum)
                .map_err(|_| LeaseError::InvalidLog)?
                .parse::<Sha256Digest>()
                .map_err(|_| LeaseError::InvalidLog)?;
            if Sha256Digest::of(json) != expected {
                return Err(LeaseError::InvalidLog);
            }
            entries.push(serde_json::from_slice(json).map_err(|_| LeaseError::InvalidLog)?);
        }
        Ok(entries)
    }

    fn append(&mut self, entry: &Transition) -> Result<(), LeaseError> {
        let json = serde_json::to_vec(entry).map_err(|_| LeaseError::InvalidLog)?;
        let mut line = Sha256Digest::of(&json).to_string().into_bytes();
        line.extend(json);
        line.push(b'\n');
        let size = self
            .bytes
            .checked_add(line.len() as u64)
            .filter(|&n| n <= self.max_bytes)
            .ok_or(LeaseError::Exhausted)?;
        if self.file.seek(SeekFrom::End(0)).map_err(uncertain)? != self.bytes {
            return Err(LeaseError::Uncertain);
        }
        self.file.write_all(&line).map_err(uncertain)?;
        self.file.sync_all().map_err(uncertain)?;
        self.bytes = size;
        Ok(())
    }
}
