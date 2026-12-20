# simbox-verify

The public entry points are `diff::diff`, `spec::PinnedSpec::load`, `oracle::verify`, `equiv::equiv`, `shrink::ddmin`, `shrink::shrink`, `bisect::search` and `bisect::bisect`. They return typed outcomes separately from malformed inputs and infrastructure errors. The search and reduction callbacks accept in-process backends.

See the [CLI guide](../simbox-cli/README.md) for the snapshot, spec, transcript, receipt, replay and history contracts, including their trust and resource limits.
