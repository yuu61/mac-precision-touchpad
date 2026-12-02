//! `const fn` builders for the PTP report descriptors of the touchpad drivers (and of the C drivers they
//! replaced).
//!
//! Every report descriptor follows one template ([`report_descriptor`]). Only these things vary:
//! - the first part ("head") of each finger collection, which carries the contact shape: a 5-byte contact
//!   with a 3-bit contact ID (`SpiKm`, [`FINGER_HEAD_SPI`]), or the 9-byte contact with a 32-bit contact ID
//!   of `UsbKm`, `HidFilter` and the former UMDF `UsbUm`, which `amtptp-usb-bt` defines;
//! - the touchpad TLC usage (Touch Pad 0x05, or Touch Screen 0x04 for `SpiKm`'s touchscreen variant);
//! - four 16-bit axis values ([`Axes`]);
//!
//! Compared to the legacy C macro templates, these builders make four intentional HID conformance fixes:
//! - the SPI contact ID's logical maximum is [`SPI_CONTACT_ID_LOGICAL_MAX`] (4) instead of 3, at
//!   [`SPI_CONTACT_ID_MAX_OFFSETS`];
//! - all five finger collections end with [`GLOBAL_RESET`] (retiring the legacy `_2` no-reset macro on
//!   fingers 3 and 5);
//! - `TOUCHPAD_TLC_TAIL` emits [`GLOBAL_RESET`] immediately after Scan Time so `Seconds / -4 / 65535`
//!   do not leak into subsequent fields and collections;
//! - `WINDOWS_CONFIGURATION_TLC` declares [`PTP_COLLECTION_WINDOWS`] (`0x03`) instead of `16` as the
//!   logical maximum of Input Mode (`0x52`).
//!
//! | Driver | Builder | Length |
//! |---|---|---|
//! | `SpiKm` | [`report_descriptor_spi`] | 496 |
//! | `UsbKm` (T2), `HidFilter` (MT2) | `amtptp_usb_bt::ptp::descriptor::report_descriptor_u32_id` | 511 |
//!
//! Every function here is a `const fn`, so a crate can write
//! `pub const REPORT_DESCRIPTOR: [u8; REPORT_DESCRIPTOR_SPI_LEN] = report_descriptor_spi(usage, AXES);`.
//! All length arithmetic is checked at compile time, and so are the report lengths each shipped
//! descriptor declares ([`declares_report_lengths`]).

use crate::hid::bytes::put;
use crate::hid::common::{
    BUTTON_SWITCH, PTP_COLLECTION_WINDOWS, PTP_MAX_CONTACT_POINTS, REPORTID_DEVICE_CAPS,
    REPORTID_FUNCSWITCH, REPORTID_MULTITOUCH, REPORTID_PTPHQA, REPORTID_REPORTMODE, SURFACE_SWITCH,
};
use crate::hid::feature::{
    DEVICE_CAPS_REPORT_LEN, HQA_REPORT_LEN, INPUT_MODE_REPORT_LEN, SELECTIVE_REPORT_LEN,
};
use crate::hid::item::{
    BEGIN_COLLECTION, END_COLLECTION, FEATURE, INPUT, LOGICAL_MAXIMUM, LOGICAL_MAXIMUM_2,
    LOGICAL_MAXIMUM_3, LOGICAL_MINIMUM, PHYSICAL_MAXIMUM, PHYSICAL_MAXIMUM_2, PHYSICAL_MAXIMUM_3,
    REPORT_COUNT, REPORT_COUNT_2, REPORT_ID, REPORT_SIZE, ReportKind, UNIT, UNIT_2, UNIT_EXPONENT,
    USAGE, USAGE_PAGE, USAGE_PAGE_1, declared_report_len,
};

