//! Windows Precision Touchpad (PTP) HID building blocks shared by the three AmtPtp drivers that
//! present a touchpad to HIDCLASS (`AmtPtpDeviceUsbKm`, `AmtPtpDeviceSpiKm`, `AmtPtpHidFilter`;
//! `AmtPtpBthFilter` below `HidBth` uses none of them).
//!
//! Everything here is hardware-independent and `no_std`. It has no WDK dependency and is host-testable:
//!
//! - [`common`]: report IDs, PTP constants and usages from `HidCommon.h` / `Hid.h`.
//! - [`item`]: HID short-item prefix bytes from `HidCommon.h`.
//! - [`ioctl`]: `CTL_CODE` as a `const fn` and every HID IOCTL code the drivers handle or send.
//! - [`descriptor`]: `const fn` report-descriptor builders for the touchpad drivers.
//! - [`hidport`]: `HID_DESCRIPTOR` (9 bytes) and `HID_DEVICE_ATTRIBUTES` (32 bytes) byte codecs.
//! - [`feature`]: feature reports: device caps 0x07, HQA 0x08, input mode 0x04, selective reporting 0x06,
//!   and the `GET_FEATURE`/`SET_FEATURE` rules the drivers share.
//! - [`input`]: input report 0x05 with SPI 5-byte contacts (30 bytes). The 50-byte report with 9-byte
//!   contacts is `amtptp_usb_bt::ptp::report`.
//! - [`bytes`]: the `const fn` byte writers and readers the encoders use.
//! - [`status`]: the `NTSTATUS` values the drivers return, and the request completion values.
//!
//! The I/O runtime the drivers share (reads in flight, completion order, the read pipeline) is in
//! [`crate::io`].
//!
//! All wire formats are encoded and decoded explicitly as little-endian bytes. There are no packed or
//! bitfield structs and no `unsafe`.
//!
//! # Example
//!
//! A driver crate owns its per-family axis values and builds its descriptors at compile time:
//!
//! ```
//! use amtptp_core::hid::descriptor::{
//!     Axes, REPORT_DESCRIPTOR_SPI_LEN, TlcUsage, report_descriptor_spi,
//! };
//! use amtptp_core::hid::hidport::HID_DESCRIPTOR_SPI;
//!
//! const SERIES_1: Axes = Axes {
//!     x_logical_max: 10666,
//!     x_physical_max: 1118,
//!     y_physical_max: 711,
//!     y_logical_max: 6217,
//! };
//! pub static REPORT_DESCRIPTOR: [u8; REPORT_DESCRIPTOR_SPI_LEN] =
//!     report_descriptor_spi(TlcUsage::TouchPad, SERIES_1);
//!
//! assert_eq!(REPORT_DESCRIPTOR.len(), 496);
//! assert_eq!(HID_DESCRIPTOR_SPI, [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xf0, 0x01]);
//! ```

pub mod bytes;
pub mod common;
pub mod descriptor;
pub mod feature;
pub mod hidport;
pub mod input;
pub mod ioctl;
pub mod item;
pub mod status;

/// The caller's buffer is shorter than the report or structure that has to be written into (or read
/// from) it.
///
/// Each core crate maps this to the NTSTATUS its C driver returned on that path. For a feature report
/// that is usually `STATUS_INVALID_BUFFER_SIZE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferTooSmall;
