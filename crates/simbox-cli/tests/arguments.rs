#![cfg(unix)]

use std::{ffi::OsStr, io, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn non_utf8_argument_is_not_an_empty_command_line() -> io::Result<()> {
    let binary = env!("CARGO_BIN_EXE_simbox");
    let help = Command::new(binary).output()?;
    assert!(help.status.success());
    assert!(!help.stdout.is_empty());

    let invalid = Command::new(binary)
        .arg(OsStr::from_bytes(b"\xff"))
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    assert!(!invalid.stderr.is_empty());
    Ok(())
}