/// The four per-family 16-bit values in each finger collection. They are encoded little-endian in the
/// order X logical max, X physical max, Y physical max, Y logical max, which is the order they appear in
/// the bytes. Logical and physical minimums are never set, so they are 0. The physical unit is cm with
/// exponent -2 (0.01 cm).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axes {
    /// Logical Maximum of usage X (`26 lo hi` before `09 30`).
    pub x_logical_max: u16,
    /// Physical Maximum of usage X in 0.01 cm (`46 lo hi` after `09 30`).
    pub x_physical_max: u16,
    /// Physical Maximum of usage Y in 0.01 cm (`46 lo hi` before `09 31`).
    pub y_physical_max: u16,
    /// Logical Maximum of usage Y (`26 lo hi` before `09 31`).
    pub y_logical_max: u16,
}

/// Usage of the touchpad top-level collection (byte 3 of the descriptor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TlcUsage {
    /// Digitizers page usage 0x05, Touch Pad. Used by every PTP descriptor.
    TouchPad = 0x05,
    /// Digitizers page usage 0x04, Touch Screen. Used only by `SpiKm`'s `*_TOUCHSCREEN_TLC` variants,
    /// selected by the `DesiredReportType` registry value.
    TouchScreen = 0x04,
}

impl TlcUsage {
    /// The usage byte (0x05 or 0x04).
    #[must_use]
    pub(crate) const fn usage(self) -> u8 {
        self as u8
    }
}

/// Length of the first part of an SPI 5-byte-contact finger collection, up to and including the 3 padding
/// bits.
pub const FINGER_HEAD_SPI_LEN: usize = 30;
/// Length of the X/Y item block of every finger collection ([`axis_items`]).
const AXIS_ITEMS_LEN: usize = 30;
/// Length of the `45 00 55 00 65 00` reset at the end of every finger collection.
const GLOBAL_RESET_LEN: usize = 6;

/// Length of a finger collection whose first part is `head_len` bytes: the head, the axis items,
/// [`GLOBAL_RESET`] and `END_COLLECTION`.
#[must_use]
pub const fn finger_collection_len(head_len: usize) -> usize {
    head_len + AXIS_ITEMS_LEN + GLOBAL_RESET_LEN + 1
}

/// Length of an SPI finger collection (5-byte contact, with [`GLOBAL_RESET`]).
pub const FINGER_COLLECTION_SPI_LEN: usize = finger_collection_len(FINGER_HEAD_SPI_LEN);

/// Length of `touchpad_tlc_header`.
pub const TOUCHPAD_TLC_HEADER_LEN: usize = 10;
/// Length of `FINGER_SEPARATOR`.
pub const FINGER_SEPARATOR_LEN: usize = 4;
/// Length of [`TOUCHPAD_TLC_TAIL`].
const TOUCHPAD_TLC_TAIL_LEN: usize = 88;
/// Length of [`WINDOWS_CONFIGURATION_TLC`].
const WINDOWS_CONFIGURATION_TLC_LEN: usize = 47;

/// Length of the report descriptor [`report_descriptor`] builds from a `head_len`-byte head: the touchpad
/// TLC (header, five finger collections with four separators, tail) and the configuration TLC.
#[must_use]
pub const fn report_descriptor_len(head_len: usize) -> usize {
    TOUCHPAD_TLC_HEADER_LEN
        + 5 * finger_collection_len(head_len)
        + 4 * FINGER_SEPARATOR_LEN
        + TOUCHPAD_TLC_TAIL_LEN
        + WINDOWS_CONFIGURATION_TLC_LEN
}

/// Length of [`report_descriptor_spi`] (`SpiKm`).
pub const REPORT_DESCRIPTOR_SPI_LEN: usize = report_descriptor_len(FINGER_HEAD_SPI_LEN);

const _: () = assert!(FINGER_COLLECTION_SPI_LEN == 67);
const _: () = assert!(REPORT_DESCRIPTOR_SPI_LEN == 496);

/// Logical maximum of the SPI 3-bit Contact Identifier: the highest contact slot index `SpiKm` reports
/// (4). The C descriptor declared 3, so the fifth contact's ID was out of range (P3 fix).
pub const SPI_CONTACT_ID_LOGICAL_MAX: u8 = PTP_MAX_CONTACT_POINTS - 1;

