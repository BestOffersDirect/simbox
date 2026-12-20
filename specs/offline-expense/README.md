# Recover an offline expense after a lost reply

A traveler queues a USD 12.99 purchase while offline. The app migrates its
SQLite database, reconnects and posts the queued operation. The server commits
the charge and closes the connection without sending a response. The app
retains the queue entry and retries with the same key, `travel-42`.

Use Python 3.12 or later with its standard SQLite module and a trusted native
Simbox executable with `equiv`, `verify`, `diff`, `shrink`, `bisect` and
`mcp`. From the repository root, run the complete example and contract tests.

```bash
python3 -B specs/offline-expense/check.py "$(command -v simbox-v2)"
```

Pass the path to the installed `simbox` binary instead if that is the name of
the native executable. The tests use fresh temporary directories, including
a private `SIMBOX_HOME`. They exercise the installed program over argv and
stdio. The expected result is a passing suite that detects the buggy rewrite
and accepts its fix.

## Inspect the two outcomes

The following Bash example keeps the worlds under a fresh temporary directory
so you can inspect the SQL rows, JSON observations and plist after verification.

```bash
set -eu
cli="$(command -v simbox-v2)"
example="$PWD/specs/offline-expense"
app="$example/expense.py"
spec="$example/expense.simspec"
work="$(mktemp -d)"
export SIMBOX_HOME="$work/home"
python3 -I "$app" init "$work/before"
for mode in buggy fixed; do
  cp -R "$work/before" "$work/$mode"
  (cd "$work/$mode" && python3 -I "$app" "$mode" "$example/minimal.json")
  result=0
  "$cli" verify --before "$work/before" --world "$work/$mode" --spec "$spec" --json || result=$?
  if [ "$mode" = buggy ]; then test "$result" = 1; else test "$result" = 0; fi
done
"$cli" shrink --trace "$example/trace.json" --retries 2 \
  --cmd "$(command -v python3)" -I "$app" replay "$cli" --json
echo "$work"
```

The [pinned policy](expense.simspec) uses the native verifier's TOML format.
For release use, independently protect the reviewed [SHA-256](expense.simspec.sha256)
and pass it through `--spec-sha256`. An adjacent editable digest detects accidental
changes only. Use trusted fixture files, programs and private quiescent worlds.
Commands run with the caller's privileges.

## What the checks establish

- **Replay** starts from schema version 1 with expense 42 still queued.
  [The eight actions](trace.json) include redundant sync attempts. The
  [five-event reduction](minimal.json) keeps migration, reconnection, the
  lost-reply fault, the upload and its retry. The explicit trace determines
  the schedule. The command seed is zero. The client observes an actual HTTP
  disconnect on a private socket pair. The MCP clock test separately opens
  a loopback proxy and sends no upstream traffic.
- **The baseline** looks up the existing charge. The rewrite claims a unique
  receipt key in the transaction that inserts a charge. The buggy version
  ignores the rejected duplicate claim. The fixed version inserts only when
  it won the claim. The tests reopen the database before retry to establish
  that one charge and the pending queue entry coexist.
- **Comparison** identifies the extra row in `charges` with sequence number
  2. The policy independently reports `http_duplicate` on the second POST.
  The reducer replays each trial twice and preserves the native verification
  failure ID. Removing another event can produce a different failure. The
  two-entry bisect history orders the passing and failing snapshots to check
  the transition to a regression.
- **Errors** are separate from semantic mismatches. Native status 0 means a
  pass, 1 means a mismatch and 2 means an input or execution error. A missing
  required file blocks acceptance. Invalid SQLite, duplicate JSON keys,
  malformed plist, invalid HTTP status and a changed policy are errors. A
  stale MCP clock update must fail and leave the clock at its previous value.

## Comparison policy

| Observation | Required by verification | Accepted variation and limits |
| --- | --- | --- |
| SQLite | Preserve original expense fields by primary key, migrate the category, record one matching USD charge and its receipt, and drain the queue. | File layout can change. An extra charge and compensating refund still fail even with the same total. |
| JSON | Client and server agree on acknowledged operations and an integer total in cents. | Object member order and whitespace are immaterial. Types and array order matter. |
| Preferences | Keep existing typed keys and values. | Binary and XML plists can agree. A new key passes preservation but appears in the full diff. |
| HTTP | The exact two ordered POST records bind method, path, payload, key, status, commit and acknowledgment. | The first 201 describes the committed server result. The retry returns 200 without a second commit. The explicit JSON assertion catches a missing or reordered exchange even if at-most-once holds. |

The fixture exercises one cooperating client and server on one machine. It
does not establish crash durability, behavior under concurrent writers,
network isolation of arbitrary commands, or correctness for other schedules.
