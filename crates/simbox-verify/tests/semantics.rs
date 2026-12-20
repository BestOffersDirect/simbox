use rusqlite::Connection;
use serde_json::json;
use simbox_verify::{diff::diff, file_sha256, oracle::verify, spec::PinnedSpec, world_sha256};
use std::{fs, os::unix::fs::symlink, path::Path};
use tempfile::tempdir;

type Test = Result<(), Box<dyn std::error::Error>>;

fn pin(file: &Path, body: &str) -> simbox_verify::Result<PinnedSpec> {
    fs::write(file, format!("version = 1\n{body}"))?;
    PinnedSpec::load(file, Some(&file_sha256(file)?))
}

#[test]
fn primary_keys_rowid_storage_and_schema() -> Test {
    let a = tempdir()?;
    let b = tempdir()?;
    let write = |dir: &Path, rows: &str| -> Test {
        let c = Connection::open(dir.join("a.db"))?;
        c.execute_batch("CREATE TABLE \"a b\"(id INTEGER,kind TEXT, amount, PRIMARY KEY(kind,id)) WITHOUT ROWID;
            CREATE TABLE notes(value); INSERT INTO notes VALUES ('a'),('b');")?;
        c.execute_batch(rows)?;
        Ok(())
    };
    write(
        a.path(),
        "INSERT INTO \"a b\" VALUES (10,'r',42),(2,'r',NULL),(1,'p',x'00ff')",
    )?;
    write(
        b.path(),
        "INSERT INTO \"a b\" VALUES (1,'p',x'00ff'),(2,'r',NULL),(10,'r',42)",
    )?;
    let compare = || diff(a.path(), b.path());
    assert!(compare()?.equivalent);
    let c = Connection::open(b.path().join("a.db"))?;
    c.execute_batch("UPDATE \"a b\" SET amount='42' WHERE id=10")?;
    let d = compare()?.first_difference.ok_or("no column difference")?;
    assert_eq!(d.column.as_deref(), Some("amount"));
    assert_eq!(d.key, Some(json!({"kind":"r","id":10})));
    assert_eq!((d.expected, d.actual), (Some(json!(42)), Some(json!("42"))));
    c.execute_batch("DELETE FROM \"a b\" WHERE id=2")?;
    let d = compare()?.first_difference.ok_or("no missing row")?;
    assert_eq!(d.kind, "missing_row");
    assert_eq!(d.key, Some(json!({"kind":"r","id":2})));
    assert_eq!(
        diff(b.path(), a.path())?
            .first_difference
            .ok_or("no extra row")?
            .kind,
        "extra_row"
    );
    c.execute_batch("UPDATE \"a b\" SET amount=42 WHERE id=10; INSERT INTO \"a b\" VALUES(2,'r',NULL); UPDATE notes SET value='x' WHERE rowid=2")?;
    let d = compare()?.first_difference.ok_or("no rowid difference")?;
    assert_eq!(d.key, Some(json!({"rowid":2})));
    c.execute_batch("ALTER TABLE notes ADD COLUMN tag TEXT")?;
    assert_eq!(
        compare()?
            .first_difference
            .ok_or("no schema difference")?
            .kind,
        "extra_column"
    );
    c.execute_batch("DROP TABLE notes")?;
    assert_eq!(
        compare()?
            .first_difference
            .ok_or("no table difference")?
            .kind,
        "missing_table"
    );
    Ok(())
}

#[test]
fn composite_foreign_keys_preserve_membership_and_ignore_declaration_order() -> Test {
    let make = |first: &str, second: &str| -> Result<_, Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let db = Connection::open(dir.path().join("books.db"))?;
        db.execute_batch(&format!(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE ledger(account, currency, PRIMARY KEY(account, currency));
             INSERT INTO ledger VALUES (1,'USD'), (2,'EUR');
             CREATE TABLE transfer(x,y,u,v,
               FOREIGN KEY({first}) REFERENCES ledger(account,currency),
               FOREIGN KEY({second}) REFERENCES ledger(account,currency));"
        ))?;
        Ok((dir, db))
    };
    let (old, original) = make("x,y", "u,v")?;
    let (same, reordered) = make("u,v", "x,y")?;
    let (new, crossed) = make("x,v", "u,y")?;
    assert!(diff(old.path(), same.path())?.equivalent);
    let changed = diff(old.path(), new.path())?;
    assert!(!changed.equivalent);
    assert_eq!(
        changed.failure_id,
        diff(same.path(), new.path())?.failure_id
    );
    let d = changed
        .first_difference
        .ok_or("lost foreign key grouping")?;
    assert_eq!(d.kind, "table_constraints_changed");
    assert_eq!(d.table.as_deref(), Some("transfer"));

    let insert = "INSERT INTO transfer VALUES (1,'USD',2,'EUR')";
    original.execute(insert, [])?;
    reordered.execute(insert, [])?;
    assert_eq!(
        crossed.execute(insert, []).unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
    Ok(())
}

#[test]
fn implicit_parent_keys_keep_column_order_and_duplicate_constraints() -> Test {
    let (old, new) = (tempdir()?, tempdir()?);
    let schema = "CREATE TABLE parent(a,b, PRIMARY KEY(a,b));
                  CREATE TABLE child(x,y, FOREIGN KEY(x,y) REFERENCES parent)";
    Connection::open(old.path().join("books.db"))?.execute_batch(schema)?;
    let candidate = Connection::open(new.path().join("books.db"))?;
    candidate.execute_batch(schema)?;
    assert!(diff(old.path(), new.path())?.equivalent);
    for replacement in [
        "FOREIGN KEY(y,x) REFERENCES parent",
        "FOREIGN KEY(x,y) REFERENCES parent, FOREIGN KEY(x,y) REFERENCES parent",
    ] {
        candidate.execute_batch(&format!(
            "DROP TABLE child; CREATE TABLE child(x,y,{replacement})"
        ))?;
        assert_eq!(
            diff(old.path(), new.path())?
                .first_difference
                .ok_or("lost implicit foreign key change")?
                .kind,
            "table_constraints_changed"
        );
    }
    Ok(())
}

#[test]
fn extensionless_files_and_dotfiles_use_content_hashes() -> Test {
    let (a, b) = (tempdir()?, tempdir()?);
    for dir in [a.path(), b.path()] {
        fs::create_dir(dir.join("nested"))?;
        for name in [
            "json",
            ".toml",
            "nested/.xml",
            ".plist",
            "db",
            "nested/.sqlite",
        ] {
            fs::write(dir.join(name), [0xff])?;
        }
    }
    assert!(diff(a.path(), b.path())?.equivalent);
    fs::write(b.path().join("nested/.xml"), [0xfe])?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("missing file change")?;
    assert_eq!((d.kind, d.path.as_str()), ("file_changed", "nested/.xml"));
    Ok(())
}

#[test]
fn mixed_xml_keeps_named_children_in_order_and_addressable() -> Test {
    let (a, b, meta) = (tempdir()?, tempdir()?, tempdir()?);
    let left = r#"<p><b name="em">X</b>Y</p>"#;
    let right = r#"<p>Y<b name="em">X</b></p>"#;
    fs::write(a.path().join("view.xml"), left)?;
    fs::write(b.path().join("view.xml"), right)?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("lost XML child order")?;
    assert_eq!(d.pointer.as_deref(), Some("/children/0"));
    fs::write(b.path().join("backend.xml"), left)?;
    let spec = pin(
        &meta.path().join("view.simspec"),
        r#"
        [[invariants]]
        kind="json_field_equals"
        path="view.xml"
        pointer="/keys/em/children/0"
        expected="X"
        [[invariants]]
        kind="world_converged"
        backend="backend.xml"
        participants=["view.xml"]
    "#,
    )?;
    let mismatch = verify(&spec, b.path(), None)?
        .first_difference
        .ok_or("expected divergence")?;
    assert_eq!(mismatch.kind, "world_diverged");
    fs::write(b.path().join("view.xml"), left)?;
    assert!(verify(&spec, b.path(), None)?.passed);
    Ok(())
}

#[test]
fn ignores_only_ordering_noise() -> Test {
    let a = tempdir()?;
    let b = tempdir()?;
    for (name, left, right) in [
        (
            "a.json",
            r#"{"nested":{"x":0,"s":"a"},"b":1}"#,
            r#"{"b":1,"nested":{"s":"a","x":0}}"#,
        ),
        ("b.toml", "x=1\ny=2", "y=2\nx=1"),
        (
            "c.xml",
            r#"<map><int name="count" value="2"/><string name="title">cat</string></map>"#,
            r#"<map><string name="title">cat</string><int value="2" name="count"/></map>"#,
        ),
        (
            "d.plist",
            "<plist version=\"1.0\"><dict><key>x</key><true/><key>y</key><integer>3</integer></dict></plist>",
            "<plist version=\"1.0\"><dict><key>y</key><integer>3</integer><key>x</key><true/></dict></plist>",
        ),
        ("z.bin", "abc", "abc"),
    ] {
        fs::write(a.path().join(name), left)?;
        fs::write(b.path().join(name), right)?;
    }
    assert!(diff(a.path(), b.path())?.equivalent);
    assert_ne!(world_sha256(a.path())?, world_sha256(b.path())?);
    fs::write(b.path().join("z.bin"), b"abd")?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("no file change")?;
    assert_eq!(
        d.expected,
        Some(json!(file_sha256(&a.path().join("z.bin"))?))
    );
    fs::write(
        b.path().join("a.json"),
        r#"{"b":1,"nested":{"s":"a","x":2}}"#,
    )?;
    assert_eq!(
        diff(a.path(), b.path())?
            .first_difference
            .ok_or("no json change")?
            .pointer
            .as_deref(),
        Some("/nested/x")
    );
    fs::write(b.path().join("a.json"), b"bad json")?;
    assert!(diff(a.path(), b.path()).is_err());
    Ok(())
}

#[test]
fn ordered_wire_and_commit_identity() -> Test {
    let a = tempdir()?;
    let b = tempdir()?;
    let meta = tempdir()?;
    let spec = pin(
        &meta.path().join("http.simspec"),
        r#"
        [[invariants]]
        kind = "http_at_most_once"
        path = "wire.jsonl"
        endpoint = "/refunds"
    "#,
    )?;
    let retry = r#"{"method":"POST","path":"/refunds","status":503,"body":{"op_id":"x","n":7}}"#;
    let commit = r#"{"method":"post","path":"/refunds","status":201,"body":{"n":7,"op_id":"x"}}"#;
    fs::write(a.path().join("wire.jsonl"), format!("{retry}\n{commit}"))?;
    let wire = b.path().join("wire.jsonl");
    fs::write(&wire, format!("{retry}\n{}", retry.replace("503", "201")))?;
    assert!(diff(a.path(), b.path())?.equivalent);
    assert!(verify(&spec, b.path(), None)?.passed);
    fs::write(&wire, format!("{retry}\n{commit}\n{commit}"))?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("no duplicate")?;
    assert_eq!(d.kind, "http_duplicate");
    assert_eq!(verify(&spec, b.path(), None)?.first_difference, Some(d));
    fs::write(&wire, format!("{retry}\n{}", commit.replace('7', "8")))?;
    assert_eq!(
        diff(a.path(), b.path())?
            .first_difference
            .ok_or("no body change")?
            .pointer
            .as_deref(),
        Some("/1/body/n")
    );
    fs::write(&wire, format!("{commit}\n{retry}"))?;
    assert!(!diff(a.path(), b.path())?.equivalent);
    Ok(())
}

#[test]
fn pin_and_all_oracle_predicates_fail_closed() -> Test {
    let before = tempdir()?;
    let after = tempdir()?;
    let meta = tempdir()?;
    let file = meta.path().join("prefs.simspec");
    let body = r#"
        [[invariants]]
        kind="sqlite_row_count"
        path="x.db"
        table="refunds"
        op=">="
        expected=1
        [[invariants]]
        kind="sqlite_query_assert"
        path="x.db"
        query="SELECT count(*) FROM refunds WHERE op_id = 'refund-42'"
        op="<="
        expected=1
        [[invariants]]
        kind="sqlite_rows_preserved"
        path="x.db"
        table="refunds"
        ids_only=true
        [[invariants]]
        kind="prefs_preserved"
        path="a.json"
        [[invariants]]
        kind="json_field_equals"
        path="a.json"
        pointer="/account/name"
        expected="sam"
        [[invariants]]
        kind="world_converged"
        backend="backend.json"
        participants=["client.json","other.json"]
    "#;
    let spec = pin(&file, body)?;
    assert!(PinnedSpec::load(&file, None).is_err());
    let original_pin = spec.sha256().to_owned();
    fs::write(&file, body.replace("expected=1", "expected=0"))?;
    assert!(PinnedSpec::load(&file, Some(&original_pin)).is_err());
    for dir in [before.path(), after.path()] {
        Connection::open(dir.join("x.db"))?.execute_batch("CREATE TABLE refunds(id INTEGER PRIMARY KEY, op_id TEXT); INSERT INTO refunds VALUES(1,'refund-42');")?;
        fs::write(dir.join("a.json"), r#"{"account":{"name":"sam"}}"#)?;
    }
    for name in ["backend", "client", "other"] {
        fs::write(
            after.path().join(format!("{name}.json")),
            r#"{"balance":42}"#,
        )?;
    }
    let run = || verify(&spec, after.path(), Some(before.path()));
    fs::write(
        after.path().join("a.json"),
        r#"{"account":{"name":"sam","new":true}}"#,
    )?;
    assert!(run()?.passed);
    assert!(verify(&spec, after.path(), None).is_err());
    fs::write(after.path().join("other.json"), r#"{"balance":41}"#)?;
    assert_eq!(
        run()?
            .first_difference
            .ok_or("participant divergence")?
            .kind,
        "world_diverged"
    );
    fs::write(after.path().join("a.json"), "{}")?;
    assert_eq!(
        run()?.first_difference.ok_or("lost pref")?.kind,
        "missing_field"
    );
    let c = Connection::open(after.path().join("x.db"))?;
    c.execute_batch("INSERT INTO refunds VALUES(2,'refund-42')")?;
    assert_eq!(
        run()?.first_difference.ok_or("lost query")?.kind,
        "sqlite_query_assert"
    );
    c.execute_batch("DELETE FROM refunds WHERE id=1")?;
    assert_eq!(
        run()?.first_difference.ok_or("lost primary key")?.kind,
        "missing_row"
    );
    c.execute_batch("DELETE FROM refunds")?;
    assert_eq!(
        run()?.first_difference.ok_or("lost count")?.kind,
        "sqlite_row_count"
    );
    Ok(())
}

#[test]
fn read_only_single_scalar_and_parser_limits() -> Test {
    let world = tempdir()?;
    let meta = tempdir()?;
    Connection::open(world.path().join("a.db"))?
        .execute_batch("CREATE TABLE t(n); INSERT INTO t VALUES (1),(2)")?;
    let digest = world_sha256(world.path())?;
    for query in [
        "DELETE FROM t RETURNING n",
        "SELECT 1; SELECT 2",
        "SELECT 1,2",
        "SELECT n FROM t",
        "SELECT n FROM t WHERE 0",
        "PRAGMA user_version",
    ] {
        let spec = pin(
            &meta.path().join("x.simspec"),
            &format!(
                "[[invariants]]\nkind='sqlite_query_assert'\npath='a.db'\nquery='{query}'\nexpected=1"
            ),
        )?;
        assert!(verify(&spec, world.path(), None).is_err(), "{query}");
    }
    assert_eq!(digest, world_sha256(world.path())?);
    let big = world.path().join("big.json");
    fs::File::create(&big)?.set_len(17 * 1024 * 1024)?;
    assert!(diff(world.path(), world.path()).is_err());
    fs::remove_file(big)?;
    symlink(meta.path(), world.path().join("link"))?;
    assert!(world_sha256(world.path()).is_err());
    Ok(())
}

#[test]
fn binary_plist_matches_typed_xml_and_reports_changed_values() -> Test {
    let a = tempdir()?;
    let b = tempdir()?;
    let plist = a.path().join("prefs.plist");
    fs::write(
        &plist,
        r#"<plist version="1.0"><dict><key>flags</key><array><true/><false/></array></dict></plist>"#,
    )?;
    plist::Value::from_file(&plist)?.to_file_binary(b.path().join("prefs.plist"))?;
    assert!(diff(a.path(), b.path())?.equivalent);
    fs::write(
        &plist,
        r#"<plist version="1.0"><dict><key>flags</key><array><true/><true/></array></dict></plist>"#,
    )?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("no plist difference")?;
    assert_eq!(d.pointer.as_deref(), Some("/flags/1"));
    Ok(())
}

#[test]
fn unique_indexes_and_unnamed_xml_properties() -> Test {
    let (a, b) = (tempdir()?, tempdir()?);
    let schema = "CREATE TABLE t (op_id TEXT)";
    Connection::open(a.path().join("z.db"))?.execute_batch(schema)?;
    let db = Connection::open(b.path().join("z.db"))?;
    db.execute_batch(schema)?;
    fs::write(
        a.path().join("p.xml"),
        "<prefs><base>1</base><name>a</name></prefs>",
    )?;
    fs::write(
        b.path().join("p.xml"),
        "<prefs><name>a</name><base>1</base></prefs>",
    )?;
    assert!(diff(a.path(), b.path())?.equivalent);
    db.execute_batch("CREATE UNIQUE INDEX guard ON t(op_id)")?;
    assert_eq!(
        diff(a.path(), b.path())?
            .first_difference
            .ok_or("unique index difference")?
            .kind,
        "table_constraints_changed"
    );
    Ok(())
}

#[test]
fn large_json_numbers_preserve_replay_and_difference_identity() -> Test {
    let (a, b) = (tempdir()?, tempdir()?);
    let trace = a.path().join("trace.json");
    fs::write(&trace, "[18446744073709551617]")?;
    fs::write(b.path().join("trace.json"), "[18446744073709551616]")?;
    let d = diff(a.path(), b.path())?
        .first_difference
        .ok_or("rounded number")?;
    assert_eq!(d.pointer.as_deref(), Some("/0"));
    let input = simbox_verify::read_json(&trace)?;
    let reduced = simbox_verify::shrink::ddmin(input, 1, |steps| {
        Ok((serde_json::to_string(steps)? == "[18446744073709551617]").then(|| "precise".into()))
    })?;
    assert_eq!(
        serde_json::to_string(&reduced.trace)?,
        "[18446744073709551617]"
    );
    Ok(())
}
