# Compare Simbox state fixtures

Use `--require-identical` in CI when a candidate fixture must match a baseline. The command ignores fixture names, state IDs and timestamps.

```console
$ simbox state diff baseline.simstate candidate.simstate --require-identical --json
{"ok":true,"diff":{"identical":true}}
$ echo $?
0
```

A verified content mismatch keeps the complete `diff` object in the JSON response and exits with status `1`. A corrupt or unreadable archive exits with status `1` and returns a structured `FabricError` without a `diff` object.
