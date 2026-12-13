//! `IOCTL_HID_GET_FEATURE` / `IOCTL_HID_SET_FEATURE` (`AmtPtpReportFeatures`, `AmtPtpSetFeatures`,
//! Hid.c:581-861).
//!
//! The request carries a `HID_XFER_PACKET` whose address is in `Irp->UserBuffer` (the HID minidriver
//! contract). The glue:
//! 1. calls [`check_xfer_packet`] with `OutputBufferLength` (GET) or `InputBufferLength` (SET) and
//!    whether `UserBuffer` is non-NULL, and completes with the error if there is one;
//! 2. reads `reportId`, `reportBufferLen` and `reportBuffer` from the packet;
//! 3. GET: calls [`get_feature`], copies [`GetFeatureReply::write`] to the start of `reportBuffer` and
//!    sets Information to its length. It never builds a slice of `reportBufferLen` bytes;
//!    SET: builds a slice of `min(reportBufferLen, SET_FEATURE_READ_LEN)` bytes (or `None` for a NULL
//!    `reportBuffer`) and calls [`crate::spi::io::set_feature`] ([`set_feature`]);
//! 4. completes with the returned status. Information is the report's length (3 or 257) for a GET that
//!    succeeds and 0 on every other path (SPI-B4: C left the GET at 0 too, and so did the port until
//!    2026-12-13).

use crate::domain::ReportingState;
use crate::hid::common::{REPORTID_FUNCSWITCH, REPORTID_REPORTMODE};
use crate::hid::feature::{
    INPUT_MODE_OFFSET, SELECTIVE_REPORT_BITS_OFFSET, decode_set_feature, feature_report,
};
use crate::hid::hidport::check_xfer_length;

use crate::hid::status::{
    NtStatus, STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_SUPPORTED,
    STATUS_SUCCESS,
};

/// The checks both handlers make before looking at the packet (Hid.c:608-618, 753-763), in C order:
/// the IOCTL buffer length first (`< 16`: `STATUS_BUFFER_TOO_SMALL`, even when `UserBuffer` is NULL),
/// then `UserBuffer == NULL` (`STATUS_INVALID_DEVICE_REQUEST`).
///
/// `ioctl_buffer_length` is `Parameters.DeviceIoControl.OutputBufferLength` for GET and
/// `InputBufferLength` for SET.
///
/// # Errors
/// Returns `STATUS_BUFFER_TOO_SMALL` for a short transfer buffer or
/// `STATUS_INVALID_DEVICE_REQUEST` for a missing user buffer.
pub const fn check_xfer_packet(
    ioctl_buffer_length: usize,
    user_buffer_present: bool,
) -> Result<(), NtStatus> {
    if let Err(status) = check_xfer_length(ioctl_buffer_length) {
        Err(status)
    } else if !user_buffer_present {
        Err(STATUS_INVALID_DEVICE_REQUEST)
    } else {
        Ok(())
    }
}

/// What a `GET_FEATURE` request does to the caller's report buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetFeatureReply {
    /// The completion status.
    pub status: NtStatus,
    /// Bytes to copy to the start of `reportBuffer`, and the `Information` of the completion; empty
    /// when nothing is written. Every other byte of the caller's buffer stays untouched.
    pub write: &'static [u8],
}

/// `AmtPtpReportFeatures` after [`check_xfer_packet`] passed: the report of
/// `feature_report` (device caps 0x07, `07 05 00`; certification 0x08, the report ID and the 256-byte
/// blob), `STATUS_INVALID_BUFFER_SIZE` when `reportBufferLen` is shorter than it, `STATUS_NOT_SUPPORTED`
/// for every other ID.
///
/// `report_buffer_present` is false when `reportBuffer` is NULL. C would dereference it once the length
/// check passed; the port answers `STATUS_INVALID_DEVICE_REQUEST` instead (P2, not reachable from
/// hidclass).
#[must_use]
pub fn get_feature(
    report_id: u8,
    report_buffer_len: u32,
    report_buffer_present: bool,
) -> GetFeatureReply {
    let failed = |status| GetFeatureReply { status, write: &[] };
    let Some(report) = feature_report(report_id) else {
        return failed(STATUS_NOT_SUPPORTED);
    };
    // `reportBufferLen < ReportSize` with ULONG vs size_t: compare in u64 (lossless widening).
    if u64::from(report_buffer_len) < report.len() as u64 {
        return failed(STATUS_INVALID_BUFFER_SIZE);
    }
    if !report_buffer_present {
        return failed(STATUS_INVALID_DEVICE_REQUEST);
    }
    GetFeatureReply {
        status: STATUS_SUCCESS,
        write: report,
    }
}

/// The most bytes the SET handler reads from `reportBuffer` (byte 1 of reports 0x04 and 0x06). The glue
/// passes `min(reportBufferLen, SET_FEATURE_READ_LEN)` bytes.
pub const SET_FEATURE_READ_LEN: usize = SELECTIVE_REPORT_BITS_OFFSET + 1;
const _: () = assert!(INPUT_MODE_OFFSET < SET_FEATURE_READ_LEN);

