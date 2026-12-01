//! Apple USB and Bluetooth trackpad protocols and driver logic:
//!
//! - [`wellspring`]: the Wellspring and Magic Trackpad 2 hardware formats.
//! - [`usb`]: the logic of the USB driver (`AmtPtpDeviceUsbKm`).
//! - [`bluetooth`]: the logic of the Bluetooth filters (`AmtPtpHidFilter`, `AmtPtpBthFilter`).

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

pub mod bluetooth;
pub mod usb;
pub mod wellspring;
