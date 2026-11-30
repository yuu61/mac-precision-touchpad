//! The Bluetooth Magic Trackpad 2: its mode switch, the layout of its multitouch report and the
//! decoding of that report.
//!
//! The filter is installed only on the Bluetooth Magic Trackpad 2 (VID 0x004C, PID 0x0265), so the
//! device's identity and the report layout are constants. C read VID, PID and version from the
//! device at start, kept them and the layout in the device context, and chose the layout and the mode
//! switch by vendor ID, for a USB transport no INF bound (Device.c:221-223, 286-361).

use amtptp_core::domain::Contact;
use amtptp_core::hid::common::MAX_FINGERS;

use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2;
pub use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2_PID as HID_PID_MAGIC_TRACKPAD_2;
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

/// The finger records in a report of `length` bytes (a partial record does not count).
const fn finger_count(length: usize) -> usize {
    match length.checked_sub(HEADER_LEN) {
        Some(payload) => payload / FINGER_RECORD_LEN,
        None => 0,
    }
}

/// Whether a report of `length` bytes holds the header and only complete finger records.
pub(crate) const fn holds_whole_records(length: usize) -> bool {
    match length.checked_sub(HEADER_LEN) {
        Some(payload) => payload % FINGER_RECORD_LEN == 0,
        None => false,
    }
}

/// Reads `buffer[base + offset]`, or 0 if that is outside `buffer` (port policy P2). With the 1024-byte
/// lookaside buffer every byte C reads is inside it.
fn byte_at(buffer: &[u8], base: usize, offset: usize) -> u8 {
    base.checked_add(offset)
        .and_then(|i| buffer.get(i))
        .copied()
        .unwrap_or(0)
}

const MAX_RAW_MT2_FINGERS: usize = MAX_FINGERS as usize;

/// Decodes up to 16 finger records and the button bit of the multitouch report whose `length` bytes
/// start `buffer`.
#[must_use]
pub fn decode_raw_packet(
    length: usize,
    buffer: &[u8],
) -> ([Contact; MAX_RAW_MT2_FINGERS], usize, bool) {
    let raw_count = finger_count(length).min(MAX_RAW_MT2_FINGERS);
    let mut contacts = [Contact::EMPTY; MAX_RAW_MT2_FINGERS];
    for (i, slot) in contacts.iter_mut().take(raw_count).enumerate() {
        let base = HEADER_LEN + i * FINGER_RECORD_LEN;
        let mut record = [0_u8; FINGER_RECORD_LEN];
        for (j, byte) in record.iter_mut().enumerate() {
            *byte = byte_at(buffer, base, j);
        }
        *slot = parse_finger(&record, MAGIC_TRACKPAD_2.x.min, MAGIC_TRACKPAD_2.y.min);
    }
    let button_pressed = byte_at(buffer, BUTTON_OFFSET, 0) & 1 != 0;
    (contacts, raw_count, button_pressed)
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
        assert_eq!(finger_count(12), 0);
        assert_eq!(finger_count(58), 6);
        assert_eq!(
            (MODE_SWITCH.report_id, MODE_SWITCH.payload),
            (0xF1, &[0xF1, 0x02, 0x01][..])
        );
    }

    #[test]
    fn minimum_signed_y_maps_to_top_of_logical_range() {
        let c = parse_finger(&[0, 0, 0, 2, 10, 10, 0, 0, 6], -3678, -2479);
        assert_eq!((c.x, c.y), (3678, 5065));
    }
}