/// `AmtPtpSetFeatures` after [`check_xfer_packet`] passed: decodes the report
/// ([`decode_set_feature`]: a report 0x04 without its mode byte fails with `STATUS_INVALID_BUFFER_SIZE`)
/// and applies it to
/// `reporting`. `reportBufferLen` is not validated (C does not validate it either, SPI-B4).
///
/// `report` holds up to [`SET_FEATURE_READ_LEN`] bytes, bounded by `reportBufferLen`, from
/// `reportBuffer`, or `None` when `reportBuffer` is NULL. A byte inside `reportBufferLen` that the glue
/// did not pass reads as 0. Byte 1 of report 0x04 or 0x06 inside `reportBufferLen` with a NULL buffer
/// returns `STATUS_INVALID_DEVICE_REQUEST` (P2: C dereferenced NULL).
///
/// Differences from C: report 0x06 is read from byte 1 with Surface = bit 0 and Button = bit 1, and a
/// report without byte 1 (`reportBufferLen < 2`) changes nothing (P3 fix of SPI-B2: C read byte 2, past
/// the 2-byte report, so the real report turned both switches off).
pub fn set_feature(
    reporting: &ReportingState,
    report_id: u8,
    report_buffer_len: u32,
    report: Option<&[u8]>,
) -> NtStatus {
    if report_id != REPORTID_REPORTMODE && report_id != REPORTID_FUNCSWITCH {
        return STATUS_NOT_SUPPORTED;
    }
    // `min(reportBufferLen, 2)`: the bytes inside the report that the decoder may read.
    let len = usize::try_from(report_buffer_len)
        .unwrap_or(usize::MAX)
        .min(SET_FEATURE_READ_LEN);
    let mut bytes = [0_u8; SET_FEATURE_READ_LEN];
    match report {
        Some(report) => {
            for (dst, src) in bytes.iter_mut().zip(report.iter().take(len)) {
                *dst = *src;
            }
        }
        None if len > INPUT_MODE_OFFSET => return STATUS_INVALID_DEVICE_REQUEST,
        None => {}
    }
    match decode_set_feature(report_id, bytes.get(..len).unwrap_or_default()) {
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

    #[test]
    fn null_report_buffer_paths() {
        // P2: C would dereference NULL here.
        assert_eq!(
            get_feature(7, 3, false).status,
            STATUS_INVALID_DEVICE_REQUEST
        );
        assert_eq!(get_feature(7, 0, false).status, STATUS_INVALID_BUFFER_SIZE);
        let s = ReportingState::new();
        assert_eq!(set_feature(&s, 4, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set_feature(&s, 6, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set_feature(&s, 9, 2, None), STATUS_NOT_SUPPORTED);
        // Nothing inside reportBufferLen is read.
        assert_eq!(set_feature(&s, 6, 1, None), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::POWER_ON);
        assert_eq!(set_feature(&s, 4, 0, None), STATUS_INVALID_BUFFER_SIZE);
        assert!(s.input_on());
    }

    #[test]
    fn get_feature_reports() {
        assert_eq!(get_feature(7, 3, true).write, [7, 5, 0]);
        assert_eq!(get_feature(8, 257, true).write.len(), 257);
        assert_eq!(get_feature(8, 256, true).status, STATUS_INVALID_BUFFER_SIZE);
        assert_eq!(get_feature(9, 4, true).status, STATUS_NOT_SUPPORTED);
    }

    #[test]
    fn selective_reporting_reads_byte_one() {
        let s = ReportingState::new();
        for byte in 0..4_u8 {
            assert_eq!(set_feature(&s, 6, 2, Some(&[6, byte])), STATUS_SUCCESS);
            assert_eq!(
                s.switches(),
                Reporting {
                    surface: byte & 1 != 0,
                    button: byte & 2 != 0,
                }
            );
        }
        // A byte the glue did not pass reads as 0.
        assert_eq!(set_feature(&s, 6, 2, Some(&[6])), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::OFF);
        s.reset();
        assert_eq!(s.switches(), Reporting::POWER_ON);
    }

    #[test]
    fn short_mode_report_fails_and_mode_gates_reporting() {
        let s = ReportingState::new();
        assert_eq!(s.effective(), Reporting::POWER_ON);
        // reportBufferLen 1: byte 1 is past the report. The request fails and changes nothing.
        assert_eq!(
            set_feature(&s, 4, 1, Some(&[4])),
            STATUS_INVALID_BUFFER_SIZE
        );
        assert!(s.input_on());
        assert_eq!(set_feature(&s, 4, 2, Some(&[4, 0])), STATUS_SUCCESS);
        assert!(!s.input_on());
        assert_eq!(s.effective(), Reporting::OFF);
        assert_eq!(set_feature(&s, 4, 2, Some(&[4, 3])), STATUS_SUCCESS);
        assert!(s.input_on());
        assert_eq!(s.effective(), Reporting::POWER_ON);
    }
}
