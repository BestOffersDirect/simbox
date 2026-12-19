#![deny(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod mcp;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use simbox_verify::{
    Error, Result, bisect, diff, equiv, oracle, read_json, shrink,
    spec::{self, PinnedSpec},
};
use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    version,
    about = "Compare local worlds and verify pinned invariants",
    after_help = "Exit 0 for success, 1 for a difference or uncertain boundary, 2 for an error."
)]
struct Cli {
    /// Emit a single compact JSON result to stdout.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Action,
}

fn trials() -> u32 {
    1
}

#[derive(Subcommand, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    /// Find the first semantic difference between snapshots.
    Diff { world_a: PathBuf, world_b: PathBuf },
    /// Check a snapshot against a pinned TOML .simspec.
    Verify {
        #[arg(long)]
        spec: PathBuf,
        /// Trusted SHA-256 (otherwise read FILE.simspec.sha256).
        #[arg(long)]
        spec_sha256: Option<String>,
        #[arg(long)]
        world: PathBuf,
        /// Pre-upgrade snapshot for preservation rules.
        #[arg(long)]
        before: Option<PathBuf>,
    },
    /// Run trusted commands with identical input worlds and SIMBOX_SEED.
    Equiv {
        #[arg(long)]
        from: PathBuf,
        #[arg(long, required = true, value_name = "ARGV")]
        old: Vec<String>,
        #[arg(long, required = true, value_name = "ARGV")]
        new: Vec<String>,
        #[arg(long)]
        spec: Option<PathBuf>,
        #[arg(long, requires = "spec")]
        spec_sha256: Option<String>,
        #[arg(long, default_value_t = 0)]
        #[serde(default)]
        seed: u64,
    },
    /// Minimize a JSON action/fault array. Exit 1 with {"failure_id":"..."} to reproduce.
    Shrink {
        #[arg(long)]
        trace: PathBuf,
        #[arg(long, required = true, value_name = "ARGV")]
        cmd: Vec<String>,
        /// Trials per probe. All must reproduce the same failure.
        #[arg(long, default_value_t = 1)]
        #[serde(default = "trials")]
        retries: u32,
    },
    /// Locate the first failing revision in a pinned, ordered snapshot history.
    Bisect {
        #[arg(long)]
        history: PathBuf,
        #[arg(long)]
        spec: PathBuf,
        #[arg(long)]
        spec_sha256: Option<String>,
    },
    /// Create a starter spec, SHA-256 sidecar and example world.
    #[serde(skip)]
    InitSpec {
        #[arg(default_value = "example.simspec")]
        file: PathBuf,
    },
    /// Serve trusted local MCP clients over newline-delimited JSON-RPC.
    #[serde(skip)]
    Mcp,
}

struct Report {
    ok: bool,
    data: Value,
    summary: String,
}

impl Report {
    fn new(ok: bool, data: impl Serialize, summary: impl Into<String>) -> Result<Self> {
        Ok(Self {
            ok,
            data: serde_json::to_value(data)?,
            summary: summary.into(),
        })
    }
    fn print(&self) {
        let color = io::stderr().is_terminal() && env::var_os("NO_COLOR").is_none();
        let tag = match (self.ok, color) {
            (true, true) => "\x1b[32mPASS\x1b[0m",
            (false, true) => "\x1b[31mFAIL\x1b[0m",
            (true, false) => "PASS",
            (false, false) => "FAIL",
        };
        eprintln!("{tag}  {}", self.summary.escape_debug());
        if let Some(d) = self.data.get("first_difference").filter(|v| v.is_object()) {
            let mut parts = Vec::new();
            for k in ["path", "table", "key", "column", "pointer"] {
                if let Some(v) = d.get(k) {
                    parts.push(
                        v.as_str()
                            .map(|s| s.escape_debug().to_string())
                            .unwrap_or_else(|| v.to_string()),
                    );
                }
            }
            eprintln!(
                "  {}  {}",
                d["kind"].as_str().unwrap_or_default(),
                parts.join("  ")
            );
            for (sign, key) in [("-", "expected"), ("+", "actual")] {
                if let Some(value) = d.get(key) {
                    eprintln!("  {sign} {value}");
                }
            }
        }
    }
}