/// Offset of the Contact Identifier's logical-maximum value in [`FINGER_HEAD_SPI`].
pub(crate) const FINGER_HEAD_SPI_CONTACT_ID_MAX_OFFSET: usize = 19;

/// Offsets of the Contact Identifier's logical-maximum value in an SPI report descriptor, one per finger
/// collection (all five finger collections end with [`GLOBAL_RESET`]; see [`report_descriptor`]).
pub const SPI_CONTACT_ID_MAX_OFFSETS: [usize; 5] = {
    let step = FINGER_COLLECTION_SPI_LEN + FINGER_SEPARATOR_LEN;
    let first = TOUCHPAD_TLC_HEADER_LEN + FINGER_HEAD_SPI_CONTACT_ID_MAX_OFFSET;
    [
        first,
        first + step,
        first + 2 * step,
        first + 3 * step,
        first + 4 * step,
    ]
};

/// Head of an SPI 5-byte-contact finger collection, from `BEGIN_COLLECTION` to the padding: Confidence:1,
/// Tip Switch:1, Contact ID:3 with logical maximum [`SPI_CONTACT_ID_LOGICAL_MAX`], and 3 constant bits.
#[rustfmt::skip]
pub const FINGER_HEAD_SPI: [u8; FINGER_HEAD_SPI_LEN] = [
    BEGIN_COLLECTION, 0x02, // Begin Collection: Logical
    LOGICAL_MAXIMUM, 0x01, // Logical Maximum: 1
    USAGE, 0x47, // Usage: Confidence
    USAGE, 0x42, // Usage: Tip switch
    REPORT_COUNT, 0x02, // Report Count: 2
    REPORT_SIZE, 0x01, // Report Size: 1
    INPUT, 0x02, // Input: (Data, Var, Abs)
    REPORT_COUNT, 0x01, // Report Count: 1
    REPORT_SIZE, 0x03, // Report Size: 3
    LOGICAL_MAXIMUM, SPI_CONTACT_ID_LOGICAL_MAX, // Logical Maximum: 4
    USAGE, 0x51, // Usage: Contact Identifier
    INPUT, 0x02, // Input: (Data, Var, Abs)
    REPORT_SIZE, 0x01, // Report Size: 1
    REPORT_COUNT, 0x03, // Report Count: 3
    INPUT, 0x03, // Input: (Const, Var, Abs)
];

const _: () = {
    assert!(FINGER_HEAD_SPI[FINGER_HEAD_SPI_CONTACT_ID_MAX_OFFSET - 1] == LOGICAL_MAXIMUM);
    assert!(FINGER_HEAD_SPI[FINGER_HEAD_SPI_CONTACT_ID_MAX_OFFSET] == SPI_CONTACT_ID_LOGICAL_MAX);
};

/// The `PHYSICAL_MAXIMUM 0, UNIT_EXPONENT 0, UNIT 0` reset that ends `*_FINGER_COLLECTION_1` but is missing
/// from `*_FINGER_COLLECTION_2`.
#[rustfmt::skip]
pub const GLOBAL_RESET: [u8; GLOBAL_RESET_LEN] = [
    PHYSICAL_MAXIMUM, 0x00, // Physical Maximum: 0
    UNIT_EXPONENT, 0x00, // Unit exponent: 0
    UNIT, 0x00, // Unit: None
];

