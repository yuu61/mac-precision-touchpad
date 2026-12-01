//! Contact decoding for Wellspring and Magic Trackpad 2 frames. The Magic Trackpad 2 decoder serves
//! both drivers: its frames differ only in the prefix before the finger records (USB 12 bytes,
//! Bluetooth 4).

use amtptp_core::domain::Contact;
use amtptp_core::hid::common::MAX_FINGERS;

use crate::wellspring::config::{Bcm5974Config, MAGIC_TRACKPAD_2, TrackpadType};

/// Size of the unpacked TYPE1–4 finger structure, excluding any packet prefix.
pub const TRACKPAD_FINGER_LEN: usize = 28;
/// Size of a packed TYPE5 finger record.
pub const MT2_FINGER_LEN: usize = 9;
/// Multitouch HID report ID on USB Magic Trackpad 2 (`TRACKPAD2_USB_REPORT_ID`).
pub(crate) const MT2_USB_REPORT_ID: u8 = 0x02;
/// Upper bound on doubled `touch_major` / `touch_minor` before a Wellspring/T2 contact is flagged
/// as an unintended palm (`Confidence = 0`). Matches `SpiKm`'s `CONFIDENCE_TOUCH_LIMIT`.
pub(crate) const WELLSPRING_CONFIDENCE_LIMIT: i32 = 2500;

/// The most finger records a frame is decoded with (`MAX_FINGERS`).
pub(crate) const MAX_RAW_CONTACTS: usize = MAX_FINGERS as usize;
const FINGER_ABS_X: usize = 2;
const FINGER_ABS_Y: usize = 4;
const FINGER_TOUCH_MAJOR: usize = 16;
const FINGER_TOUCH_MINOR: usize = 18;

/// Counts the raw contacts in a frame with a complete header, valid report ID (for `Type5`), and
/// whole finger records.
#[must_use]
pub(crate) const fn usb_frame_contacts(format: TrackpadType, packet: &[u8]) -> Option<usize> {
    if matches!(format, TrackpadType::Type5) && !matches!(packet.first(), Some(&MT2_USB_REPORT_ID))
    {
        return None;
    }
    usb_contact_count(format, packet.len())
}

/// Counts the raw contacts in a frame with a complete header and whole finger records.
#[must_use]
pub(crate) const fn usb_contact_count(format: TrackpadType, packet_len: usize) -> Option<usize> {
    let Some(payload) = packet_len.checked_sub(format.header() as usize) else {
        return None;
    };
    let stride = format.finger_size() as usize;
    if payload.is_multiple_of(stride) {
        Some(payload / stride)
    } else {
        None
    }
}

/// Decodes up to the supported number of observations from a validated USB frame.
pub(crate) fn decode_usb_contacts(
    profile: &Bcm5974Config,
    packet: &[u8],
    raw_count: usize,
    minor_tip_threshold: Option<i32>,
) -> ([Contact; MAX_RAW_CONTACTS], usize) {
    let format = profile.tp_type;
    let header = format.header() as usize;
    if format == TrackpadType::Type5 {
        return decode_mt2_contacts(packet, header, raw_count);
    }
    let stride = format.finger_size() as usize;
    let count = raw_count.min(MAX_RAW_CONTACTS);
    let base = header + format.delta() as usize;
    let mut decoded = [Contact::EMPTY; MAX_RAW_CONTACTS];
    for (slot, dst) in decoded.iter_mut().take(count).enumerate() {
        let start = base + slot * stride;
        let finger = packet.get(start..).unwrap_or_default();
        *dst = wellspring_contact(profile, finger, slot, minor_tip_threshold);
    }
    (decoded, count)
}

/// Counts the Magic Trackpad 2 finger records after the `header`-byte prefix of a frame of `len`
/// bytes, if the frame holds the prefix and only whole records.
#[must_use]
pub(crate) const fn mt2_record_count(header: usize, len: usize) -> Option<usize> {
    match len.checked_sub(header) {
        Some(payload) if payload.is_multiple_of(MT2_FINGER_LEN) => Some(payload / MT2_FINGER_LEN),
        _ => None,
    }
}

/// Decodes the first `count` (at most [`MAX_RAW_CONTACTS`]) Magic Trackpad 2 finger records after
/// the `header`-byte prefix of `frame` (USB 12 bytes, Bluetooth 4). A record past the end of
/// `frame` decodes as [`Contact::EMPTY`].
#[must_use]
pub(crate) fn decode_mt2_contacts(
    frame: &[u8],
    header: usize,
    count: usize,
) -> ([Contact; MAX_RAW_CONTACTS], usize) {
    let count = count.min(MAX_RAW_CONTACTS);
    let mut decoded = [Contact::EMPTY; MAX_RAW_CONTACTS];
    for (slot, dst) in decoded.iter_mut().take(count).enumerate() {
        let start = header + slot * MT2_FINGER_LEN;
        *dst = frame
            .get(start..)
            .and_then(<[u8]>::first_chunk)
            .map_or(Contact::EMPTY, mt2_contact);
    }
    (decoded, count)
}

