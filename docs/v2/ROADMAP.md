# Simbox v2 roadmap

**One milestone in flight.** Small reviewed PRs go directly to `main`. Every merge builds a [Nightly](RELEASE_PROCESS.md). Promote the first qualifying commit immediately. A failed gate keeps the team on that milestone. There is no long-lived testing branch.

## v0.2.0 · First usable release

The workspace and release pipeline are the first integration slice. **No stub release.** Land the following in dependency order, with a separate reviewer for each pushed, CI-green commit.

1. **Foundation.** Compile the four crates, exercise Turmoil, build Linux and both macOS artifacts and retain Python 0.1.7 compatibility. Verify the rolling prerelease.
2. **Kernel.** Replace the kernel skeleton with typed lifecycle transitions, executable Quint models, Kani harnesses and tests for invalid histories. Record model assumptions and bounds.
3. **World.** Integrate portable snapshots, isolated writable forks, a controllable clock, bounded loopback fault injection and SQLite crash prefixes. Prove parent isolation and fallback behavior on real files.
4. **Verification and interfaces.** Integrate semantic comparison, replay, shrinking, all seven verbs and MCP. Test the installed binary and mixed wheel. Keep legacy Python command dispatch working, including the existing `verify` command.
5. **Release candidate.** Align Python and Cargo versions, update the source fallback and changelog, and collect evidence against the resulting main SHA.

**Nightly gate.** On Ubuntu and macOS, use a real SQLite client and HTTP service. Snapshot before upload, fork a control and a retrying candidate, apply `drop_after_commit`, and observe that the server committed before the reply disappeared. Show that `equiv` detects duplicate spending in a deliberately faulty implementation. Minimize the trace with `shrink`, replay and `verify` the violation. Locate the first failing revision with `bisect`. Run a fixed implementation as a passing control. Save the seed and redacted counterexample. Exercise MCP and the CLI against the same world. Install 0.1.7, upgrade in place, run native and legacy commands, then reinstall 0.1.7 and repeat the legacy checks.

**Production gate.** Require the complete Nightly above, bounded kernel checks, independent review and a tested rollback. Promote the same binaries and mixed wheels. Verify public GitHub and PyPI digests and both GHCR architectures. Keep mobile driver work closed until 0.2.0 is live.

## Subsequent milestones

These releases harden and extend the working 0.2.0 path. The Nightly and Production gates above continue to apply.

| Version | Scope | Additional Nightly gate | Additional Production gate |
| --- | --- | --- | --- |
| 0.2.1 | Portable `snap`, `fork`, `chaos` | Force full-copy fallback, interrupt staging and exercise concurrent writers, exhausted disk and proxy limits | Publish APFS and reflink-capable Linux measurements plus copy-only evidence. Confirm no partial world or parent mutation after recovery. |
| 0.2.2 | `diff`, `equiv`, `verify`, `bisect` and MCP for a real offline-expense app | Replay the app's offline queue and schema migration. Compare SQLite, JSON, plist and HTTP observations. Include malformed input and a stale MCP request. | Ship the runnable expense example, minimized failing trace, passing fix and documented comparison policy. Reproduce from a fresh install on both OS families. |
| 0.3.0 | Android, Linux `x86sim` iOS and `mac-native` world drivers | Check missing-tool fallback, provenance refusal and host-specific capture, restore and teardown | Collect live evidence on each advertised driver, including identity-safe cleanup. Re-run Tier 0 without accelerators and document limits. |
| 0.4.0 | Multi-participant worlds, Verus/Anneal kernel proof work and QEMU `icount`/`rr` time travel | Crash one participant during a coordinated snapshot, replay a recorded VM run and check deductive proof obligations | Publish proof scope, assumptions, tool versions and replayable divergence. Confirm unsupported hardware and uncontrolled effects produce explicit limits. |

A skipped hardware test cannot qualify a driver. A bounded check cannot justify an unbounded claim. Track the released capabilities separately in the [capability matrix](../PARITY.md).
