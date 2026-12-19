//! Native command line entry point during the Python migration.

/// Printed by the native binary and checked by the release smoke tests.
pub const VERSION: &str = concat!("simbox ", env!("CARGO_PKG_VERSION"));