/// The X/Y item block of a finger collection: Generic Desktop page, X and Y as 16-bit fields, unit cm with
/// exponent -2, and the four [`Axes`] values. Within this block the value bytes are at offsets 3 (X
/// logical), 14 (X physical), 21 (Y physical) and 24 (Y logical).
#[rustfmt::skip]
#[must_use]
const fn axis_items(axes: Axes) -> [u8; AXIS_ITEMS_LEN] {
    let [xl0, xl1] = axes.x_logical_max.to_le_bytes();
    let [xp0, xp1] = axes.x_physical_max.to_le_bytes();
    let [yp0, yp1] = axes.y_physical_max.to_le_bytes();
    let [yl0, yl1] = axes.y_logical_max.to_le_bytes();
    [
        USAGE_PAGE, 0x01, // Usage Page: Generic Desktop
        LOGICAL_MAXIMUM_2, xl0, xl1, // Logical Maximum: X
        REPORT_SIZE, 0x10, // Report Size: 0x10 (2 bytes)
        UNIT_EXPONENT, 0x0e, // Unit exponent: -2
        UNIT, 0x11, // Unit: SI Length (cm)
        USAGE, 0x30, // Usage: X
        PHYSICAL_MAXIMUM_2, xp0, xp1, // Physical Maximum: X
        REPORT_COUNT, 0x01, // Report count: 1
        INPUT, 0x02, // Input: (Data, Var, Abs)
        PHYSICAL_MAXIMUM_2, yp0, yp1, // Physical Maximum: Y
        LOGICAL_MAXIMUM_2, yl0, yl1, // Logical Maximum: Y
        USAGE, 0x31, // Usage: Y
        INPUT, 0x02, // Input: (Data, Var, Abs)
    ]
}

/// The first 10 bytes of the touchpad TLC: Digitizer page, the [`TlcUsage`] (at byte 3), Application
/// collection, Report ID 0x05 and Usage Finger for the first finger collection.
#[rustfmt::skip]
#[must_use]
const fn touchpad_tlc_header(usage: TlcUsage) -> [u8; TOUCHPAD_TLC_HEADER_LEN] {
    [
        USAGE_PAGE, 0x0d, // Usage Page: Digitizer
        USAGE, usage.usage(), // Usage: Touch Pad (0x05) / Touch Screen (0x04)
        BEGIN_COLLECTION, 0x01, // Begin Collection: Application
        REPORT_ID, REPORTID_MULTITOUCH, // Report ID: Multi-touch
        USAGE, 0x22, // Usage: Finger
    ]
}

/// The 4 bytes before each finger collection after the first: `Usage Page: Digitizer, Usage: Finger`.
#[rustfmt::skip]
const FINGER_SEPARATOR: [u8; FINGER_SEPARATOR_LEN] = [
    USAGE_PAGE, 0x0d, // Usage Page: Digitizer
    USAGE, 0x22, // Usage: Finger
];

/// The end of the touchpad TLC after the fifth finger (88 bytes). It contains Scan Time (16-bit, because
/// the finger collections' `REPORT_SIZE 0x10` is still in effect; unit seconds, exponent -4), an explicit
/// [`GLOBAL_RESET`] so time units and `65535` physical maximum do not leak further, Contact Count (8-bit,
/// logical max 0x7F), Button 1 plus 7 padding bits, feature report 0x07 (Maximum Contacts, Pad Type),
/// vendor feature report 0x08 (256-byte HQA blob), and `END_COLLECTION`.
#[rustfmt::skip]
const TOUCHPAD_TLC_TAIL: [u8; TOUCHPAD_TLC_TAIL_LEN] = [
    USAGE_PAGE, 0x0d, // Usage Page: Digitizer
    UNIT_EXPONENT, 0x0c, // Unit exponent: -4
    UNIT_2, 0x01, 0x10, // Time: Second
    PHYSICAL_MAXIMUM_3, 0xff, 0xff, 0x00, 0x00,
    LOGICAL_MAXIMUM_3, 0xff, 0xff, 0x00, 0x00,
    USAGE, 0x56, // Usage: Scan Time
    INPUT, 0x02, // Input: (Data, Var, Abs)
    PHYSICAL_MAXIMUM, 0x00, // Physical Maximum: 0
    UNIT_EXPONENT, 0x00, // Unit exponent: 0
    UNIT, 0x00, // Unit: None
    USAGE, 0x54, // Usage: Contact Count
    LOGICAL_MAXIMUM, 0x7f,
    REPORT_SIZE, 0x08,
    INPUT, 0x02, // Input: (Data, Var, Abs)
    USAGE_PAGE, 0x09, // Usage Page: Button
    USAGE, 0x01, // Button 1
    LOGICAL_MAXIMUM, 0x01,
    REPORT_SIZE, 0x01,
    INPUT, 0x02, // Input: (Data, Var, Abs)
    REPORT_COUNT, 0x07,
    INPUT, 0x03, // Input: (Const, Var, Abs)
    USAGE_PAGE, 0x0d, // Usage Page: Digitizer
    REPORT_ID, REPORTID_DEVICE_CAPS,
    USAGE, 0x55, // Usage: Maximum Contacts
    USAGE, 0x59, // Usage: Touchpad Button Type
    LOGICAL_MINIMUM, 0x00,
    LOGICAL_MAXIMUM_2, 0xff, 0x00,
    REPORT_SIZE, 0x08,
    REPORT_COUNT, 0x02,
    FEATURE, 0x02,
    USAGE_PAGE_1, 0x00, 0xff, // Usage Page: Vendor defined 0xFF00
    REPORT_ID, REPORTID_PTPHQA,
    USAGE, 0xc5,
    LOGICAL_MINIMUM, 0x00,
    LOGICAL_MAXIMUM_2, 0xff, 0x00,
    REPORT_SIZE, 0x08,
    REPORT_COUNT_2, 0x00, 0x01, // Report Count: 256
    FEATURE, 0x02,
    END_COLLECTION, // End Collection (Application)
];

