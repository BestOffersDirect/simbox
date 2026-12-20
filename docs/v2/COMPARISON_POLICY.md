# Offline expense comparison policy

Run the [expense example](../../examples/offline-expense/README.md) to
compare two implementations of a retry after a lost response. The
[version 1 spec](../../specs/offline-expense/expense.simspec) describes
one known purchase and one two-request schedule. The invariant order
determines which violation appears first.

## What counts as a match

`diff` compares two observed worlds. `equiv` runs the reference and candidate
from separate copies of one checkpoint with seed 0, compares their outputs
and checks the candidate against the spec. `verify` applies the spec to an
existing world with the original checkpoint supplied as `--before`.

| Evidence | What the spec requires | How the full comparison behaves |
| --- | --- | --- |
| SQLite | Preserve the original expense fields by primary key. Require the travel category, a matching USD 1299-cent charge, a receipt for `travel-42` and an empty outbox. Exactly one charge may remain, even if a refund would restore the balance. | Compare typed rows, table and column metadata, keys, indexes, foreign keys and `user_version`. The baseline migrates from 1 to 2. Repacking pages with `VACUUM` is harmless. |
| JSON | The client acknowledges exactly `["travel-42"]`, reports integer `total_cents = 1299` and agrees with the server. | Whitespace and object member order can vary. Array order, missing fields and types matter. `1299.0` differs from `1299`. Duplicate object keys are invalid. |
| Plist | Preserve each existing preference and its type, including the boolean `sync`. | XML and binary encodings can agree. Adding a key passes preservation and shows up in `diff`. |
| HTTP | Allow at most one commit for the POST to `/expenses` with this operation key. Also require the complete ordered two-record JSON transcript, including the client acknowledgement flags. | Compare ordered mutations by method, path, key, body, status and commit evidence. The HTTP comparison ignores read-only requests and extra fields such as `acknowledged`. The exact JSON rule covers those differences. |

The first POST records the server's 201 result with `committed = true`
and `acknowledged = false`. The second uses the same key and payload and
must return 200 with `committed = false` and `acknowledged = true`. A
successful status alone cannot distinguish a new charge from a retry.
An empty transcript satisfies at-most-once but fails the exact JSON rule.

## Reading a failure

The buggy rewrite has two witnesses. The first world difference is an
extra SQLite row. The first failed invariant is `http_duplicate`. The
[demo](../../examples/offline-expense/demo.py) uses the latter's
`receipt.failure_id` for `shrink`. The ID binds the policy digest, rule
index and witness. Each accepted reduction reproduces it twice. Removing
any one of the five remaining events loses that failure, although the
incomplete transcript can still violate a different rule.

`bisect` checks the saved, ordered baseline and buggy worlds against the
same spec and checkpoint. These are two adjacent revisions of the example.
The later fix is checked separately to keep that history monotone. A
matching world can have a different raw SHA-256 after reformatting. The
history pins the exact saved bytes, so editing them invalidates the replay.

Native exit codes are 0 for success, 1 for a mismatch or uncertain boundary,
and 2 for invalid input or execution errors. Missing required evidence
blocks acceptance. The example validates the complete trace before opening
the database. On malformed input, `expense.py` exits 2 and writes a JSON
error to stderr with `ok = false`, `type` and `error`. This keeps replay
errors separate from verification failures on stdout.

The [tests](../../examples/offline-expense/check.py) check malformed
inputs against unchanged files. In the same MCP session,
the clock advances from 10 to 15 ms. An update expecting 10 ms fails with
`stale clock value`. After malformed input, the next update expecting
15 ms succeeds and returns 16 ms.

## Fresh install on Linux or macOS

Use a checkout of the matching revision and a trusted mixed wheel for
the host. Set `WHEEL` to its absolute path after checking the release
[manifest](RELEASE_PROCESS.md). From the repository root, run the following
in a shell with Python 3.12 or later.

```sh
set -eu
work=$(mktemp -d)
python3 -m venv "$work/venv"
"$work/venv/bin/python" -I -m pip --isolated install --no-index --no-deps "$WHEEL"
SIMBOX_HOME="$work/state" "$work/venv/bin/python" -E -s -B examples/offline-expense/check.py "$work/venv/bin/simbox"
```

For a standalone release, pass the absolute executable path as the final
argument instead. The [release test](../../crates/simbox-cli/tests/release-e2e.sh)
runs from outside the checkout on Linux, Apple Silicon and Intel macOS.
It exercises the standalone executable and the upgraded wheel, then
checks the demo in a separate, clean wheel environment during packaging.

Use only trusted commands, fixtures and quiescent private directories.
The example pins the spec in code and checks its [sidecar](../../specs/offline-expense/expense.simspec.sha256).
Protect the reviewed digest independently in a deployment. Anyone who
can edit the example and its spec can replace both. The client and HTTP
handler share a local SQLite database. This schedule tests a lost reply
after commit. It provides no guarantee about concurrent writers, process
crashes, arbitrary network traffic or other schedules.
