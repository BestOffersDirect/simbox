"""Exercise the offline expense policy against a supplied native Simbox binary."""
# ruff: noqa: PT009, PT027 -- use stdlib unittest without installing pytest.

from __future__ import annotations

import hashlib
import io
import json
import os
import plistlib
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from typing import Any

import expense

BINARY: Path
APP = [sys.executable, "-I", str(expense.HERE / "expense.py")]
POLICY = ["--spec", str(expense.SPEC), "--spec-sha256", expense.PIN]
TRACE = expense.HERE / "trace.json"
MINIMAL = json.loads((expense.HERE / "minimal.json").read_bytes())


class ExpenseContract(unittest.TestCase):
    def setUp(self) -> None:
        tmp = self.enterContext(tempfile.TemporaryDirectory(prefix="offline expense "))
        self.root = Path(tmp).resolve()
        self.env = {**os.environ, "SIMBOX_HOME": str(self.root / "home"), "LC_ALL": "C"}
        self.before = self.root / "before"
        expense.initialize(self.before)
        self.fixed = self.play("fixed")
        self.other = self.root / "other"
        shutil.copytree(self.fixed, self.other)

    def play(self, mode: str, trace: list[str] | None = None) -> Path:
        world = self.root / mode
        shutil.copytree(self.before, world)
        if trace is None:
            with TRACE.open("rb") as stream:
                trace = expense.read_trace(stream)
        expense.run(world, mode, trace)
        return world

    def cli(self, *argv: str | Path, status: int = 0) -> dict[str, Any]:
        result = subprocess.run(
            [BINARY, *argv, "--json"], cwd=self.root, env=self.env, capture_output=True, timeout=90
        )
        self.assertEqual(result.returncode, status, (argv, result.stdout, result.stderr))
        report: dict[str, Any] = json.loads(result.stdout)
        return report

    def verify(self, world: Path, status: int = 0) -> dict[str, Any]:
        return self.cli("verify", "--before", self.before, "--world", world, *POLICY, status=status)

    def test_rewrite(self) -> None:
        original = {p.name: p.read_bytes() for p in self.before.iterdir()}
        self.assertEqual(hashlib.sha256(expense.SPEC.read_bytes()).hexdigest(), expense.PIN)
        args: list[str | Path] = [
            "equiv",
            "--from",
            self.before,
            "--seed",
            "0",
            *POLICY,
            "--old",
            *APP,
            "baseline",
            TRACE,
            "--new",
            *APP,
        ]
        bad = self.cli(*args, "buggy", TRACE, status=1)
        witness = bad["first_difference"]
        self.assertEqual((witness["kind"], witness["table"]), ("extra_row", "charges"))
        self.assertEqual(
            witness["actual"], {"seq": 2, "op": "travel-42", "expense_id": 42, "cents": 1299}
        )
        self.assertEqual(bad["receipt"]["first_difference"]["kind"], "http_duplicate")
        self.assertEqual(
            bad["receipt"]["failure_id"], self.verify(self.play("buggy"), 1)["failure_id"]
        )
        good = self.cli(*args, "fixed", TRACE)
        self.assertTrue(good["equivalent"])
        self.assertTrue(good["receipt"]["passed"])
        self.assertEqual(good["receipt"]["seeds_checked"], [0])
        self.assertEqual(good["receipt"]["spec_sha256"], expense.PIN)
        self.assertEqual(good["receipt"]["checkpoint_sha256"], bad["checkpoint_sha256"])
        self.assertNotEqual(good["candidate_sha256"], bad["candidate_sha256"])
        self.assertEqual(original, {p.name: p.read_bytes() for p in self.before.iterdir()})

    def test_commit_precedes_retry(self) -> None:
        lost = self.play("buggy", MINIMAL[:-1])
        with closing(sqlite3.connect(lost / "expenses.sqlite")) as db:
            self.assertEqual(db.execute("PRAGMA user_version").fetchone(), (2,))
            self.assertEqual(db.execute("SELECT * FROM outbox").fetchall(), [(42, "travel-42")])
            self.assertEqual(
                db.execute("SELECT op,cents FROM charges").fetchall(), [("travel-42", 1299)]
            )
        self.assertEqual(json.loads((lost / "client.json").read_bytes())["acknowledged"], [])
        self.assertTrue(self.verify(self.fixed)["passed"])

    def test_shrink_and_bisect(self) -> None:
        bad = self.verify(self.play("buggy"), 1)
        good = self.verify(self.fixed)
        small = self.cli(
            "shrink", "--trace", TRACE, "--retries", "2", "--cmd", *APP, "replay", BINARY
        )
        self.assertEqual(small["trace"], MINIMAL)
        self.assertEqual(small["failure_id"], bad["failure_id"])
        self.assertEqual(small["original_steps"], 8)
        self.assertEqual(
            small["passes"] + small["failures"] + small["other_failures"], 2 * small["probes"]
        )
        history = {
            "checkpoint": "before",
            "checkpoint_sha256": good["checkpoint_sha256"],
            "spec_sha256": expense.PIN,
            "revisions": [
                {"revision": mode, "world": mode, "artifact_sha256": r["world_sha256"]}
                for mode, r in (("fixed", good), ("buggy", bad))
            ],
        }
        (self.root / "history.json").write_text(json.dumps(history), encoding="utf-8")
        boundary = self.cli("bisect", "--history", "history.json", *POLICY)
        self.assertEqual(boundary["verdict"], "Exact")
        self.assertEqual(boundary["first_bad"]["revision"], "buggy")

    def test_formatting_does_not_change_semantics(self) -> None:
        prefs = self.other / "prefs.plist"
        prefs.write_bytes(
            plistlib.dumps(plistlib.loads(prefs.read_bytes()), fmt=plistlib.FMT_BINARY)
        )
        client = self.other / "client.json"
        values = json.loads(client.read_bytes())
        client.write_text(json.dumps(dict(reversed(values.items())), indent=4), encoding="utf-8")
        with closing(sqlite3.connect(self.other / "expenses.sqlite")) as db:
            db.execute("VACUUM")
        self.assertTrue(self.cli("diff", self.fixed, self.other)["equivalent"])
        self.assertNotEqual(
            self.verify(self.other)["world_sha256"], self.verify(self.fixed)["world_sha256"]
        )

    def test_preservation_and_exact_diff_are_distinct(self) -> None:
        prefs = self.other / "prefs.plist"
        prefs.write_bytes(plistlib.dumps({"currency": "USD", "sync": True, "theme": "dark"}))
        self.assertTrue(self.verify(self.other)["passed"])
        diff = self.cli("diff", self.fixed, self.other, status=1)
        self.assertEqual(diff["first_difference"]["pointer"], "/theme")
        prefs.write_bytes(plistlib.dumps({"currency": "USD", "sync": False}))
        self.assertEqual(self.verify(self.other, 1)["first_difference"]["pointer"], "/sync")

    def test_same_balance_does_not_excuse_an_extra_charge(self) -> None:
        with closing(sqlite3.connect(self.other / "expenses.sqlite")) as db:
            db.executescript("""
                INSERT INTO charges VALUES(2,'travel-42',42,1299);
                INSERT INTO charges VALUES(3,'refund-42',42,-1299);
            """)
            self.assertEqual(db.execute("SELECT SUM(cents) FROM charges").fetchone(), (1299,))
        self.assertEqual(self.verify(self.other, 1)["first_difference"]["kind"], "sqlite_row_count")

    def test_migration_must_preserve_the_queued_purchase(self) -> None:
        with closing(sqlite3.connect(self.other / "expenses.sqlite")) as db, db:
            db.execute("DELETE FROM expenses WHERE id=42")
        d = self.verify(self.other, 1)["first_difference"]
        self.assertEqual((d["kind"], d["key"]), ("missing_row", {"id": 42}))

    def test_numeric_type_and_convergence(self) -> None:
        (self.other / "client.json").write_bytes(
            b'{"acknowledged":["travel-42"],"total_cents":1299.0}'
        )
        d = self.verify(self.other, 1)["first_difference"]
        self.assertEqual(d["pointer"], "/total_cents")
        (self.other / "client.json").write_bytes((self.fixed / "client.json").read_bytes())
        (self.other / "server.json").write_bytes(b'{"acknowledged":[],"total_cents":1299}')
        self.assertEqual(self.verify(self.other, 1)["first_difference"]["kind"], "world_diverged")

    def test_transcript_is_required_and_ordered(self) -> None:
        wire = self.other / "wire.http.json"
        rows = json.loads(wire.read_bytes())
        wire.unlink()
        self.assertEqual(self.verify(self.other, 1)["first_difference"]["kind"], "missing_file")
        for changed in ([], rows[::-1], [rows[0], {**rows[1], "idempotency_key": "different"}]):
            with self.subTest(changed=changed):
                wire.write_text(json.dumps(changed), encoding="utf-8")
                self.assertEqual(
                    self.verify(self.other, 1)["first_difference"]["kind"], "json_field_equals"
                )
                if changed:
                    self.assertEqual(
                        self.cli("diff", self.fixed, self.other, status=1)["first_difference"][
                            "kind"
                        ],
                        "http_changed",
                    )

    def test_trace_validation_precedes_mutation(self) -> None:
        for raw in (
            b"{}",
            b'[["sync"]]',
            b'["unknown"]',
            b"[]" + b" " * 4095,
            json.dumps(["sync"] * 65).encode(),
        ):
            with self.subTest(size=len(raw)), self.assertRaises(ValueError):
                expense.read_trace(io.BytesIO(raw))
        with self.assertRaises(FileExistsError):
            expense.initialize(self.before)
        with self.assertRaises(ValueError):
            expense.run(self.fixed, "buggy", MINIMAL)
        self.assertTrue(self.verify(self.fixed)["passed"])

    def test_bad_inputs_are_errors(self) -> None:
        for name, payload in (
            ("client.json", rb'{"a":1,"\u0061":2}'),
            ("prefs.plist", b"not a plist"),
            ("wire.http.json", b'[{"method":"POST","path":"/expenses","status":999}]'),
            ("expenses.sqlite", b"invalid database"),
        ):
            with self.subTest(name=name):
                path = self.other / name
                path.write_bytes(payload)
                self.assertFalse(self.verify(self.other, 2)["ok"])
                path.write_bytes((self.fixed / name).read_bytes())
        changed = self.root / "tampered.simspec"
        changed.write_bytes(expense.SPEC.read_bytes() + b"\n")
        error = self.cli(
            "verify",
            "--world",
            self.fixed,
            "--before",
            self.before,
            "--spec",
            changed,
            "--spec-sha256",
            expense.PIN,
            status=2,
        )
        self.assertIn("mismatch", error["error"])

    def test_mcp_clock_and_verification(self) -> None:
        calls = [
            (
                "simbox_verify",
                dict(
                    world="fixed", before="before", spec=str(expense.SPEC), spec_sha256=expense.PIN
                ),
            ),
            ("fault_arm", dict(upstream="127.0.0.1:1", epoch_ms=10)),
            ("clock_advance", dict(expected_ms=10, millis=5)),
            ("clock_advance", dict(expected_ms=10, millis=50)),
            ("clock_advance", dict(expected_ms=15, millis=1)),
            ("fault_stop", {}),
        ]
        messages = [
            dict(jsonrpc="2.0", method="initialize", id=0, params={}),
            dict(jsonrpc="2.0", method="notifications/initialized"),
            *(
                dict(
                    jsonrpc="2.0", method="tools/call", id=i, params=dict(name=name, arguments=args)
                )
                for i, (name, args) in enumerate(calls, 1)
            ),
        ]
        result = subprocess.run(
            [BINARY, "mcp"],
            cwd=self.root,
            env=self.env,
            timeout=15,
            check=True,
            input="".join(json.dumps(m) + "\n" for m in messages).encode(),
            capture_output=True,
        )
        replies = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertEqual([r["id"] for r in replies], list(range(7)))
        outcomes = [r["result"] for r in replies[1:]]
        self.assertEqual(
            [r["isError"] for r in outcomes], [False, False, False, True, False, False]
        )
        data = [r["structuredContent"] for r in outcomes]
        self.assertEqual(data[0], self.verify(self.fixed))
        self.assertIn("stale", data[3]["error"])
        self.assertEqual((data[2]["epoch_ms"], data[4]["epoch_ms"]), (15, 16))


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("usage: check.py PATH_TO_SIMBOX [unittest options]")
    BINARY = Path(sys.argv.pop(1)).resolve(strict=True)
    unittest.main(verbosity=2)