/// `AAPL_PTP_WINDOWS_CONFIGURATION_TLC` (47 bytes), identical in all four drivers. It holds the Digitizer
/// Configuration TLC with feature report 0x04 (Input Mode; logical max [`PTP_COLLECTION_WINDOWS`] = 3)
/// and feature report 0x06 (two 1-bit switches, Surface 0x57 then Button 0x58, plus 6 padding bits).
#[rustfmt::skip]
const WINDOWS_CONFIGURATION_TLC: [u8; WINDOWS_CONFIGURATION_TLC_LEN] = [
    USAGE_PAGE, 0x0d, // Usage Page: Digitizer
    USAGE, 0x0e, // Usage: Configuration
    BEGIN_COLLECTION, 0x01, // Begin Collection: Application
    REPORT_ID, REPORTID_REPORTMODE, // Report ID: Mode Selection
    USAGE, 0x22, // Usage: Finger
    BEGIN_COLLECTION, 0x02, // Begin Collection: Logical
    USAGE, 0x52, // Usage: Input Mode
    LOGICAL_MINIMUM, 0x00, // Logical Minimum: 0 (Mouse)
    LOGICAL_MAXIMUM, PTP_COLLECTION_WINDOWS, // Logical Maximum: 3 (Windows PTP)
    REPORT_SIZE, 0x08, // Report Size: 0x08
    REPORT_COUNT, 0x01, // Report Count: 0x01
    FEATURE, 0x02, // Feature: (Data, Var, Abs)
    END_COLLECTION, // End Collection
    BEGIN_COLLECTION, 0x00, // Begin Collection: Physical
    REPORT_ID, REPORTID_FUNCSWITCH, // Report ID: Function Switch
    USAGE, SURFACE_SWITCH, // Usage: 0x57 Surface Switch (bit 0)
    USAGE, BUTTON_SWITCH, // Usage: 0x58 Button Switch (bit 1)
    REPORT_SIZE, 0x01, // Report Size: 0x01
    REPORT_COUNT, 0x02, // Report Count: 0x02
    LOGICAL_MAXIMUM, 0x01, // Logical Maximum: 0x01
    FEATURE, 0x02, // Feature: (Data, Var, Abs)
    REPORT_COUNT, 0x06, // Report Count: 0x06
    FEATURE, 0x03, // Feature: (Const, Var, Abs)
    END_COLLECTION, // End Collection
    END_COLLECTION, // End Collection
];

