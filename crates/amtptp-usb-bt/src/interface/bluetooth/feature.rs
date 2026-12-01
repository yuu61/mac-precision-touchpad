//! `IOCTL_HID_GET_FEATURE` / `IOCTL_HID_SET_FEATURE` (Hid.c:176-345).
//!
//! The common preamble (transfer-buffer length, then `Irp->UserBuffer != NULL`) lives in
//! [`crate::bluetooth::io::dispatch_internal_ioctl`], which then calls [`get_feature_report`] or
//! [`decode_set_feature`] with the `HID_XFER_PACKET` contents. Both are the rules the three drivers
//! share ([`amtptp_core::hid::feature`]). Neither handler sets `Information` (HF-B21); the dispatcher
//! completes the request with the returned status only.
//!
//! The switch is on `HID_XFER_PACKET.reportId`; byte 0 of the report buffer is never consulted.

use amtptp_core::application::FeatureChange;
use amtptp_core::hid::feature::{self, ShortInputMode};

use crate::bluetooth::status::NtStatus;
pub use amtptp_core::hid::feature::get_feature_report;
pub use amtptp_core::hid::hidport::check_xfer_length;

/// Decodes `SET_FEATURE` for `report_id` with `report_buffer` (the `reportBufferLen` bytes at
/// `reportBuffer`), [`feature::decode_set_feature`] with the Bluetooth rule for a short report 0x04.
///
/// C reads byte 1 without checking `reportBufferLen` (HF-B23). This port reads it only if it is inside
/// the buffer. For 0x04 a missing byte reads as 0, mouse mode (port policy P2); for 0x06 a report
/// without its switch byte changes nothing (P3; C also applied the switches swapped).
///
/// # Errors
/// Returns `STATUS_NOT_SUPPORTED` for unsupported report IDs.
pub const fn decode_set_feature(
    report_id: u8,
    report_buffer: &[u8],
) -> Result<FeatureChange, NtStatus> {
    feature::decode_set_feature(report_id, report_buffer, ShortInputMode::Mouse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::status::{STATUS_BUFFER_TOO_SMALL, STATUS_NOT_SUPPORTED};

    #[test]
    fn spec_d5_vectors() {
        assert_eq!(
            decode_set_feature(4, &[4, 3]),
            Ok(FeatureChange::InputMode { ptp_input_on: true })
        );
        assert_eq!(decode_set_feature(4, &[4, 5]), Ok(FeatureChange::None));
        assert_eq!(decode_set_feature(6, &[6]), Ok(FeatureChange::None));
        assert_eq!(decode_set_feature(7, &[7, 0]), Err(STATUS_NOT_SUPPORTED));
        // P2: a missing byte 1 reads as 0.
        assert_eq!(
            decode_set_feature(4, &[4]),
            Ok(FeatureChange::InputMode {
                ptp_input_on: false
            })
        );
        assert_eq!(check_xfer_length(15), Err(STATUS_BUFFER_TOO_SMALL));
        assert_eq!(check_xfer_length(16), Ok(()));
    }
}
