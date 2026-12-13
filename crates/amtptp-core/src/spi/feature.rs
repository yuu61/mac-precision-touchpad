//! `IOCTL_HID_GET_FEATURE` / `IOCTL_HID_SET_FEATURE` (`AmtPtpReportFeatures`, `AmtPtpSetFeatures`,
//! Hid.c:581-861): the rules all three drivers share ([`crate::hid::feature`]), applied to the SPI
//! device's reporting state.
//!
//! The request carries a `HID_XFER_PACKET` whose address is in `Irp->UserBuffer` (the HID minidriver
//! contract). The glue:
//! 1. reads the packet with `wdf_support::hid::XferPacket::read`, which makes the checks of
//!    [`check_xfer_packet`] in C order, and completes with the error if there is one;
//! 2. GET: calls [`get_feature`] and writes [`GetFeatureReply::write`] to the start of `reportBuffer`,
//!    setting Information to its length;
//!    SET: copies the first `min(reportBufferLen, 2)` bytes of `reportBuffer` into a
//!    [`SetFeaturePacket`] and calls [`crate::spi::io::set_feature`] ([`set_feature`]);
//! 3. completes with the returned status. Information is the report's length (3 or 257) for a GET that
//!    succeeds and 0 on every other path (SPI-B4: C left the GET at 0 too, and so did the port until
//!    2026-12-13).
//!
//! No slice of `reportBufferLen` bytes is built, and a NULL `reportBuffer` follows the one rule of
//! [`crate::hid::feature`] (SPI-X1).

pub use crate::hid::feature::{GetFeatureReply, SetFeaturePacket, get_feature};
pub use crate::hid::hidport::check_xfer_packet;

use crate::domain::ReportingState;
use crate::hid::feature::decode_set_feature_packet;
use crate::hid::status::{NtStatus, STATUS_SUCCESS};

/// `AmtPtpSetFeatures` after [`check_xfer_packet`] passed: decodes the packet
/// ([`decode_set_feature_packet`]: another ID fails with `STATUS_NOT_SUPPORTED`, a NULL `reportBuffer`
/// with byte 1 inside the report with `STATUS_INVALID_DEVICE_REQUEST`, a report 0x04 without byte 1
/// with `STATUS_INVALID_BUFFER_SIZE`) and applies the change to `reporting`. `reportBufferLen` is not
/// otherwise validated (C does not validate it either, SPI-B4).
///
/// Differences from C: report 0x06 is read from byte 1 with Surface = bit 0 and Button = bit 1, and a
/// report without byte 1 (`reportBufferLen < 2`) changes nothing (P3 fix of SPI-B2: C read byte 2, past
/// the 2-byte report, so the real report turned both switches off).
pub fn set_feature(reporting: &ReportingState, packet: &SetFeaturePacket) -> NtStatus {
    match decode_set_feature_packet(packet) {
        Ok(change) => {
            reporting.apply(change);
            STATUS_SUCCESS
        }
        Err(status) => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Reporting;
    use crate::hid::status::{
        STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_SUPPORTED,
    };

    fn set(
        s: &ReportingState,
        report_id: u8,
        report_buffer_len: u32,
        report: Option<&[u8]>,
    ) -> NtStatus {
        let report = report.map(|bytes| {
            let mut prefix = [0; 2];
            for (dst, src) in prefix.iter_mut().zip(bytes) {
                *dst = *src;
            }
            prefix
        });
        set_feature(
            s,
            &SetFeaturePacket {
                report_id,
                report_buffer_len,
                report,
            },
        )
    }

    #[test]
    fn null_report_buffer_paths() {
        // P2: C would dereference NULL here.
        let s = ReportingState::new();
        assert_eq!(set(&s, 4, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set(&s, 6, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set(&s, 9, 2, None), STATUS_NOT_SUPPORTED);
        // Nothing inside reportBufferLen is read.
        assert_eq!(set(&s, 6, 1, None), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::POWER_ON);
        assert_eq!(set(&s, 4, 0, None), STATUS_INVALID_BUFFER_SIZE);
        assert!(s.input_on());
    }

    #[test]
    fn selective_reporting_reads_byte_one() {
        let s = ReportingState::new();
        for byte in 0..4_u8 {
            assert_eq!(set(&s, 6, 2, Some(&[6, byte])), STATUS_SUCCESS);
            assert_eq!(
                s.switches(),
                Reporting {
                    surface: byte & 1 != 0,
                    button: byte & 2 != 0,
                }
            );
        }
        // A byte the glue did not copy reads as 0.
        assert_eq!(set(&s, 6, 2, Some(&[6])), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::OFF);
        s.reset();
        assert_eq!(s.switches(), Reporting::POWER_ON);
    }

    #[test]
    fn short_mode_report_fails_and_mode_gates_reporting() {
        let s = ReportingState::new();
        assert_eq!(s.effective(), Reporting::POWER_ON);
        // reportBufferLen 1: byte 1 is past the report. The request fails and changes nothing.
        assert_eq!(set(&s, 4, 1, Some(&[4, 3])), STATUS_INVALID_BUFFER_SIZE);
        assert!(s.input_on());
        assert_eq!(set(&s, 4, 2, Some(&[4, 0])), STATUS_SUCCESS);
        assert!(!s.input_on());
        assert_eq!(s.effective(), Reporting::OFF);
        assert_eq!(set(&s, 4, 2, Some(&[4, 3])), STATUS_SUCCESS);
        assert!(s.input_on());
        assert_eq!(s.effective(), Reporting::POWER_ON);
    }
}
