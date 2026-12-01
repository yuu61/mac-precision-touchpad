//! Touchpad logic shared by the AmtPtp drivers, without WDK dependencies:
//!
//! - [`domain`]: contacts, contact tracking, and what the host asks the input reports to carry.
//! - [`hid`]: the Windows Precision Touchpad HID wire formats.
//! - [`io`]: the I/O runtime the drivers share: reads in flight, completion order, the read pipeline.
//! - [`spi`]: the logic of the SPI driver (`AmtPtpDeviceSpiKm`).

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

pub mod domain;
pub mod hid;
pub mod io;
pub mod spi;
