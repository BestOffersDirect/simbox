"""One offline purchase, a schema upgrade, a lost HTTP reply and a durable retry."""

from __future__ import annotations

import argparse
import json
import os
import plistlib
import shutil
import socket
import sqlite3
import stat
import subprocess
import sys
from contextlib import closing
from http.client import HTTPConnection, HTTPException, RemoteDisconnected
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from socketserver import BaseServer
from typing import Any, BinaryIO

HERE = Path(__file__).resolve().parent
FIXTURES = HERE.parents[1] / "specs" / "offline-expense"
SPEC = FIXTURES / "expense.simspec"
# Replay every probe against the reviewed policy, even if the sidecar changes.
PIN = "31f8a46acb4f6c5d0c9fc7f8f8ca5bb66c506f79a6a7a9bd27f394eb8efffc0f"
EVENTS = {"migrate", "reconnect", "drop_after_commit", "sync", "retry"}


def initialize(root: Path) -> None:
    """Create the pre-upgrade world once, with the purchase still queued."""
    root.mkdir(mode=0o700)
    with closing(sqlite3.connect(root / "expenses.sqlite")) as db:
        db.executescript("""
            PRAGMA user_version = 1;
            CREATE TABLE expenses(id INTEGER PRIMARY KEY, cents INTEGER, currency TEXT);
            CREATE TABLE outbox(expense_id INTEGER PRIMARY KEY, op TEXT UNIQUE);
            INSERT INTO expenses VALUES(42, 1299, 'USD');
            INSERT INTO outbox VALUES(42, 'travel-42');
        """)
    (root / "prefs.plist").write_bytes(plistlib.dumps({"currency": "USD", "sync": True}))


def migrate(db: sqlite3.Connection) -> None:
    db.executescript("""
        BEGIN;
        ALTER TABLE expenses ADD COLUMN category TEXT DEFAULT 'travel';
        CREATE TABLE receipts(op TEXT PRIMARY KEY);
        CREATE TABLE charges(seq INTEGER PRIMARY KEY, op TEXT, expense_id INTEGER, cents INTEGER);
        PRAGMA user_version = 2;
        COMMIT;
    """)


def post(db: sqlite3.Connection, mode: str, drop: bool, wire: list[dict[str, Any]]) -> bool:
    """Use a connected socket pair so no other process can post to the fixture."""
    op, key, amount = db.execute(
        "SELECT op, id, cents FROM outbox JOIN expenses ON expense_id = id"
    ).fetchone()
    body = json.dumps({"id": key, "cents": amount}).encode()

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            operation = self.headers["Idempotency-Key"]
            with db:
                if mode == "baseline":
                    # Reference implementation consults the charge ledger directly.
                    charge = not db.execute(
                        "SELECT 1 FROM charges WHERE op = ?", (operation,)
                    ).fetchone()
                else:
                    first = db.execute(
                        "INSERT INTO receipts VALUES (?) ON CONFLICT(op) DO NOTHING", (operation,)
                    ).rowcount
                    # Regression: the rewrite ignores a rejected duplicate claim.
                    charge = mode == "buggy" or first == 1
                if charge:
                    db.execute(
                        "INSERT INTO charges(op, expense_id, cents) VALUES(?, ?, ?)",
                        (operation, data["id"], data["cents"]),
                    )
                    if mode == "baseline":
                        db.execute("INSERT INTO receipts VALUES (?)", (operation,))
            status = 201 if charge else 200
            wire.append(
                dict(
                    method=self.command,
                    path=self.path,
                    body=data,
                    status=status,
                    idempotency_key=operation,
                    committed=charge,
                )
            )
            if not drop:
                self.send_response_only(status)
                self.send_header("Content-Length", "0")
                self.end_headers()

    with closing(HTTPConnection("localhost", timeout=3)) as client:
        client.sock, peer = socket.socketpair()
        client.sock.settimeout(3)
        with peer, BaseServer(("localhost", 0), Handler) as server:
            peer.settimeout(3)
            client.request("POST", "/expenses", body, {"Idempotency-Key": op})
            Handler(peer, ("localhost", 0), server)
        try:
            with client.getresponse() as response:
                if response.status not in (200, 201):
                    raise RuntimeError(f"unexpected status {response.status}")
        except RemoteDisconnected:
            if not drop:
                raise
            return False
        if drop:
            raise RuntimeError("lost-reply fault did not fire")
        return True


def validate(events: object) -> list[str]:
    if (
        not isinstance(events, list)
        or len(events) > 64
        or any(not isinstance(e, str) or e not in EVENTS for e in events)
    ):
        raise ValueError("expected at most 64 expense events")
    return events


