//! The Bluetooth Magic Trackpad 2: its mode switch, the layout of its multitouch report and the
//! decoding of that report.
//!
//! The filter is installed only on the Bluetooth Magic Trackpad 2 (VID 0x004C, PID 0x0265), so the
//! device's identity and the report layout are constants. C read VID, PID and version from the
//! device at start, kept them and the layout in the device context, and chose the layout and the mode
//! switch by vendor ID, for a USB transport no INF bound (Device.c:221-223, 286-361).

use amtptp_core::domain::Contact;

use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2;
pub use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2_PID as HID_PID_MAGIC_TRACKPAD_2;
use crate::infrastructure::bcm5974::input::{
    MAX_RAW_CONTACTS, decode_mt2_contacts, mt2_record_count,
};
use crate::infrastructure::bth::{MODE_SWITCH_REPORT_ID, MODE_SWITCH_REPORT_LEN};

/// Bytes of the Bluetooth multitouch report before finger 0 (`HOFFSET_TYPE_BTH_5` = 2 * 2): the
/// report ID, the button byte and two more. (The USB report has 12.)
pub const HEADER_LEN: usize = 4;
/// Offset of the button byte (`BUTTON_TYPE5`).
pub const BUTTON_OFFSET: usize = MAGIC_TRACKPAD_2.tp_type.button() as usize;

/// The mode switch, `F1 02 01`: the vendor `SET_FEATURE` that switches the trackpad into raw
/// multitouch mode, sent to the vendor collection that `AmtPtpBthFilter` declares (Device.c:335-361).
pub const MODE_SWITCH: ModeSwitch = ModeSwitch {
    report_id: MODE_SWITCH_REPORT_ID,
    payload: &MODE_SWITCH_REPORT,
};

/// The report bytes of [`MODE_SWITCH`]: its type fixes its length to the declared one
/// (`bth::MODE_SWITCH_REPORT_LEN`).
const MODE_SWITCH_REPORT: [u8; MODE_SWITCH_REPORT_LEN] = [MODE_SWITCH_REPORT_ID, 0x02, 0x01];

/// One mode-switch feature report: `HID_XFER_PACKET.reportId` and the `reportBufferLen` bytes at
/// `reportBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeSwitch {
    /// `reportId` (0xF1).
    pub report_id: u8,
    /// The report bytes; `reportBufferLen` is their length (`F1 02 01`).
    pub payload: &'static [u8],
}

/// `sizeof(HID_XFER_PACKET)` on LP64: 16 bytes (`reportBuffer`@0, `reportBufferLen`@8, `reportId`@12,
/// 3 padding bytes). `GET/SET_FEATURE` reject a transfer buffer shorter than this.
pub use amtptp_core::hid::hidport::HID_XFER_PACKET_LEN;
/// `offsetof(HID_XFER_PACKET, reportBuffer)`.
pub const XFER_REPORT_BUFFER_OFFSET: usize = 0;
/// `offsetof(HID_XFER_PACKET, reportBufferLen)`.
pub const XFER_REPORT_BUFFER_LEN_OFFSET: usize = 8;
/// `offsetof(HID_XFER_PACKET, reportId)`.
pub const XFER_REPORT_ID_OFFSET: usize = 12;
/// `HID_XFER_PACKET_SIZE` (Device.h:12): the 32-byte buffer that holds the mode-switch packet followed
/// by its report bytes. It is both the preallocated WDFMEMORY (input length 32) and `Irp->UserBuffer`.
pub const HID_XFER_PACKET_SIZE: usize = 32;

pub use crate::bcm5974::input::{MT2_FINGER_LEN as FINGER_RECORD_LEN, mt2_contact as parse_finger};

/// Whether a report of `length` bytes holds the header and only complete finger records.
pub(crate) const fn holds_whole_records(length: usize) -> bool {
    mt2_record_count(HEADER_LEN, length).is_some()
}

/// Decodes the multitouch report whose `length` bytes start `buffer` (the read buffer): up to 16
/// finger records (a partial record does not count) and the button, bit 0 of the button byte as in
/// Linux hid-magicmouse. Nothing past `length` is read.
#[must_use]
pub fn decode_raw_packet(
    length: usize,
    buffer: &[u8],
) -> ([Contact; MAX_RAW_CONTACTS], usize, bool) {
    let report = buffer.get(..length).unwrap_or(buffer);
    let records = length.saturating_sub(HEADER_LEN) / FINGER_RECORD_LEN;
    let (contacts, count) = decode_mt2_contacts(report, HEADER_LEN, records);
    let button_pressed = report.get(BUTTON_OFFSET).is_some_and(|&byte| byte & 1 != 0);
    (contacts, count, button_pressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        assert_eq!((HEADER_LEN, FINGER_RECORD_LEN, BUTTON_OFFSET), (4, 9, 1));
        assert!(!holds_whole_records(3));
        assert!(holds_whole_records(4));
        assert!(!holds_whole_records(12));
        assert!(holds_whole_records(13));
        assert_eq!(decode_raw_packet(12, &[0x31; 12]).1, 0);
        assert_eq!(decode_raw_packet(58, &[0x31; 58]).1, 6);
        assert_eq!(
            (MODE_SWITCH.report_id, MODE_SWITCH.payload),
            (0xF1, &[0xF1, 0x02, 0x01][..])
        );
    }

    #[test]
    fn minimum_signed_y_maps_to_top_of_logical_range() {
        let c = parse_finger(&[0, 0, 0, 2, 10, 10, 0, 0, 6]);
        assert_eq!((c.x, c.y), (3678, 5065));
    }

    /// The button is bit 0 of byte 1, read only inside the report.
    #[test]
    fn button_bit() {
        for (byte, pressed) in [(0x00, false), (0x01, true), (0x02, false), (0xFF, true)] {
            assert_eq!(
                decode_raw_packet(4, &[0x31, byte, 0, 0]).2,
                pressed,
                "{byte:#04x}"
            );
        }
        assert!(!decode_raw_packet(1, &[0x31, 0x01, 0, 0]).2);
    }
}