/// A report descriptor of the template: the touchpad TLC with `usage` (its header; five finger
/// collections, each `head`, the axis items of `axes`, [`GLOBAL_RESET`] and `END_COLLECTION`, with
/// `FINGER_SEPARATOR` between them; `TOUCHPAD_TLC_TAIL`), then `WINDOWS_CONFIGURATION_TLC`. `N` must
/// be `report_descriptor_len(H)` ([`report_descriptor_len`]); this is checked at compile time.
#[must_use]
pub const fn report_descriptor<const H: usize, const N: usize>(
    usage: TlcUsage,
    head: &[u8; H],
    axes: Axes,
) -> [u8; N] {
    const {
        assert!(
            report_descriptor_len(H) == N,
            "report descriptor length mismatch"
        );
    };
    let items = axis_items(axes);
    let mut out = [0_u8; N];
    let mut rest = put(&mut out, &touchpad_tlc_header(usage));
    let mut finger = 0;
    while finger < 5 {
        if finger > 0 {
            rest = put(rest, &FINGER_SEPARATOR);
        }
        rest = put(rest, head);
        rest = put(rest, &items);
        rest = put(rest, &GLOBAL_RESET);
        rest = put(rest, &[END_COLLECTION]);
        finger += 1;
    }
    rest = put(rest, &TOUCHPAD_TLC_TAIL);
    put(rest, &WINDOWS_CONFIGURATION_TLC);
    out
}

/// Whether `descriptor` declares the reports of the template ([`report_descriptor`]) with the lengths
/// the drivers write and read, report ID included: input report 0x05 of `input_len` bytes (the
/// encoder's length), and the feature reports 0x07 ([`DEVICE_CAPS_REPORT_LEN`]), 0x08
/// ([`HQA_REPORT_LEN`]), 0x04 ([`INPUT_MODE_REPORT_LEN`]) and 0x06 ([`SELECTIVE_REPORT_LEN`]). Each
/// crate checks its shipped descriptors with it at compile time.
#[must_use]
pub const fn declares_report_lengths(descriptor: &[u8], input_len: usize) -> bool {
    let reports = [
        (ReportKind::Input, REPORTID_MULTITOUCH, input_len),
        (
            ReportKind::Feature,
            REPORTID_DEVICE_CAPS,
            DEVICE_CAPS_REPORT_LEN,
        ),
        (ReportKind::Feature, REPORTID_PTPHQA, HQA_REPORT_LEN),
        (
            ReportKind::Feature,
            REPORTID_REPORTMODE,
            INPUT_MODE_REPORT_LEN,
        ),
        (
            ReportKind::Feature,
            REPORTID_FUNCSWITCH,
            SELECTIVE_REPORT_LEN,
        ),
    ];
    let mut rest = reports.as_slice();
    while let [(kind, id, len), after @ ..] = rest {
        match declared_report_len(descriptor, *kind, *id) {
            Some(declared) if declared == *len => rest = after,
            _ => return false,
        }
    }
    true
}