impl Action {
    fn execute(self) -> Result<Report> {
        match self {
            Self::Diff { world_a, world_b } => {
                let d = diff::diff(&world_a, &world_b)?;
                Report::new(
                    d.equivalent,
                    &d,
                    if d.equivalent {
                        "Worlds match"
                    } else {
                        "Worlds differ"
                    },
                )
            }
            Self::Verify {
                spec,
                spec_sha256,
                world,
                before,
            } => {
                let spec = PinnedSpec::load(&spec, spec_sha256.as_deref())?;
                let r = oracle::verify(&spec, &world, before.as_deref())?;
                Report::new(
                    r.passed,
                    &r,
                    format!("Spec {}  world {}", r.spec_sha256, r.world_sha256),
                )
            }
            Self::Equiv {
                from,
                old,
                new,
                spec,
                spec_sha256,
                seed,
            } => {
                if spec.is_none() && spec_sha256.is_some() {
                    return Err(Error::Invalid("spec_sha256 requires spec".into()));
                }
                let pinned = spec
                    .map(|p| PinnedSpec::load(&p, spec_sha256.as_deref()))
                    .transpose()?;
                let r = equiv::equiv(&from, &old, &new, pinned.as_ref(), seed)?;
                Report::new(
                    r.equivalent,
                    &r,
                    format!("Rewrite comparison at seed {seed}"),
                )
            }
            Self::Shrink {
                trace,
                cmd,
                retries,
            } => {
                let r = shrink::shrink(read_json(&trace)?, &cmd, retries)?;
                Report::new(
                    true,
                    &r,
                    format!(
                        "{}  {} → {} steps in {} probes, {:.1}% failures\n{}",
                        r.failure_id,
                        r.original_steps,
                        r.trace.len(),
                        r.probes,
                        100. * r.fail_rate,
                        json!(r.trace)
                    ),
                )
            }
            Self::Bisect {
                history,
                spec,
                spec_sha256,
            } => {
                let r =
                    bisect::bisect(&history, &PinnedSpec::load(&spec, spec_sha256.as_deref())?)?;
                let name = |rev: &Option<bisect::Revision>| {
                    rev.as_ref()
                        .map(|v| v.revision.clone())
                        .unwrap_or_else(|| "?".into())
                };
                Report::new(
                    r.verdict == bisect::Verdict::Exact,
                    &r,
                    format!(
                        "{:?}  {} → {} in {} probes",
                        r.verdict,
                        name(&r.last_good),
                        name(&r.first_bad),
                        r.probes
                    ),
                )
            }
            Self::InitSpec { file } => {
                let r = spec::init_spec(&file)?;
                Report::new(
                    true,
                    &r,
                    format!(
                        "Created {} and pin {}. Verify with --spec {} --world {}",
                        file.display(),
                        r.spec_sha256,
                        file.display(),
                        r.world.display()
                    ),
                )
            }
            Self::Mcp => {
                mcp::serve()?;
                Report::new(true, Value::Null, "")
            }
        }
    }
}

// Expand command groups into repeated --old=VALUE etc. before clap parses.
// Child flags remain literal argv, without invoking a shell or splitting strings.
fn argv(args: Vec<OsString>) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut iter = args.into_iter().peekable();
    while let Some(arg) = iter.next() {
        if matches!(arg.to_str(), Some("--old" | "--new" | "--cmd")) {
            let mut empty = true;
            while let Some(next) = iter.peek() {
                let option = next.to_str().and_then(|s| s.split('=').next());
                if matches!(
                    option,
                    Some(
                        "--old"
                            | "--new"
                            | "--cmd"
                            | "--json"
                            | "--from"
                            | "--seed"
                            | "--spec"
                            | "--spec-sha256"
                            | "--trace"
                            | "--retries"
                    )
                ) {
                    break;
                }
                let mut item = arg.clone();
                item.push("=");
                item.push(next);
                out.push(item);
                iter.next();
                empty = false;
            }
            if !empty {
                continue;
            }
        }
        out.push(arg);
    }
    out
}

fn error(json_output: bool, kind: &str, msg: &str) -> ExitCode {
    if json_output {
        let _ = writeln!(
            io::stdout(),
            "{}",
            json!({"ok":false,"type":kind,"error":msg})
        );
    } else {
        eprintln!("error: {msg}");
    }
    ExitCode::from(2)
}

pub fn run(name: &'static str) -> ExitCode {
    let args = env::args_os().collect::<Vec<_>>();
    let json = args.iter().any(|a| a == "--json");
    let parsed = Cli::command()
        .name(name)
        .try_get_matches_from(argv(args))
        .and_then(|m| Cli::from_arg_matches(&m));
    let cli = match parsed {
        Ok(c) => c,
        Err(e) if e.use_stderr() && json => return error(true, "usage", &e.to_string()),
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(e.exit_code() as u8);
        }
    };
    let mcp = matches!(cli.command, Action::Mcp);
    match cli.command.execute() {
        Ok(_) if mcp => ExitCode::SUCCESS,
        Ok(report) => {
            if cli.json {
                if writeln!(io::stdout(), "{}", report.data).is_err() {
                    return ExitCode::from(2);
                }
            } else {
                report.print();
            }
            ExitCode::from(u8::from(!report.ok))
        }
        Err(e) => error(cli.json && !mcp, "verification", &e.to_string()),
    }
}
