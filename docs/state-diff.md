# Compare saved app data in CI

Use `simbox state diff --require-identical` to check that two builds start with
the same saved app data. Simbox ignores fixture names, state IDs and timestamps.
Without the flag, a successful comparison exits with status 0 even when data differs.

## Try a missing expense

Run this example in Bash with Simbox 0.1.6 installed. It creates disposable
fixtures under your Simbox data directory and needs no simulator.

```bash
(
  set -eu
  root="${SIMBOX_HOME:-$HOME/.local/share/simbox}"
  mkdir -p "$root"
  work=$(mktemp -d "$root/diff-demo.XXXXXXXX")
  cd "$work"
  mkdir -p seed/Documents
  printf 'coffee\nlunch\n' > seed/Documents/expenses
  simbox state pack baseline.simstate --name baseline --bundle-id org.example.expenses --files-dir seed
  simbox state pack copy.simstate --name copy --bundle-id org.example.expenses --files-dir seed
  simbox state diff baseline.simstate copy.simstate --require-identical

  printf 'coffee\n' > seed/Documents/expenses
  simbox state pack candidate.simstate --name candidate --bundle-id org.example.expenses --files-dir seed
  printf 'Fixtures saved in %s\n' "$work"
  simbox state diff baseline.simstate candidate.simstate --require-identical --json
)
```

The first comparison succeeds. The last command deliberately exits with status 1.
Its JSON reports `StateMismatch` and lists `files/Documents/expenses` under
`diff.modified_files`. The comparison identifies the changed file. Inspect the
application data to find which record disappeared.

## Use the result

| Result | Exit status | JSON |
| --- | --- | --- |
| Same contents | 0 | `ok` and `diff.identical` are true |
| Different contents | 1 | `type` is `StateMismatch` and `diff` contains the full comparison |
| Corrupt archive | 1 | `type` is `FabricError` and `diff` is absent |

In CI, run the final comparison against your own two archives. Check `type`
before treating a nonzero status as a difference in app data.
