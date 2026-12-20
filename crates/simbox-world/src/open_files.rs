//! A close of *any* descriptor can release POSIX record locks on that inode
//! held by SQLite elsewhere in this process. Check before opening source files.
//! The caller must still exclude concurrent opens and mutations during capture.
use std::{collections::HashSet, fs, io};

use nix::sys::stat::fstat;

#[derive(Default)]
pub(crate) struct OpenFiles(HashSet<(nix::libc::dev_t, nix::libc::ino_t)>);

impl OpenFiles {
    pub fn current() -> io::Result<Self> {
        // A lowered RLIMIT_NOFILE does not close higher descriptors. Without
        // a complete OS listing we cannot safely open and close any source.
        Self::from_listing(fs::read_dir("/proc/self/fd").or_else(|_| fs::read_dir("/dev/fd")))
    }

    fn from_listing(listing: io::Result<fs::ReadDir>) -> io::Result<Self> {
        let mut files = Self::default();
        for entry in listing? {
            let fd = entry?
                .file_name()
                .to_string_lossy()
                .parse()
                .map_err(|_| io::Error::other("invalid file descriptor listing"))?;
            // fstat takes a descriptor number without taking ownership. Another
            // thread may close its own descriptor between enumeration and fstat.
            match fstat(fd) {
                Ok(stat) => {
                    files.0.insert((stat.st_dev, stat.st_ino));
                }
                Err(nix::errno::Errno::EBADF) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(files)
    }

    pub fn check(&self, stat: &rustix::fs::Stat) -> io::Result<()> {
        if self.0.contains(&(stat.st_dev as _, stat.st_ino as _)) {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "source already open in this process, close it before capture or snapshot from a separate process",
            ));
        }
        Ok(())
    }
}

#[test]
fn incomplete_listing_cannot_authorize_capture() {
    assert!(OpenFiles::from_listing(Err(io::ErrorKind::PermissionDenied.into())).is_err());
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("unknown"), b"").unwrap();
    assert!(OpenFiles::from_listing(fs::read_dir(tmp.path())).is_err());
}