/// The Magic Trackpad 2's button: bit 0 of its button byte, as in Linux hid-magicmouse. The USB and the
/// Bluetooth paths both read it this way.
#[must_use]
pub const fn mt2_button_pressed(byte: u8) -> bool {
    byte & 1 != 0
}

/// Reads the button state from a USB frame: any non-zero button byte on the Wellspring formats (as in
/// Linux bcm5974), bit 0 on the Magic Trackpad 2 ([`mt2_button_pressed`]).
pub(crate) fn usb_button_pressed(format: TrackpadType, packet: &[u8]) -> bool {
    packet
        .get(format.button() as usize)
        .is_some_and(|&byte| match format {
            TrackpadType::Type5 => mt2_button_pressed(byte),
            TrackpadType::Type2 | TrackpadType::Type3 | TrackpadType::Type4 => byte != 0,
        })
}

/// Decodes a TYPE1–4 contact from the start of a finger block after any format-specific prefix.
///
/// The input values are signed little-endian fields. Coordinates are clamped to the device's
/// `0..=(max - min)` logical span, Y is inverted, and `Confidence` is cleared only when doubled
/// `touch_major` or `touch_minor` reaches `WELLSPRING_CONFIDENCE_LIMIT` (palm rejection).
/// Both USB drivers treat a doubled `touch_major` of at least 200 as a tip; `UsbKm` also treats
/// a doubled `touch_minor` of at least 150 as a tip.
#[must_use]
pub fn wellspring_contact(
    cfg: &Bcm5974Config,
    finger: &[u8],
    slot: usize,
    minor_tip_threshold: Option<i32>,
) -> Contact {
    let x = raw_i16(finger, FINGER_ABS_X);
    let y = raw_i16(finger, FINGER_ABS_Y);
    let major = raw_i16(finger, FINGER_TOUCH_MAJOR) * 2;
    let minor = raw_i16(finger, FINGER_TOUCH_MINOR) * 2;
    let x_span = cfg.x.max.saturating_sub(cfg.x.min);
    let y_span = cfg.y.max.saturating_sub(cfg.y.min);
    Contact {
        confidence: major < WELLSPRING_CONFIDENCE_LIMIT && minor < WELLSPRING_CONFIDENCE_LIMIT,
        tip_switch: major >= 200 || minor_tip_threshold.is_some_and(|threshold| minor >= threshold),
        contact_id: u32::from(slot as u8),
        x: bounded_offset(x, cfg.x.min, x_span),
        y: bounded_offset(cfg.y.max.saturating_sub(y), 0, y_span),
    }
}

fn raw_i16(bytes: &[u8], offset: usize) -> i32 {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk::<2>)
        .map_or(0, |pair| i32::from(i16::from_le_bytes(*pair)))
}

/// Decodes one Magic Trackpad 2 finger record: the signed 13-bit X and Y fields, Y inverted after
/// sign extension, both offset by the sensor minimums of `MAGIC_TRACKPAD_2` and kept inside the
/// HID logical range.
#[must_use]
pub const fn mt2_contact(f: &[u8; MT2_FINGER_LEN]) -> Contact {
    let (x_bounds, y_bounds) = (MAGIC_TRACKPAD_2.x, MAGIC_TRACKPAD_2.y);
    let [
        b0,
        b1,
        b2,
        b3,
        touch_major,
        touch_minor,
        _size,
        _pressure,
        orientation_origin,
    ] = *f;
    let tmp_x = u16::from_le_bytes([b0, b1]) & 0x1FFF;
    let tmp_y = u32::from_le_bytes([b0, b1, b2, b3]);
    // tmp_x << 3 <= 0xFFF8; (SHORT) reinterprets, >> on a negative SHORT is arithmetic.
    let x = (((tmp_x << 3) as i16) >> 3) as i32;
    let y = -(((tmp_y << 6) as i32) >> 19);
    Contact {
        // ((signed short)TouchMinor << 1) < 345, tested twice.
        confidence: ((touch_minor as i16 as i32) << 1) < 345,
        // ((signed short)TouchMajor << 1) > 0.
        tip_switch: ((touch_major as i16 as i32) << 1) > 0,
        contact_id: (orientation_origin & 0x0F) as u32,
        x: bounded_offset(x, x_bounds.min, x_bounds.max - x_bounds.min),
        y: bounded_offset(y, y_bounds.min, y_bounds.max - y_bounds.min),
    }
}

