//! The PTP report descriptor and input report with 9-byte contacts and 32-bit contact IDs, which the
//! USB driver and the Bluetooth HID filter share. The SPI shapes are in the MIT core
//! (`amtptp_core::hid`).

pub mod descriptor;
pub mod report;
