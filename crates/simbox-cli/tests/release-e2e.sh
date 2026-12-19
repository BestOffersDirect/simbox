#!/usr/bin/env bash
# Run against exactly the installed executable, independent of the checkout.
set -euo pipefail
case "${1:-}" in
  /*) test -x "$1" ;;
  *) echo "Expected an absolute path to the installed simbox executable" >&2; exit 2 ;;
esac
exec python3 -I - "$1" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile

binary = sys.argv[1]
tmp = tempfile.TemporaryDirectory(prefix="simbox release ")
root = Path(tmp.name).resolve()
os.chdir(root)
os.environ["SIMBOX_HOME"] = str(root / "scratch")
os.environ["LC_ALL"] = "C"


def cli(*args, status=0):
    run = subprocess.run([binary, *args, "--json"], capture_output=True, timeout=60)
    assert run.returncode == status, (args, run.returncode, run.stdout, run.stderr)
    return json.loads(run.stdout)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


start = root / "before"
start.mkdir()
db = start / "expenses.sqlite"
with sqlite3.connect(db) as conn:
    conn.execute("CREATE TABLE expenses(id INTEGER PRIMARY KEY, state TEXT, cents INTEGER)")
    conn.executemany("INSERT INTO expenses VALUES(?, ?, ?)", [(1, "paid", 90), (42, "pending", 123)])
conn.close()
original = sha(db)

upgrade = root / "upgrade.py"
upgrade.write_text("""
import json, os, sqlite3, sys
assert os.environ["SIMBOX_SEED"] == "91"
with sqlite3.connect("expenses.sqlite") as c:
    c.execute("ALTER TABLE expenses ADD COLUMN memo TEXT")
    if sys.argv[1] == "broken":
        c.execute("DELETE FROM expenses WHERE state = 'pending'")
    if sys.argv[1] == "fixed":
        c.execute("UPDATE expenses SET memo = NULL WHERE state = 'pending'")
with open("settings.json", "w") as f:
    json.dump({"seed": int(os.environ["SIMBOX_SEED"]), "migrated": True}, f)
""")
spec = root / "expense.simspec"
spec.write_text("""version = 1
[[invariants]]
kind = "sqlite_rows_preserved"
path = "expenses.sqlite"
table = "expenses"

[[invariants]]
kind = "sqlite_query_assert"
path = "expenses.sqlite"
query = "SELECT count(*) FROM expenses WHERE id=42 AND state='pending'"
op = "=="
expected = 1
""")
pin = sha(spec)
Path(str(spec)+".sha256").write_text(pin)
cmd = [sys.executable, "-I", str(upgrade)]
base = ["equiv", "--from", start, "--spec", spec, "--seed", "91", "--old", *cmd, "baseline", "--new", *cmd]
broken = cli(*base, "broken", status=1)
d = broken["first_difference"]
assert not broken["equivalent"] and not broken["receipt"]["passed"]
assert d["kind"] == "missing_row" and d["key"] == {"id": 42} and d["table"] == "expenses", d
assert d["expected"]["state"] == "pending" and d["expected"]["cents"] == 123
assert sha(db) == original and not (start / "settings.json").exists()
fixed = cli(*base, "fixed")
receipt = fixed["receipt"]
assert fixed["equivalent"] and receipt["passed"] and receipt["seeds_checked"] == [91]
assert receipt["spec_sha256"] == pin and receipt["first_difference"] is None
assert receipt["candidate_sha256"] != broken["candidate_sha256"]
assert len(receipt["world_sha256"]) == 64

history = []
for mode in ("fixed", "broken"):
    dest = root / mode
    shutil.copytree(start, dest)
    subprocess.run([*cmd, mode], cwd=dest, env=dict(os.environ, SIMBOX_SEED="91"), check=True, timeout=10)
    result = cli("verify", "--world", dest, "--before", start, "--spec", spec, status=int(mode=="broken"))
    assert result["passed"] == (mode=="fixed") and result["spec_sha256"] == pin
    if mode=="broken":
        assert result["first_difference"]["key"] == {"id":42}
    history.append(dict(revision=mode, world=mode, artifact_sha256=result["world_sha256"]))
Path("history.json").write_text(json.dumps(dict(checkpoint="before", checkpoint_sha256=receipt["checkpoint_sha256"],
                                             spec_sha256=pin, revisions=history)))
boundary = cli("bisect", "--spec", spec, "--history", "history.json")
assert boundary["verdict"] == "Exact" and boundary["first_bad"]["revision"] == "broken"
spec.write_text(spec.read_text().replace("expected = 1", "expected = 0"))
assert "mismatch" in cli("verify", "--world", "broken", "--spec", spec, status=2)["error"]
spec.write_text(spec.read_text().replace("expected = 0", "expected = 1"))

replay = root / "replay.py"
replay.write_text("""
import json, sqlite3, sys
steps = json.load(sys.stdin)
with sqlite3.connect("pending.db") as c:
    c.execute("CREATE TABLE expenses(id INTEGER PRIMARY KEY, pending INTEGER)")
    offline = False
    for step in steps:
        if step == "offline":
            offline = True
        elif step == "enqueue":
            c.execute("INSERT INTO expenses VALUES(42, ?)", (offline,))
        elif step == "upgrade":
            cur = c.execute("DELETE FROM expenses WHERE pending=1")
            if cur.rowcount:
                print(json.dumps({"failure_id": "expenses:42:missing"}))
                sys.exit(1)
""")
steps = ["open", "refresh", "read", "offline", "scroll", "enqueue", "sleep", "tick", "back", "upgrade", "save", "close"]
Path("trace.json").write_text(json.dumps(steps))
small = cli("shrink", "--trace", "trace.json", "--retries", "2", "--cmd", sys.executable, "-I", replay)
assert small["failure_id"] == "expenses:42:missing" and small["trace"] == ["offline","enqueue","upgrade"], small
assert small["original_steps"] == 12 and small["passes"] + small["failures"] == 2 * small["probes"]

def request(method, **params):
    return dict(jsonrpc="2.0", method=method, params=params)

requests = [
    dict(request("initialize", protocolVersion="2025-06-18", capabilities={}, clientInfo={"name":"test","version":"1"}), id=0),
    request("notifications/initialized"),
    dict(request("tools/list"), id=1),
    dict(request("tools/call", name="simbox_diff", arguments={"world_a":"fixed","world_b":"broken"}), id="d"),
    dict(request("tools/call", name="simbox_verify", arguments={"spec":str(spec),"before":"before","world":"fixed"}), id=3),
    dict(request("tools/call", name="simbox_equiv", arguments={"from":"before","old":[*cmd,"baseline"],"new":[*cmd,"broken"],"seed":91}), id=4),
    dict(request("tools/call", name="simbox_bisect", arguments={"spec":str(spec),"history":"history.json"}), id=5),
    dict(request("tools/call", name="simbox_discover"), id=6),
    dict(request("tools/call", name="simbox_shrink", arguments={"trace":"trace.json","cmd":[sys.executable,"-I",str(replay)]}), id=7),
]
wire = "".join(json.dumps(r)+"\n" for r in requests)
rpc = subprocess.run([binary,"mcp"],input=wire,text=True,capture_output=True,check=True,timeout=60)
answers = [json.loads(s) for s in rpc.stdout.splitlines()]
assert [r["id"] for r in answers] == [0,1,"d",3,4,5,6,7], answers
assert answers[0]["result"]["protocolVersion"] == "2025-06-18"
assert len(answers[1]["result"]["tools"]) >= 6
results = [r["result"]["structuredContent"] for r in answers[2:]]
assert results[0]["first_difference"] == d and results[1]["passed"] and results[2]["first_difference"] == d
assert results[3]["verdict"] == "Exact" and "simbox_verify" in results[4]["tools"]
assert results[5]["trace"] == small["trace"]
starter = cli("init-spec")
assert cli("verify", "--world", starter["world"], "--spec", starter["spec"])["passed"]
assert not cli("init-spec", status=2)["ok"]
print("SQLite migration caught pending expense 42, fixed receipt verified, 12 → 3 steps, all six MCP tools passed")
os.chdir("/")
tmp.cleanup()
PY
