//! Apple USB and Bluetooth trackpad protocols and driver logic:
//!
//! - [`wellspring`]: the Wellspring and Magic Trackpad 2 hardware formats.
//! - [`ptp`]: the 9-byte-contact PTP report descriptor and input report the USB driver and the
//!   Bluetooth HID filter share.
//! - [`usb`]: the logic of the USB driver (`AmtPtpDeviceUsbKm`).
//! - [`bluetooth`]: the logic of the Bluetooth filters (`AmtPtpHidFilter`, `AmtPtpBthFilter`).
//! - [`hid_string`]: `IOCTL_HID_GET_STRING`, which the USB driver and the Bluetooth HID filter
//!   answer the same way.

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
pub mod hid_string;
pub mod ptp;
pub mod usb;
pub mod wellspring;
