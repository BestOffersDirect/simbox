"""Reproduce a duplicate charge and verify the fix with an installed Simbox CLI."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

import expense

APP = [sys.executable, "-I", str(expense.HERE / "expense.py")]
POLICY = ["--spec", str(expense.SPEC), "--spec-sha256", expense.PIN]
TRACE = expense.FIXTURES / "trace.json"


def cli(binary: Path, root: Path, *args: str | Path, status: int = 0) -> dict[str, Any]:
    result = subprocess.run(
        [binary, *args, "--json"],
        cwd=root,
        env={**os.environ, "SIMBOX_HOME": str(root / "home"), "LC_ALL": "C"},
        capture_output=True,
        timeout=180 if args[0] == "shrink" else 60,
    )
    if result.returncode != status:
        detail = (result.stdout or result.stderr).decode("utf-8", errors="replace")
        raise RuntimeError(f"{args[0]} exited {result.returncode}: {detail}")
    report: dict[str, Any] = json.loads(result.stdout)
    return report


def run(binary: Path, root: Path) -> dict[str, Any]:
    before = root / "before"
    expense.initialize(before)
    compare: list[str | Path] = [
        "equiv",
        "--from",
        before,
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
    bad = cli(binary, root, *compare, "buggy", TRACE, status=1)
    good = cli(binary, root, *compare, "fixed", TRACE)
    if (
        bad["first_difference"]["kind"] != "extra_row"
        or bad["first_difference"]["table"] != "charges"
        or bad["receipt"]["first_difference"]["kind"] != "http_duplicate"
        or not good["equivalent"]
        or not good["receipt"]["passed"]
    ):
        raise RuntimeError("expected a duplicate charge and a matching fixed rewrite")

    # Shrink the invariant violation. The row difference has its own distinct ID.
    small = cli(
        binary, root, "shrink", "--trace", TRACE, "--retries", "2", "--cmd", *APP, "replay", binary
    )
    if small["failure_id"] != bad["receipt"]["failure_id"]:
        raise RuntimeError("reduction changed the failure")
    if small["trace"] != expense.load_trace(expense.FIXTURES / "minimal.json"):
        raise RuntimeError("reduction did not match the saved five-event trace")
    (root / "minimal.json").write_text(json.dumps(small["trace"]) + "\n", encoding="utf-8")

    # Retain the replayed databases and observations for inspection. The fix
    # belongs after the regression, outside the monotone history for bisect.
    revisions = []
    verification = {}
    for mode in ("baseline", "buggy", "fixed"):
        world = root / mode
        shutil.copytree(before, world)
        expense.run(world, mode, small["trace"])
        receipt = cli(
            binary,
            root,
            "verify",
            "--before",
            before,
            "--world",
            world,
            *POLICY,
            status=int(mode == "buggy"),
        )
        if mode == "buggy" and receipt["failure_id"] != small["failure_id"]:
            raise RuntimeError("the saved replay lost the duplicate")
        verification[mode] = receipt
        if mode != "fixed":
            revisions.append(
                dict(revision=mode, world=mode, artifact_sha256=receipt["world_sha256"])
            )
    cli(binary, root, "diff", "baseline", "fixed")
    history = dict(
        checkpoint="before",
        checkpoint_sha256=good["checkpoint_sha256"],
        spec_sha256=expense.PIN,
        revisions=revisions,
    )
    (root / "history.json").write_text(json.dumps(history, indent=2) + "\n", encoding="utf-8")
    boundary = cli(binary, root, "bisect", "--history", "history.json", *POLICY)
    if boundary["verdict"] != "Exact" or boundary["first_bad"]["revision"] != "buggy":
        raise RuntimeError("expected the regression at the buggy rewrite")
    return dict(
        directory=str(root),
        buggy=bad,
        fixed=good,
        reduction=small,
        verification=verification,
        boundary=boundary,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="path to the installed simbox executable")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error("expected an executable file")
    home = Path(os.environ.get("SIMBOX_HOME") or Path.home() / ".local/share/simbox")
    home.mkdir(mode=0o700, parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=home, prefix="expense-")).resolve()
    sys.stderr.write(f"Inspect the replay in {root}\n")
    report = run(binary, root)
    json.dump(report, sys.stdout, indent=2)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
        sys.stderr.write(f"expense demo: {exc}\n")
        sys.exit(2)
