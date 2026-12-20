# Replay a duplicate expense and check the fix

A traveler queues a USD 12.99 purchase offline. The client migrates its
SQLite database, reconnects and sends the purchase. The server commits
the charge, then the connection closes before the reply arrives. When
the client retries, the buggy server charges another USD 12.99.

From the repository root, use Python 3.12+ with SQLite and a trusted
[Simbox native CLI](../../crates/simbox-cli/README.md) or mixed wheel.

```sh
python3 -E -s -B examples/offline-expense/demo.py "$(command -v simbox)"
```

You can also pass the absolute path to a standalone release binary or
`simbox-v2`. The Python-only 0.1.x CLI lacks the native commands.

The demo exits 0 when it reproduces the bug **and** verifies the fix. It
prints a JSON report and keeps the worlds in a new private directory under
`SIMBOX_HOME` (default `~/.local/share/simbox`). The report's `directory`
field gives the path. Each run starts from scratch.

| Report field | Expected observation |
| --- | --- |
| `buggy.first_difference` | An extra row in `charges` with `seq = 2` and `cents = 1299` |
| `buggy.receipt.first_difference` | A second committed POST for `travel-42` at transcript index 1 |
| `reduction.trace` | Five events, down from eight, with the same HTTP failure ID |
| `boundary` | An exact transition from `baseline` to `buggy` |
| `fixed.equivalent` and `verification.fixed.passed` | Both true |

## Follow the retry

[The app](expense.py) starts with expense 42 in the version 1 outbox.
Migration adds a category, a receipt table and a charge ledger in one
transaction. The client keeps the outbox entry until it sees a response.

- The baseline consults the ledger before each charge.
- The rewrite inserts the operation key into a unique receipt table. On
  retry the insert affects zero rows. The buggy version charges anyway.
- The fix charges only when the insert wins. Both writes share one
  transaction. A retry receives HTTP 200 and clears the outbox.

The [original schedule](../../specs/offline-expense/trace.json) adds
redundant sync attempts. The [reduced schedule](../../specs/offline-expense/minimal.json)
retains migration, reconnection, the lost reply, upload and retry. Inspect
`before/`, `baseline/`, `buggy/` and `fixed/` in the replay directory to
compare the resulting databases and observations. The demo also saves
`minimal.json` and the digest-pinned `history.json` used by `bisect`.

## Run the contract tests

```sh
python3 -E -s -B examples/offline-expense/check.py "$(command -v simbox)"
```

The tests use disposable worlds. They check each event's necessity, the
committed charge before retry, malformed traces and evidence, and a stale
MCP clock update. The example needs no device, account or external service.
It uses real HTTP over a private socket pair. The MCP test separately opens
a loopback proxy without sending traffic upstream.

See the [comparison policy](../../docs/v2/COMPARISON_POLICY.md) for the
meaning of each check, what can vary and how to reproduce a fresh install.