def read_trace(stream: BinaryIO) -> list[str]:
    data = stream.read(4097)
    if len(data) > 4096:
        raise ValueError("trace exceeds 4096 bytes")
    try:
        return validate(json.loads(data.decode("utf-8")))
    except RecursionError as exc:
        raise ValueError("trace nesting is too deep") from exc


def load_trace(path: Path) -> list[str]:
    def open_input(name: str, flags: int) -> int:
        return os.open(name, flags | os.O_NONBLOCK | os.O_NOFOLLOW)

    with open(path, "rb", opener=open_input) as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError("expected a regular trace file")
        return read_trace(stream)


def run(root: Path, mode: str, events: list[str]) -> None:
    if mode not in {"baseline", "buggy", "fixed"}:
        raise ValueError("invalid implementation")
    validate(events)
    ready = online = drop = uncertain = False
    wire: list[dict[str, Any]] = []
    path = root / "expenses.sqlite"
    if root.is_symlink() or path.is_symlink() or not path.is_file() or path.stat().st_nlink != 1:
        raise ValueError("expected a private fixture database")
    for suffix in ("-journal", "-wal", "-shm"):
        if os.path.lexists(path.with_name(path.name + suffix)):
            raise ValueError("expected a closed fixture database without sidecars")
    with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=rw", uri=True)) as db:
        db.execute("PRAGMA trusted_schema = OFF")
        if db.execute("PRAGMA user_version").fetchone() != (1,):
            raise ValueError("start from a fresh copy of schema version 1")
        for name in ("client.json", "server.json", "wire.http.json"):
            if os.path.lexists(root / name):
                raise FileExistsError(f"refusing to replace {name}")
        if db.execute("SELECT * FROM expenses LIMIT 2").fetchall() != [
            (42, 1299, "USD")
        ] or db.execute("SELECT * FROM outbox LIMIT 2").fetchall() != [(42, "travel-42")]:
            raise ValueError("expected the queued travel-42 purchase")
        for event in events:
            if event == "migrate" and not ready:
                migrate(db)
                ready = True
            elif event == "reconnect":
                online = True
            elif event == "drop_after_commit":
                drop = True
            elif (
                ready
                and online
                and event == ("retry" if uncertain else "sync")
                and db.execute("SELECT 1 FROM outbox").fetchone()
            ):
                uncertain = not post(db, mode, drop, wire)
                wire[-1]["acknowledged"] = not uncertain
                drop = False
                if not uncertain:
                    with db:
                        db.execute("DELETE FROM outbox WHERE expense_id = 42")
        client = db.execute(
            "SELECT cents FROM expenses WHERE id NOT IN (SELECT expense_id FROM outbox)"
        ).fetchone()
        charges = (
            db.execute("SELECT op, cents FROM charges ORDER BY seq").fetchall() if ready else []
        )
    observations = {
        "client.json": {
            "acknowledged": ["travel-42"] if client else [],
            "total_cents": client[0] if client else 0,
        },
        "server.json": {
            "acknowledged": [row[0] for row in charges],
            "total_cents": sum(row[1] for row in charges),
        },
        "wire.http.json": wire,
    }
    for name, value in observations.items():
        with (root / name).open("x", encoding="utf-8") as output:
            json.dump(value, output, sort_keys=True)


def replay(binary: Path) -> int:
    """Shrink only against a native verification failure, never an app error."""
    events = read_trace(sys.stdin.buffer)
    initialize(Path("before"))
    shutil.copytree("before", "after")
    run(Path("after"), "buggy", events)
    result = subprocess.run(
        [
            binary,
            "verify",
            "--before",
            "before",
            "--world",
            "after",
            "--spec",
            SPEC,
            "--spec-sha256",
            PIN,
            "--json",
        ],
        capture_output=True,
        timeout=10,
        env={**os.environ, "LC_ALL": "C"},
    )
    if result.returncode not in (0, 1):
        raise RuntimeError(result.stdout or result.stderr)
    report = json.loads(result.stdout)
    if not report["passed"]:
        json.dump(report, sys.stdout)
    return result.returncode


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    modes.add_parser("init").add_argument("destination", type=Path)
    modes.add_parser("replay").add_argument("binary", type=Path)
    for mode in ("baseline", "buggy", "fixed"):
        modes.add_parser(mode).add_argument("trace", type=Path)
    args = parser.parse_args()
    if args.mode == "init":
        initialize(args.destination)
    elif args.mode == "replay":
        return replay(args.binary)
    else:
        run(Path.cwd(), args.mode, load_trace(args.trace))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (
        ValueError,
        OSError,
        sqlite3.Error,
        RuntimeError,
        HTTPException,
        subprocess.TimeoutExpired,
    ) as exc:
        # The shrinker reserves stdout for a native verification witness.
        error = {"ok": False, "type": type(exc).__name__, "error": str(exc)}
        sys.stderr.write(json.dumps(error) + "\n")
        sys.exit(2)
