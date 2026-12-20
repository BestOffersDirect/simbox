#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod cassette;
pub mod clock;
pub mod cow;
pub mod crash;
pub mod fault_proxy;
mod faults;
mod manifest;
mod open_files;
pub mod world;

pub use clock::VirtualClock;
pub use crash::{CrashPlan, CrashPrefix};
pub use fault_proxy::{Cassette, Event, Fault, FaultControl, FaultProxy, Fired, TimelineEvent};
pub use world::{WorldFork, WorldSnapshot, WorldStore};

fn invalid(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}
