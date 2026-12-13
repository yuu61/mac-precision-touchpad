//! The I/O runtime the drivers share: how reads move through a driver, where [`crate::hid`] is the
//! wire format only.
//!
//! - [`read_tracker`]: the lower reads a driver has in flight, and the epoch that makes a read issued
//!   before a suspend stale.
//! - [`delivery`]: the order in which upper reads complete.
//! - [`pipeline`]: the read pipeline built from the two, and the framework calls it makes.
//! - [`requests`]: the framework calls that write a request's output.
//! - [`scan_time`]: the per-session Scan Time clock.
//! - [`failure_run`]: a count of failures in a row.
//!
//! Like [`crate::hid`], everything here is `no_std`, has no WDK dependency and is host-testable.

pub mod delivery;
pub mod failure_run;
pub mod pipeline;
pub mod read_tracker;
pub mod requests;
pub mod scan_time;
