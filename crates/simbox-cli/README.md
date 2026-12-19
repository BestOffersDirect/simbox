# Simbox verification

Run the CLI on Linux or macOS. The default build provides `simbox-v2` and `simbox` with identical native commands. SQLite is bundled. No simulator, Python interpreter or daemon is needed to compare local snapshots.

```sh
cargo install --path crates/simbox-cli --bin simbox-v2
simbox-v2 init-spec
simbox-v2 verify --spec example.simspec --world example.simspec.world --json
```

The starter writes a spec, a digest sidecar and a sample world. It refuses to replace existing paths. Edit `settings.json` in the sample world and rerun verification to see a failing JSON Pointer.

Use `--json` for compact stdout. Human summaries go to stderr. Exit 0 means success, 1 means a semantic failure or uncertain bisect boundary, and 2 means invalid input or an execution error. The MCP server reserves stdout for JSON-RPC.

## Compare a rewrite

```sh
simbox-v2 diff before after --json
simbox-v2 equiv --from before --seed 91 --spec expense.simspec \
  --old python3 "$PWD/legacy.py" --new python3 "$PWD/rewrite.py" --json
simbox-v2 verify --before before --world after --spec expense.simspec --json
```

Each program gets an independent copy of the same starting directory as its working directory and `SIMBOX_WORLD`. Both get the same decimal `SIMBOX_SEED`. Put deterministic inputs in the starting world and have the programs honor the seed. Use absolute script paths for files outside the world. The CLI passes literal arguments without shell expansion. Repeat a flag with `=` for child options that coincide with Simbox options, e.g. `--old=program --old=--json`. A nonzero baseline exit invalidates the comparison. A nonzero candidate exit produces a difference. A comparison with a spec also checks the candidate against the original input.

**Run only trusted commands and connect only trusted local MCP clients.** Scratch copies isolate files in the working directory. Commands retain the caller's host, network and environment access. No OS sandbox or virtual clock is implied. Use quiescent worlds outside the scratch directory at `$SIMBOX_HOME/verify` (default `~/.local/share/simbox/verify`). Results can include actual row and field values. Keep private data out of shared logs.

The differ walks paths in lexical order. It compares SQLite tables, column definitions, key order, index metadata, foreign keys and rows by declared primary key or rowid. A NULL primary key fails closed. It reads committed WAL state in a private copy. It does not prove equivalence of arbitrary trigger, view or SQL expression definitions. JSON, TOML, XML preferences and XML or binary plists compare by typed fields. Ordered arrays retain their order. Other files compare by SHA-256. Symlinks and special files are rejected.

For HTTP, use `http.json`, `wire.jsonl`, `transcript.ndjson` or a prefixed name like `api.http.jsonl`. JSON holds an array. JSONL and NDJSON hold one record per line.

```json
{"method":"POST","path":"/refunds","status":201,"body":{"op_id":"r42","amount":10},"idempotency_key":"r42","committed":true}
```

Read-only verbs are ignored. Mutations retain order. Set `committed` explicitly to distinguish an acknowledged retry from a second commit or a lost response. Otherwise 2xx counts as committed. Operation identity uses method, path and the idempotency key, falling back to `body.op_id` or the semantic body.

## Pin assertions

Keep the expected lowercase SHA-256 of the exact spec bytes in protected CI configuration and pass `--spec-sha256 "$TRUSTED_SHA256"`. The local fallback reads the digest from `FILE.simspec.sha256`. Protect that file separately when relying on it. Anyone able to change both spec and trusted digest can replace the policy.

```toml
version = 1

[[invariants]]
kind = "sqlite_rows_preserved"
path = "expenses.sqlite"
table = "expenses"
ids_only = false

[[invariants]]
kind = "sqlite_row_count"
path = "expenses.sqlite"
table = "expenses"
op = ">="
expected = 1

[[invariants]]
kind = "sqlite_query_assert"
path = "expenses.sqlite"
query = "SELECT count(*) FROM refunds WHERE op_id = 'refund-42'"
op = "<="
expected = 1

[[invariants]]
kind = "json_field_equals"
path = "settings.json"
pointer = "/sync/enabled"
expected = true

[[invariants]]
kind = "prefs_preserved"
path = "prefs.plist"

[[invariants]]
kind = "http_at_most_once"
path = "wire.jsonl"
method = "POST"
endpoint = "/refunds"

[[invariants]]
kind = "world_converged"
backend = "backend.json"
participants = ["phone.json", "tablet.json"]
```

Preservation uses `--before` or the initial `--from` world. New rows, columns and preference keys are allowed. Set `ids_only = true` to allow edits to non-key fields. Queries must be single, read-only scalar statements. Numeric comparisons accept `==`, `!=`, `<`, `>`, `<=` and `>=`. Equality is the default. Verification stops at the first failed invariant.

Snapshot receipts use the observed world digest for `candidate_sha256` and have no executed seeds. Command receipts bind argv, the executable and regular-file arguments, and list the actual seed. A world digest covers the ordered directory and file paths and raw file hashes. Semantically equivalent outputs can have different byte digests. Receipts identify inputs and outcomes without claiming a signature, full dependency closure or hardware attestation.

## Shrink and bisect

```sh
simbox-v2 shrink --trace trace.json --retries 2 --cmd python3 "$PWD/replay.py" --json
simbox-v2 bisect --history history.json --spec expense.simspec --json
```

Interleave actions and faults in a single JSON array. Each replay gets a fresh scratch directory, the reduced array on stdin and its path in `SIMBOX_TRACE`. Exit 0 for pass, 1 with a JSON object containing a nonempty string `failure_id` for failure, or another code for infrastructure errors. Native diff, verify and equiv failures include a SHA-256 over the semantic witness. Every trial of an accepted reduction must reproduce the same ID. The result is 1-minimal under that predicate. Removing any single remaining step failed to reproduce it consistently.

A history is a JSON object with `checkpoint` (directory), `checkpoint_sha256`, `spec_sha256` and an ordered `revisions` array. Each entry has `revision`, `artifact_sha256` and optional `world` (output directory). Use `world_sha256` from verification as the artifact digest. Relative paths resolve beside the history. Bisect assumes a monotone good-to-bad transition and rechecks both boundary probes. An unavailable intermediate world, represented by an omitted field, can yield `Range`. Inconsistent endpoints yield `Inconclusive`. Only adjacent, reproduced boundaries yield `Exact`. Digest mismatches are errors.

## Agents and limits

Launch `simbox-v2 mcp` over stdio. Send newline-delimited JSON-RPC 2.0 messages. Use `initialize`, `notifications/initialized`, `tools/list` and `tools/call`. The server exposes `simbox_discover`, `simbox_diff`, `simbox_verify`, `simbox_equiv`, `simbox_shrink` and `simbox_bisect`. Arguments use snake_case names and command arrays. Inspect `structuredContent` for semantic outcomes and `isError` for execution errors.

Limits include 1 MiB per MCP request, 16 MiB per structured file or SQLite value, 1 GiB per file, 4 GiB and 250,000 entries per world, 30 seconds per command, 64 KiB replay stdout and 1,024 trace events. The shrinker allows 1–10 trials per probe, with a 10,000-probe budget and a five-minute cutoff for starting new trials.

Run `tests/release-e2e.sh /absolute/path/to/simbox` from this crate to exercise migration, a real HTTP retry after a lost acknowledgement, shrink, verification, bisect and MCP against an installed binary. This test needs Python 3 with the standard SQLite module. Mixed wheels use `--no-default-features --features python-compat` to preserve legacy commands through the wheel's virtual environment.