const fn bounded_offset(value: i32, minimum: i32, logical_max: i32) -> u16 {
    let offset = value.saturating_sub(minimum);
    if offset < 0 {
        0
    } else if offset > logical_max {
        logical_max as u16
    } else {
        offset as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_rule_per_format() {
        // The Magic Trackpad 2 reads bit 0; the Wellspring formats any non-zero byte.
        for (byte, mt2, wellspring) in [
            (0x00, false, false),
            (0x01, true, true),
            (0x02, false, true),
            (0x81, true, true),
            (0xFE, false, true),
        ] {
            let mut packet = [0_u8; 32];
            packet[TrackpadType::Type5.button() as usize] = byte;
            assert_eq!(usb_button_pressed(TrackpadType::Type5, &packet), mt2);
            let mut packet = [0_u8; 32];
            packet[TrackpadType::Type2.button() as usize] = byte;
            assert_eq!(usb_button_pressed(TrackpadType::Type2, &packet), wellspring);
        }
    }
    use crate::wellspring::config::{Bcm5974Param, TrackpadType};

    const TEST_CFG: Bcm5974Config = Bcm5974Config {
        tp_type: TrackpadType::Type4,
        x: Bcm5974Param {
            min: -4824,
            max: 5349,
        },
        y: Bcm5974Param {
            min: -203,
            max: 6803,
        },
    };

    fn make_finger(x: i16, y: i16, major: i16, minor: i16) -> [u8; TRACKPAD_FINGER_LEN] {
        let mut f = [0_u8; TRACKPAD_FINGER_LEN];
        f[2..4].copy_from_slice(&x.to_le_bytes());
        f[4..6].copy_from_slice(&y.to_le_bytes());
        f[16..18].copy_from_slice(&major.to_le_bytes());
        f[18..20].copy_from_slice(&minor.to_le_bytes());
        f
    }

    #[test]
    fn wellspring_confidence_accepts_light_touch_and_rejects_palm() {
        let light = wellspring_contact(&TEST_CFG, &make_finger(0, 0, 100, 0), 0, None);
        assert!(light.tip_switch);
        assert!(light.confidence, "minor == 0 must not clear Confidence");

        let palm = wellspring_contact(&TEST_CFG, &make_finger(0, 0, 1300, 900), 0, None);
        assert!(palm.tip_switch);
        assert!(
            !palm.confidence,
            "large touch ellipse must clear Confidence"
        );
    }

    #[test]
    fn wellspring_coordinates_clamp_at_zero_and_logical_max() {
        let x_max = (TEST_CFG.x.max - TEST_CFG.x.min) as u16;
        let y_max = (TEST_CFG.y.max - TEST_CFG.y.min) as u16;

        let low = wellspring_contact(&TEST_CFG, &make_finger(-9000, 9000, 120, 40), 0, None);
        assert_eq!((low.x, low.y), (0, 0));

        let high = wellspring_contact(&TEST_CFG, &make_finger(9000, -9000, 120, 40), 0, None);
        assert_eq!((high.x, high.y), (x_max, y_max));
    }

    /// A USB and a Bluetooth frame with the same finger records decode to the same contacts.
    #[test]
    fn mt2_frames_differ_only_in_the_prefix() {
        let records = [
            [0x00, 0x00, 0x00, 0x00, 0x0a, 0x0a, 0x00, 0x00, 0x01],
            [0x8c, 0x11, 0x89, 0x02, 0x0a, 0xad, 0x00, 0x00, 0x04],
            [0x0a, 0x40, 0x01, 0x00, 0x00, 0x00, 0x5a, 0xa5, 0xaf],
        ];
        let mut usb = [MT2_USB_REPORT_ID; 12 + 27];
        usb[12..].copy_from_slice(records.as_flattened());
        let mut bluetooth = [0_u8; 4 + 27];
        bluetooth[0] = 0x31;
        bluetooth[4..].copy_from_slice(records.as_flattened());
        assert_eq!(mt2_record_count(12, usb.len()), Some(3));
        assert_eq!(mt2_record_count(4, bluetooth.len()), Some(3));
        assert_eq!(mt2_record_count(4, bluetooth.len() - 1), None);
        assert_eq!(mt2_record_count(4, 3), None);
        // The USB frame check counts the same records.
        for len in 0..64 {
            assert_eq!(
                usb_contact_count(TrackpadType::Type5, len),
                mt2_record_count(12, len),
                "{len}"
            );
        }
        let decoded = decode_mt2_contacts(&usb, 12, 3);
        assert_eq!(decode_mt2_contacts(&bluetooth, 4, 3), decoded);
        assert_eq!(decoded.0[..3], records.map(|r| mt2_contact(&r)));
        assert_eq!(
            decode_usb_contacts(&MAGIC_TRACKPAD_2, &usb, 3, None),
            decoded
        );
        // A record past the end of the frame is empty.
        assert_eq!(decode_mt2_contacts(&bluetooth, 4, 4).0[3], Contact::EMPTY);
    }

    #[test]
    fn type5_usb_requires_report_id_0x02() {
        let mut pkt = [0_u8; 21];
        assert_eq!(usb_frame_contacts(TrackpadType::Type5, &pkt), None);
        pkt[0] = 0x31;
        assert_eq!(usb_frame_contacts(TrackpadType::Type5, &pkt), None);
        pkt[0] = MT2_USB_REPORT_ID;
        assert_eq!(usb_frame_contacts(TrackpadType::Type5, &pkt), Some(1));
    }
}
