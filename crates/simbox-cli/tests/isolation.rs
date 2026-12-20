use rusqlite::Connection;
use serde_json::Value;
use simbox_verify::world_sha256;
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_simbox");
type Test = Result<(), Box<dyn std::error::Error>>;

#[test]
fn snapshot_errors_identify_the_failed_operation() -> Test {
    let root = tempfile::tempdir()?;
    let run = |args: &[&str], failure: Option<&str>| -> Result<Value, Box<dyn std::error::Error>> {
        let out = Command::new(BIN)
            .current_dir(root.path())
            .env("SIMBOX_HOME", "state")
            .args(args)
            .arg("--json")
            .output()?;
        let report: Value = serde_json::from_slice(&out.stdout)?;
        if let Some(operation) = failure {
            assert_eq!(out.status.code(), Some(2), "{report}");
            assert_eq!(report["ok"], false);
            let message = report["error"].as_str().ok_or("missing error")?;
            assert!(message.contains(operation), "{message}");
        } else {
            assert!(out.status.success(), "{report}");
        }
        Ok(report)
    };
    let input = root.path().join("input");
    let store = root.path().join("state/worlds");
    let snap = ["snap", "input"];
    run(&snap, Some("resolve snapshot source"))?;
    assert!(!store.exists());

    fs::create_dir(&input)?;
    fs::create_dir(root.path().join("state"))?;
    fs::write(&store, "keep")?;
    run(&snap, Some("open world store"))?;
    assert_eq!(fs::read_to_string(&store)?, "keep");
    fs::remove_file(&store)?;

    let link = input.join("link");
    symlink("../outside", &link)?;
    run(&snap, Some("capture snapshot"))?;
    fs::remove_file(link)?;
    let receipt = run(&snap, None)?;
    let digest = receipt["digest"].as_str().ok_or("missing digest")?;
    let fork = ["fork", digest, "--label", "retry"];
    run(&fork, None)?;
    run(&fork, Some("fork snapshot"))?;
    Ok(())
}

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

#[test]
fn scratch_copies_and_traces_are_private_even_with_a_permissive_umask() -> Test {
    let temp = tempfile::tempdir()?;
    let caller = temp.path();
    fs::create_dir(caller.join("initial"))?;
    fs::write(caller.join("trace.json"), "[1]")?;
    let run = |args: &[&str]| {
        // Change only the child umask. Other Rust tests run concurrently.
        Command::new("python3")
            .current_dir(caller)
            .env("SIMBOX_HOME", caller.join("state"))
            .args([
                "-I",
                "-c",
                "import os,sys; os.umask(0o022); os.execv(sys.argv[1],sys.argv[1:])",
                BIN,
            ])
            .args(args)
            .arg("--json")
            .output()
    };
    let check = "import os; assert os.stat('..').st_mode & 0o077 == 0";
    let result = run(&[
        "equiv", "--from", "initial", "--old", "python3", "-I", "-c", check, "--new", "python3",
        "-I", "-c", check,
    ])?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let result = run(&[
        "shrink",
        "--trace",
        "trace.json",
        "--cmd",
        "python3",
        "-I",
        "-c",
        r#"import os,sys; assert os.stat('.').st_mode & 0o077 == 0; print('{"failure_id":"private"}'); sys.exit(1)"#,
    ])?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert!(fs::read_dir(caller.join("state/verify"))?.next().is_none());
    Ok(())
}
