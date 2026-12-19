//! A logical clock. No operation reads wall time.
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use hyper::header::{HeaderMap, HeaderValue};

pub const TIME_HEADER: &str = "x-simbox-virtual-time-ms";

#[derive(Clone, Debug)]
pub struct VirtualClock(Arc<Mutex<State>>);

#[derive(Debug)]
struct State {
    ms: i64,
    frozen: bool,
}

impl VirtualClock {
    pub fn new(unix_ms: i64) -> Self {
        Self(Arc::new(Mutex::new(State {
            ms: unix_ms,
            frozen: false,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn now(&self) -> i64 {
        self.state().ms
    }

    /// Stop logical ticks. Explicit advances and sets still take effect.
    pub fn freeze(&self) {
        self.state().frozen = true;
    }

    pub fn resume(&self) {
        self.state().frozen = false;
    }

    pub fn set(&self, unix_ms: i64) {
        self.state().ms = unix_ms;
    }

    /// Sub-millisecond fractions are discarded and overflow saturates.
    pub fn advance(&self, duration: Duration) -> i64 {
        let mut state = self.state();
        state.ms =
            (i128::from(state.ms) + duration.as_millis() as i128).min(i128::from(i64::MAX)) as i64;
        state.ms
    }

    /// Advance one logical millisecond unless frozen.
    pub fn tick(&self) -> i64 {
        let mut state = self.state();
        if !state.frozen {
            state.ms = state.ms.saturating_add(1);
        }
        state.ms
    }

    pub fn inject(&self, headers: &mut HeaderMap) {
        headers.insert(TIME_HEADER, HeaderValue::from(self.now()));
    }
}

#[test]
fn shared_logical_time() {
    let clock = VirtualClock::new(-1);
    let peer = clock.clone();
    assert_eq!(clock.tick(), 0);
    peer.freeze();
    assert_eq!(clock.tick(), 0);
    peer.advance(Duration::from_secs(30 * 86400));
    let mut headers = HeaderMap::new();
    clock.inject(&mut headers);
    assert_eq!(headers[TIME_HEADER], "2592000000");
    peer.resume();
    peer.set(i64::MAX - 1);
    assert_eq!(clock.tick(), i64::MAX);
    assert_eq!(clock.advance(Duration::MAX), i64::MAX);
}
