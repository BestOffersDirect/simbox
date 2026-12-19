//! A close of *any* descriptor can release POSIX record locks on that inode
//! held by SQLite elsewhere in this process. Check before opening source files.
//! The caller must still exclude concurrent opens and mutations during capture.
use std::{collections::HashSet, fs, io};

use nix::sys::{
    resource::{Resource, getrlimit},
    stat::fstat,
};

use crate::invalid;

#[derive(Default)]
pub(crate) struct OpenFiles(HashSet<(nix::libc::dev_t, nix::libc::ino_t)>);

impl OpenFiles {
    pub fn current() -> io::Result<Self> {
        let mut files = Self::default();
        let mut inspect = |fd| -> io::Result<()> {
            // fstat takes a descriptor number without taking ownership. Another
            // thread may close its own descriptor between enumeration and fstat.
            match fstat(fd) {
                Ok(stat) => {
                    files.0.insert((stat.st_dev, stat.st_ino));
                }
                Err(nix::errno::Errno::EBADF) => (),
                Err(e) => return Err(e.into()),
            }
            Ok(())
        };
        if let Ok(entries) = fs::read_dir("/dev/fd").or_else(|_| fs::read_dir("/proc/self/fd")) {
            for entry in entries {
                let name = entry?.file_name();
                if let Ok(fd) = name.to_string_lossy().parse() {
                    inspect(fd)?;
                }
            }
        } else {
            // Minimal containers may have neither procfs nor fdescfs.
            let (limit, _) = getrlimit(Resource::RLIMIT_NOFILE)?;
            if limit > 1_048_576 {
                return Err(invalid("descriptor limit too high to check safely"));
            }
            for fd in 0..limit as i32 {
                inspect(fd)?;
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
