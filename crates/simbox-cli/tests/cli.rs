use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[cfg(feature = "standalone")]
const BIN: &str = env!("CARGO_BIN_EXE_simbox-v2");
#[cfg(not(feature = "standalone"))]
const BIN: &str = env!("CARGO_BIN_EXE_simbox");

#[test]
fn expense_migration_and_stdio() -> std::io::Result<()> {
    let status = Command::new("bash")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/release-e2e.sh"))
        .arg(BIN)
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
fn json_errors_and_bounded_rpc_resynchronization() -> Result<(), Box<dyn std::error::Error>> {
    let failure = Command::new(BIN).args(["--json", "diff"]).output()?;
    assert_eq!(failure.status.code(), Some(2));
    assert_eq!(
        serde_json::from_slice::<Value>(&failure.stdout)?["ok"],
        false
    );
    let mut child = Command::new(BIN)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing stdin")?;
    input.write_all(&vec![b'0'; 1024 * 1024 + 30])?;
    writeln!(input, "\ninvalid")?;
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"bad"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"simbox_diff","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
    ] {
        writeln!(input, "{line}")?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let responses = std::str::from_utf8(&output.stdout)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(responses.len(), 5);
    for (r, code) in responses.iter().zip([-32600, -32700, -32601, -32602]) {
        assert_eq!(r["error"]["code"], code);
    }
    assert_eq!(responses[4]["id"], 3);
    Ok(())
}

#[test]
fn wal_reads_committed_data_without_writing_the_snapshot() -> Result<(), Box<dyn std::error::Error>>
{
    use rusqlite::Connection;
    use simbox_verify::world_sha256;
    let root = tempfile::tempdir()?;
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir(&a)?;
    std::fs::create_dir(&b)?;
    let c = Connection::open(a.join("db.sqlite"))?;
    c.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(id INTEGER PRIMARY KEY); PRAGMA wal_checkpoint(TRUNCATE); INSERT INTO t VALUES (43);")?;
    std::fs::copy(a.join("db.sqlite"), b.join("db.sqlite"))?;
    let initial = world_sha256(&a)?;
    let candidate = world_sha256(&b)?;
    let r = Command::new(BIN)
        .env("SIMBOX_HOME", root.path().join("scratch"))
        .arg("diff")
        .arg(&a)
        .arg(&b)
        .arg("--json")
        .output()?;
    assert_eq!(
        r.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&r.stdout)
    );
    let value = serde_json::from_slice::<Value>(&r.stdout)?;
    assert_eq!(value["first_difference"]["key"]["id"], 43);
    assert_eq!(initial, world_sha256(&a)?);
    assert_eq!(candidate, world_sha256(&b)?);
    Ok(())
}

#[test]
fn no_implicit_shell_and_no_false_equivalence_on_crash() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let world = root.path().join("world");
    std::fs::create_dir(&world)?;
    let run = |old: &str, new: &str| {
        Command::new(BIN)
            .env("SIMBOX_HOME", root.path().join("scratch"))
            .arg("equiv")
            .arg("--from")
            .arg(&world)
            .args(["--old", old, "--new", new, "--json"])
            .output()
    };
    let status = run("/usr/bin/true", "/usr/bin/false")?;
    assert_eq!(status.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&status.stdout)?["first_difference"]["kind"],
        "command_exit"
    );
    assert_eq!(
        run("/usr/bin/false", "/usr/bin/false")?.status.code(),
        Some(2)
    );
    assert_eq!(
        run("/usr/bin/true; touch injected", "/usr/bin/true")?
            .status
            .code(),
        Some(2)
    );
    Ok(())
}