/// The `SpiKm` report descriptor (496 bytes): `AmtPtpSpiFamily{1,2,3a,3b}ReportDescriptor` with
/// [`TlcUsage::TouchPad`] and `...TouchscreenReportDescriptor` with [`TlcUsage::TouchScreen`]. Inside each
/// finger collection the axis value bytes are at offsets 33, 44, 51 and 54.
#[must_use]
pub const fn report_descriptor_spi(usage: TlcUsage, axes: Axes) -> [u8; REPORT_DESCRIPTOR_SPI_LEN] {
    report_descriptor(usage, &FINGER_HEAD_SPI, axes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::input::SPI_PTP_REPORT_LEN;
    use crate::hid::item::split_item;

    const AXES: Axes = Axes {
        x_logical_max: 0x1122,
        x_physical_max: 0x3344,
        y_physical_max: 0x5566,
        y_logical_max: 0x7788,
    };

    /// The start of finger collection `index` in a descriptor whose finger collections are `len` bytes.
    const fn finger_start(index: usize, len: usize) -> usize {
        TOUCHPAD_TLC_HEADER_LEN + index * (len + FINGER_SEPARATOR_LEN)
    }

    #[test]
    fn axis_value_offsets_match_spec() {
        let d = report_descriptor_spi(TlcUsage::TouchPad, AXES);
        let fc = &d[finger_start(0, FINGER_COLLECTION_SPI_LEN)..];
        assert!(fc.len() > 55);
        assert_eq!(&fc[33..35], &[0x22, 0x11]);
        assert_eq!(&fc[44..46], &[0x44, 0x33]);
        assert_eq!(&fc[51..53], &[0x66, 0x55]);
        assert_eq!(&fc[54..56], &[0x88, 0x77]);
    }

    #[test]
    fn five_identical_finger_collections_end_with_global_reset() {
        let d = report_descriptor_spi(TlcUsage::TouchScreen, AXES);
        let first = finger_start(0, FINGER_COLLECTION_SPI_LEN);
        let fc = &d[first..first + FINGER_COLLECTION_SPI_LEN];
        assert!(fc.len() > 66);
        assert_eq!(&fc[..FINGER_HEAD_SPI_LEN], &FINGER_HEAD_SPI);
        assert_eq!(&fc[60..66], &GLOBAL_RESET);
        assert_eq!(fc[66], END_COLLECTION);
        for idx in 1..5 {
            let start = finger_start(idx, FINGER_COLLECTION_SPI_LEN);
            assert_eq!(&d[start - FINGER_SEPARATOR_LEN..start], &FINGER_SEPARATOR);
            assert_eq!(&d[start..start + FINGER_COLLECTION_SPI_LEN], fc);
        }
        let tail = finger_start(5, FINGER_COLLECTION_SPI_LEN) - FINGER_SEPARATOR_LEN;
        assert_eq!(tail, 361);
        assert_eq!(&d[tail..tail + TOUCHPAD_TLC_TAIL_LEN], &TOUCHPAD_TLC_TAIL);
        assert_eq!(
            &d[tail + TOUCHPAD_TLC_TAIL_LEN..],
            &WINDOWS_CONFIGURATION_TLC
        );
        assert_eq!(d[3], 0x04);
    }

    #[test]
    fn tlc_usage_byte() {
        assert_eq!(TlcUsage::TouchPad.usage(), 0x05);
        assert_eq!(TlcUsage::TouchScreen.usage(), 0x04);
        assert_eq!(touchpad_tlc_header(TlcUsage::TouchPad)[3], 0x05);
    }

    #[test]
    fn shared_tlc_bytes() {
        assert_eq!(
            WINDOWS_CONFIGURATION_TLC,
            [
                0x05, 0x0d, 0x09, 0x0e, 0xa1, 0x01, 0x85, 0x04, 0x09, 0x22, 0xa1, 0x02, 0x09, 0x52,
                0x15, 0x00, 0x25, 0x03, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02, 0xc0, 0xa1, 0x00, 0x85,
                0x06, 0x09, 0x57, 0x09, 0x58, 0x75, 0x01, 0x95, 0x02, 0x25, 0x01, 0xb1, 0x02, 0x95,
                0x06, 0xb1, 0x03, 0xc0, 0xc0
            ]
        );
    }

    #[test]
    fn collections_are_balanced() {
        // Every item must be well-formed, and collections must nest back to depth 0 at each TLC
        // boundary.
        let d = report_descriptor_spi(TlcUsage::TouchPad, AXES);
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
        let d = report_descriptor_spi(TlcUsage::TouchScreen, AXES);
        assert!(declares_report_lengths(&d, SPI_PTP_REPORT_LEN));
        assert!(!declares_report_lengths(&d, SPI_PTP_REPORT_LEN + 1));
        let declared = |kind, id| declared_report_len(&d, kind, id);
        assert_eq!(declared(ReportKind::Input, REPORTID_MULTITOUCH), Some(30));
        assert_eq!(declared(ReportKind::Feature, REPORTID_PTPHQA), Some(257));
        // Reports of the other kind, and IDs the descriptor does not use, are not declared.
        assert_eq!(declared(ReportKind::Feature, REPORTID_MULTITOUCH), None);
        assert_eq!(declared(ReportKind::Input, REPORTID_PTPHQA), None);
        assert_eq!(declared(ReportKind::Input, 0x31), None);
    }
}
