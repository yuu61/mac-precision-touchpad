//! The report descriptor of `UsbKm` and `HidFilter` (and of the former UMDF `UsbUm`): the core's
//! template ([`report_descriptor`]) with a 9-byte contact and a 32-bit contact ID in each finger
//! collection ([`FINGER_HEAD_U32_ID`]), 511 bytes.
//!
//! Only the GPL USB driver and `HidFilter` had it, so it lives in this GPL crate rather than in the MIT
//! core.

use amtptp_core::hid::descriptor::{
    Axes, TlcUsage, finger_collection_len, report_descriptor, report_descriptor_len,
};
use amtptp_core::hid::hidport::{HID_DESCRIPTOR_LEN, hid_descriptor};
use amtptp_core::hid::item::{
    BEGIN_COLLECTION, INPUT, LOGICAL_MAXIMUM, LOGICAL_MAXIMUM_3, REPORT_COUNT, REPORT_SIZE, USAGE,
};

/// Length of the first part of a 9-byte-contact finger collection, up to and including the 32-bit
/// Contact Identifier.
pub const FINGER_HEAD_U32_ID_LEN: usize = 33;
/// Length of a 9-byte-contact finger collection.
pub const FINGER_COLLECTION_U32_ID_LEN: usize = finger_collection_len(FINGER_HEAD_U32_ID_LEN);
/// Length of [`report_descriptor_u32_id`].
pub const REPORT_DESCRIPTOR_U32_ID_LEN: usize = report_descriptor_len(FINGER_HEAD_U32_ID_LEN);

const _: () = assert!(FINGER_COLLECTION_U32_ID_LEN == 70);
const _: () = assert!(REPORT_DESCRIPTOR_U32_ID_LEN == 511);
const _: () = assert!(REPORT_DESCRIPTOR_U32_ID_LEN <= u16::MAX as usize);

/// Head of a 9-byte-contact finger collection, from `BEGIN_COLLECTION` to the 32-bit Contact
/// Identifier: Confidence:1, Tip Switch:1, 6 constant bits, Contact ID:32 with logical maximum
/// 0xFFFFFFFF.
#[rustfmt::skip]
pub const FINGER_HEAD_U32_ID: [u8; FINGER_HEAD_U32_ID_LEN] = [
    BEGIN_COLLECTION, 0x02, // Begin Collection: Logical
    LOGICAL_MAXIMUM, 0x01, // Logical Maximum: 1
    USAGE, 0x47, // Usage: Confidence
    USAGE, 0x42, // Usage: Tip switch
    REPORT_COUNT, 0x02, // Report Count: 2
    REPORT_SIZE, 0x01, // Report Size: 1
    INPUT, 0x02, // Input: (Data, Var, Abs)
    REPORT_SIZE, 0x01, // Report Size: 1
    REPORT_COUNT, 0x06, // Report Count: 6
    INPUT, 0x03, // Input: (Const, Var, Abs)
    REPORT_COUNT, 0x01, // Report Count: 1
    REPORT_SIZE, 0x20, // Report Size: 0x20 (4 bytes)
    LOGICAL_MAXIMUM_3, 0xff, 0xff, 0xff, 0xff, // Logical Maximum: 0xffffffff
    USAGE, 0x51, // Usage: Contact Identifier
    INPUT, 0x02, // Input: (Data, Var, Abs)
];

/// The touchpad TLC with 9-byte contacts and the Touch Pad usage, then the configuration TLC: 511
/// bytes (`AAPL_WELLSPRING_*_PTP_TLC`, `AAPL_WELLSPRING_T2_PTP_TLC`, `AAPL_MAGIC_TRACKPAD2_PTP_TLC`).
/// Inside each finger collection the axis value bytes are at offsets 36, 47, 54 and 57.
#[must_use]
pub const fn report_descriptor_u32_id(axes: Axes) -> [u8; REPORT_DESCRIPTOR_U32_ID_LEN] {
    report_descriptor(TlcUsage::TouchPad, &FINGER_HEAD_U32_ID, axes)
}

