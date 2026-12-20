//! A persistent store for snapshots and a per-client HTTP proxy with logical time.
//! No runtime or filesystem effects until a world operation is requested.
use crate::{
    Error, Result, invalid, runner,
    world::{home, outside_world},
};
use serde::Serialize;
use simbox_world::{Event, Fault, FaultProxy, Fired, TimelineEvent, VirtualClock, WorldStore};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::runtime::{Builder, Runtime};

fn store_path() -> Result<PathBuf> {
    let home = home().ok_or_else(|| invalid("set SIMBOX_HOME to store worlds"))?;
    Ok(home.join("worlds"))
}

fn open_store(root: &Path) -> Result<WorldStore> {
    WorldStore::open(root).map_err(|e| Error::World("open world store", e))
}

#[derive(Serialize)]
pub struct Snapshot {
    pub digest: String,
    pub epoch_ms: i64,
    pub entries: usize,
}

pub fn snap(world: &Path, epoch_ms: i64) -> Result<Snapshot> {
    let root = store_path()?;
    let input = world
        .canonicalize()
        .map_err(|e| Error::World("resolve snapshot source", e))?;
    outside_world(&input, &root)?;
    if !input.is_dir() {
        return Err(invalid("select a directory outside the snapshot store"));
    }
    let snapshot = open_store(&root)?
        .snap_dir(world, epoch_ms)
        .map_err(|e| Error::World("capture snapshot", e))?;
    Ok(Snapshot {
        digest: snapshot.digest,
        epoch_ms,
        entries: snapshot.manifest.entries.len(),
    })
}

#[derive(Serialize)]
pub struct Fork {
    pub path: PathBuf,
    pub parent_digest: String,
    pub epoch_ms: i64,
}

pub fn fork(digest: &str, label: &str) -> Result<Fork> {
    let handle = open_store(&store_path()?)?
        .fork_world(digest, label)
        .map_err(|e| Error::World("fork snapshot", e))?;
    Ok(Fork {
        path: handle.path().into(),
        parent_digest: handle.parent_digest,
        epoch_ms: handle.epoch_ms,
    })
}

pub struct Rule {
    pub upstream: SocketAddr,
    pub path_prefix: String,
    pub method: String,
    pub count: u32,
    pub seed: u64,
    pub epoch_ms: i64,
}

#[derive(Serialize)]
pub struct Endpoint {
    pub proxy: SocketAddr,
    pub epoch_ms: i64,
    pub seed: u64,
    pub replay: bool,
}

pub struct Session {
    runtime: Runtime,
    clock: VirtualClock,
    proxy: Option<FaultProxy>,
    seed: u64,
    replay: bool,
}

impl Session {
    pub fn arm(rule: Rule) -> Result<Self> {
        let clock = VirtualClock::new(rule.epoch_ms);
        clock.freeze();
        // Stdio and trusted child processes are synchronous. A worker keeps
        // servicing requests while the client is blocked waiting for a reply.
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let proxy = runtime.block_on(FaultProxy::http(rule.upstream, rule.seed, clock.clone()))?;
        let control = proxy.control();
        control.start_recording()?;
        control.arm(Fault::DropAfterCommit {
            method: rule.method,
            path_prefix: rule.path_prefix,
            count: rule.count,
        })?;
        Ok(Self {
            runtime,
            clock,
            proxy: Some(proxy),
            seed: rule.seed,
            replay: false,
        })
    }

    fn active(&self) -> Result<&FaultProxy> {
        self.proxy
            .as_ref()
            .ok_or_else(|| invalid("no active proxy"))
    }

    pub fn endpoint(&self) -> Result<Endpoint> {
        Ok(Endpoint {
            proxy: self.active()?.local_addr(),
            epoch_ms: self.clock.now(),
            seed: self.seed,
            replay: self.replay,
        })
    }

    pub fn advance(&self, millis: u64, expected_ms: i64) -> Result<i64> {
        if self.clock.now() != expected_ms {
            return Err(invalid("stale clock value"));
        }
        if i128::from(expected_ms) + i128::from(millis) > i128::from(i64::MAX) {
            return Err(invalid("clock overflow"));
        }
        Ok(self.clock.advance(Duration::from_millis(millis)))
    }

    pub fn events(&self, cursor: u64) -> Result<Vec<TimelineEvent>> {
        let rows = self.active()?.control().events_after(cursor);
        if rows
            .first()
            .is_some_and(|e| e.cursor != cursor.saturating_add(1))
        {
            return Err(invalid("proxy history expired"));
        }
        Ok(rows)
    }

    pub fn replay(&mut self) -> Result<Endpoint> {
        let tape = self.active()?.control().cassette()?;
        if tape.is_empty() {
            return Err(invalid("no recorded exchanges"));
        }
        let replay =
            self.runtime
                .block_on(FaultProxy::replay(tape, self.seed, self.clock.clone()))?;
        self.close();
        self.proxy = Some(replay);
        self.replay = true;
        self.endpoint()
    }

    fn close(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            self.runtime.block_on(proxy.shutdown());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Serialize)]
pub struct Chaos {
    pub passed: bool,
    pub seed: u64,
    pub exit_code: i32,
    pub drops: usize,
    pub events: Vec<TimelineEvent>,
}

pub fn chaos(rule: Rule, cmd: &[String]) -> Result<Chaos> {
    let expected = rule.count;
    let session = Session::arm(rule)?;
    let proxy = session.endpoint()?.proxy;
    let exit_code = runner::run_proxy(cmd, session.seed, proxy)?;
    let events = session.events(0)?;
    let drops = events
        .iter()
        .filter(|e| e.event == Event::Fault(Fired::DropAfterCommit))
        .count();
    Ok(Chaos {
        passed: exit_code == 0 && drops == expected as usize,
        seed: session.seed,
        exit_code,
        drops,
        events,
    })
}
