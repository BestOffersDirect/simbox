use rusqlite::Connection;
use serde_json::Value;
use simbox_verify::world_sha256;
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_simbox");
type Test = Result<(), Box<dyn std::error::Error>>;

#[test]
fn pwd_points_to_each_private_copy() -> Test {
    let temp = tempfile::tempdir()?;
    let caller = temp.path();
    fs::create_dir(caller.join("initial"))?;
    let script =
        "import os,pathlib,sys; (pathlib.Path(os.environ['PWD'])/'out').write_text(sys.argv[1])";
    let run = Command::new(BIN)
        .current_dir(caller)
        .env("SIMBOX_HOME", caller.join("state"))
        .env("PWD", caller)
        .args([
            "equiv", "--from", "initial", "--old", "python3", "-I", "-c", script, "a", "--new",
            "python3", "-I", "-c", script, "b", "--json",
        ])
        .output()?;
    assert!(!caller.join("out").exists());
    assert_eq!(run.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&run.stdout)?["first_difference"]["path"],
        "out"
    );
    Ok(())
}

fn check_refusal(caller: &Path, scratch: &Path, args: &[&str]) -> Test {
    let initial = caller.join("initial");
    let digest = world_sha256(&initial)?;
    let run = Command::new(BIN)
        .current_dir(caller)
        .env("SIMBOX_HOME", scratch)
        .args(args)
        .arg("--json")
        .output()?;
    assert_eq!(world_sha256(&initial)?, digest, "{scratch:?}");
    assert_eq!(run.status.code(), Some(2), "{scratch:?}");
    assert!(
        serde_json::from_slice::<Value>(&run.stdout)?["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("SIMBOX_HOME"))
    );
    Ok(())
}

#[test]
fn equiv_rejects_scratch_aliases_before_creating_directories() -> Test {
    let temp = tempfile::tempdir()?;
    let caller = temp.path();
    let nested = caller.join("initial/nested");
    fs::create_dir_all(&nested)?;
    symlink(&nested, caller.join("alias"))?;
    for scratch in ["initial/run", "alias/../run", "initial/missing/../run"] {
        check_refusal(
            caller,
            Path::new(scratch),
            &[
                "equiv", "--from", "initial", "--old", "true", "--new", "true",
            ],
        )?;
    }
    Ok(())
}

#[test]
fn wal_reads_keep_scratch_out_of_both_snapshots() -> Test {
    let temp = tempfile::tempdir()?;
    let caller = temp.path();
    for world in ["initial", "other"] {
        let dir = caller.join(world).join("nested");
        fs::create_dir_all(&dir)?;
        Connection::open(dir.join("state.db"))?.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE ledger(id INTEGER PRIMARY KEY);",
        )?;
    }
    let home = caller.join("state");
    fs::create_dir(&home)?;
    symlink(caller.join("initial"), home.join("verify"))?;
    check_refusal(caller, &home, &["diff", "other", "initial"])?;
    check_refusal(
        caller,
        Path::new("initial/scratch"),
        &["diff", "initial", "other"],
    )?;
    let ok = Command::new(BIN)
        .current_dir(caller)
        .env("SIMBOX_HOME", "outside")
        .args(["diff", "other", "initial", "--json"])
        .output()?;
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    Ok(())
}