/// The HID descriptor of `UsbKm` and `HidFilter` (511-byte report descriptor): `09 21 00 01 00 01 22 ff 01`.
pub const HID_DESCRIPTOR_U32_ID: [u8; HID_DESCRIPTOR_LEN] =
    hid_descriptor(REPORT_DESCRIPTOR_U32_ID_LEN as u16); // 511 fits, asserted above

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptp::report::PTP_REPORT_LEN;
    use amtptp_core::hid::common::REPORTID_MULTITOUCH;
    use amtptp_core::hid::descriptor::declares_report_lengths;
    use amtptp_core::hid::descriptor::{
        FINGER_SEPARATOR_LEN, GLOBAL_RESET, TOUCHPAD_TLC_HEADER_LEN,
    };
    use amtptp_core::hid::item::{END_COLLECTION, ReportKind, declared_report_len, split_item};

    const AXES: Axes = Axes {
        x_logical_max: 0x1122,
        x_physical_max: 0x3344,
        y_physical_max: 0x5566,
        y_logical_max: 0x7788,
    };

    /// The start of finger collection `index`.
    const fn finger_start(index: usize) -> usize {
        TOUCHPAD_TLC_HEADER_LEN + index * (FINGER_COLLECTION_U32_ID_LEN + FINGER_SEPARATOR_LEN)
    }

    #[test]
    fn hid_descriptor_bytes() {
        assert_eq!(
            HID_DESCRIPTOR_U32_ID,
            [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xff, 0x01]
        );
    }

    #[test]
    fn axis_value_offsets_match_spec() {
        let d = report_descriptor_u32_id(AXES);
        let fc = &d[finger_start(0)..];
        assert!(fc.len() > 58);
        assert_eq!(&fc[36..38], &[0x22, 0x11]);
        assert_eq!(&fc[47..49], &[0x44, 0x33]);
        assert_eq!(&fc[54..56], &[0x66, 0x55]);
        assert_eq!(&fc[57..59], &[0x88, 0x77]);
    }

    #[test]
    fn five_identical_finger_collections_end_with_global_reset() {
        let d = report_descriptor_u32_id(AXES);
        let fc = &d[finger_start(0)..finger_start(0) + FINGER_COLLECTION_U32_ID_LEN];
        assert!(fc.len() > 69);
        assert_eq!(&fc[..FINGER_HEAD_U32_ID_LEN], &FINGER_HEAD_U32_ID);
        assert_eq!(&fc[63..69], &GLOBAL_RESET);
        assert_eq!(fc[69], END_COLLECTION);
        for idx in 1..5 {
            let start = finger_start(idx);
            assert_eq!(&d[start..start + FINGER_COLLECTION_U32_ID_LEN], fc);
        }
        // The tail of the touchpad TLC starts after the fifth finger collection.
        assert_eq!(finger_start(5) - FINGER_SEPARATOR_LEN, 376);
        assert_eq!(d[3], 0x05);
    }

    #[test]
    fn collections_are_balanced() {
        let d = report_descriptor_u32_id(AXES);
        let mut rest = &d[..];
        let (mut depth, mut tlcs) = (0_u32, 0);
        while let Some((item, after)) = split_item(rest) {
            if item.is(BEGIN_COLLECTION) {
                if depth == 0 {
                    tlcs += 1;
                }
                depth += 1;
            }
            if item.is(END_COLLECTION) {
                depth = depth.checked_sub(1).unwrap();
            }
            rest = after;
        }
        assert_eq!(rest, []);
        assert_eq!((depth, tlcs), (0, 2));
    }

    #[test]
    fn report_lengths_follow_the_contact_shape() {
        let d = report_descriptor_u32_id(AXES);
        assert!(declares_report_lengths(&d, PTP_REPORT_LEN));
        assert_eq!(
            declared_report_len(&d, ReportKind::Input, REPORTID_MULTITOUCH),
            Some(50)
        );
    }
}
