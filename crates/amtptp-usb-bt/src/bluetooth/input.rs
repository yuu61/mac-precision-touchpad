//! Lower-read classification and conversion of decoded input to a 50-byte PTP report.

use crate::ptp::report::{PTP_REPORT_LEN, PtpReport};
use amtptp_core::domain::{Contact, ContactMatching, ContactTracker};
use amtptp_core::domain::{Reporting, report_input};
use amtptp_core::hid::status::{NtStatus, nt_success};

use crate::bluetooth::bth::MULTITOUCH_REPORT_ID;
use crate::bluetooth::magic_trackpad::{decode_raw_packet, holds_whole_records};
use crate::bluetooth::state::LowerReadClass;

/// `REPORT_BUFFER_SIZE` (Driver.h:33): size of each lower `IOCTL_HID_READ_REPORT` output buffer
/// (lookaside list entries, `NonPagedPoolNx`, tag [`crate::bluetooth::config::READ_BUFFER_POOL_TAG`]).
pub const REPORT_BUFFER_SIZE: usize = 1024;

/// Classifies a completed lower read. The checks, in order: completion status, length 0, length
/// above the buffer, report ID (`first_byte` is the packet's byte 0, `None` for an empty buffer),
/// packet shape. A successful multitouch packet gets the C classification (Input.c:156-173), without
/// its vendor check: the identity is static.
#[must_use]
pub fn classify_lower_read(
    status: NtStatus,
    information: usize,
    first_byte: Option<u8>,
) -> LowerReadClass {
    if !nt_success(status) {
        return LowerReadClass::Failed { status };
    }
    let length = information;
    if length == 0 {
        return LowerReadClass::Empty;
    }
    if length > REPORT_BUFFER_SIZE {
        return LowerReadClass::Oversize;
    }
    let report_id = first_byte.unwrap_or(0);
    if first_byte != Some(MULTITOUCH_REPORT_ID) {
        return LowerReadClass::OtherReport { report_id };
    }
    if holds_whole_records(length) {
        LowerReadClass::Report { length }
    } else {
        LowerReadClass::Malformed
    }
}

/// Assembles a tracked 50-byte `PTP_REPORT` from decoded Magic Trackpad 2 observations using
/// `contacts` for persistent hardware-ID tracking and 1-frame `TipSwitch = 0` liftoff synthesis.
#[must_use]
pub fn finish_tracked_report(
    decoded: &[Contact],
    button_pressed: bool,
    scan_time: u16,
    reporting: Reporting,
    contacts: &mut ContactTracker,
) -> [u8; PTP_REPORT_LEN] {
    tracked_report(decoded, button_pressed, scan_time, reporting, contacts).to_bytes()
}

/// [`finish_tracked_report`] before it is encoded: the report as the host gets it, whose
/// `ContactCount` and `IsButtonClicked` are traced (they differ from the decoded count and button
/// on a liftoff, above five contacts, and with selective reporting).
#[must_use]
pub(crate) fn tracked_report(
    decoded: &[Contact],
    button_pressed: bool,
    scan_time: u16,
    reporting: Reporting,
    contacts: &mut ContactTracker,
) -> PtpReport {
    let frame = report_input(
        contacts,
        ContactMatching::HardwareId,
        decoded,
        button_pressed,
        reporting,
    );
    PtpReport::from_frame(&frame, scan_time)
}

/// Builds a tracked 50-byte `PTP_REPORT` for a [`LowerReadClass::Report`] packet using `contacts`.
#[must_use]
pub fn build_report(
    length: usize,
    buffer: &[u8],
    scan_time: u16,
    reporting: Reporting,
    contacts: &mut ContactTracker,
) -> [u8; PTP_REPORT_LEN] {
    let (decoded, count, button_pressed) = decode_raw_packet(length, buffer);
    let slice = decoded.get(..count).unwrap_or_default();
    finish_tracked_report(slice, button_pressed, scan_time, reporting, contacts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: NtStatus = 0;
    const CANCELLED: NtStatus = 0xC000_0120_u32 as NtStatus;
    const BT_ID: Option<u8> = Some(0x31);

    #[test]
    fn classification_order() {
        let class = classify_lower_read;
        assert_eq!(
            class(CANCELLED, 0, None),
            LowerReadClass::Failed { status: CANCELLED }
        );
        assert_eq!(class(OK, 0, None), LowerReadClass::Empty);
        assert_eq!(class(OK, 1025, BT_ID), LowerReadClass::Oversize);
        // C took the low 32 bits, sign-extended: a 13-byte packet and a huge length.
        assert_eq!(class(OK, 0x1_0000_000D, BT_ID), LowerReadClass::Oversize);
        assert_eq!(class(OK, 0x8000_0008, BT_ID), LowerReadClass::Oversize);
        assert_eq!(
            class(OK, 3, Some(0x90)),
            LowerReadClass::OtherReport { report_id: 0x90 }
        );
        // The multitouch report ID of the USB trackpad.
        assert_eq!(
            class(OK, 12, Some(0x02)),
            LowerReadClass::OtherReport { report_id: 0x02 }
        );
        assert_eq!(
            class(OK, 4, None),
            LowerReadClass::OtherReport { report_id: 0 }
        );
        assert_eq!(class(OK, 3, BT_ID), LowerReadClass::Malformed);
        assert_eq!(class(OK, 4, BT_ID), LowerReadClass::Report { length: 4 });
        assert_eq!(class(OK, 12, BT_ID), LowerReadClass::Malformed);
        assert_eq!(class(OK, 13, BT_ID), LowerReadClass::Report { length: 13 });
    }
}
