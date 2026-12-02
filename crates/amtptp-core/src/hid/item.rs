//! HID short-item prefix bytes, with the names used in `HidCommon.h` (identical in all four drivers),
//! and a `const fn` reader of report descriptor items.
//!
//! Each constant is a complete prefix byte: tag, type and size code. The C suffixes encode the data
//! size. No suffix means 1 data byte, `_1`/`_2` mean 2 data bytes (size code 2), and `_3` means 4 data
//! bytes (size code 3). For example, `LOGICAL_MAXIMUM_3, 0xff, 0xff, 0xff, 0xff` is Logical Maximum with
//! a 32-bit value.
//!
//! [`split_item`] reads one item, and [`declared_report_len`] the length of a report as a descriptor
//! declares it. Both are `const fn`, so the shipped descriptors are checked against the reports the
//! drivers write at compile time (`hid::descriptor::declares_report_lengths`).

/// Usage Page, 1 data byte.
pub const USAGE_PAGE: u8 = 0x05;
/// Usage Page, 2 data bytes (for example `06 00 ff` = vendor-defined page 0xFF00).
pub const USAGE_PAGE_1: u8 = 0x06;
/// Usage, 1 data byte.
pub const USAGE: u8 = 0x09;
/// Logical Minimum, 1 data byte.
pub const LOGICAL_MINIMUM: u8 = 0x15;
/// Logical Maximum, 1 data byte.
pub const LOGICAL_MAXIMUM: u8 = 0x25;
/// Logical Maximum, 2 data bytes.
pub const LOGICAL_MAXIMUM_2: u8 = 0x26;
/// Logical Maximum, 4 data bytes.
pub const LOGICAL_MAXIMUM_3: u8 = 0x27;
/// Physical Maximum, 1 data byte.
pub const PHYSICAL_MAXIMUM: u8 = 0x45;
/// Physical Maximum, 2 data bytes.
pub const PHYSICAL_MAXIMUM_2: u8 = 0x46;
/// Physical Maximum, 4 data bytes.
pub const PHYSICAL_MAXIMUM_3: u8 = 0x47;
/// Unit Exponent, 1 data byte.
pub const UNIT_EXPONENT: u8 = 0x55;
/// Unit, 1 data byte.
pub const UNIT: u8 = 0x65;
/// Unit, 2 data bytes.
pub const UNIT_2: u8 = 0x66;
/// Report ID, 1 data byte.
pub const REPORT_ID: u8 = 0x85;
/// Report Count, 1 data byte.
pub const REPORT_COUNT: u8 = 0x95;
/// Report Count, 2 data bytes.
pub const REPORT_COUNT_2: u8 = 0x96;
/// Report Size (in bits), 1 data byte.
pub const REPORT_SIZE: u8 = 0x75;
/// Input main item, 1 data byte.
pub const INPUT: u8 = 0x81;
/// Feature main item, 1 data byte.
pub const FEATURE: u8 = 0xb1;
/// Collection (begin), 1 data byte: 0x00 physical, 0x01 application, 0x02 logical.
pub const BEGIN_COLLECTION: u8 = 0xa1;
/// End Collection, no data.
pub const END_COLLECTION: u8 = 0xc0;

/// Prefix of a long item (`bSize` 2, `bType` 3, `bTag` 15). The next byte is the length of its data,
/// the one after it the long item's own tag.
pub const LONG_ITEM: u8 = 0xfe;
/// Push global item, no data: saves the global state.
const PUSH: u8 = 0xa4;
/// Pop global item, no data: restores the saved global state.
const POP: u8 = 0xb4;
/// The size code of a short item's prefix.
const SIZE_MASK: u8 = 0x03;

/// One item of a report descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    /// The prefix byte as read, or [`LONG_ITEM`].
    pub prefix: u8,
    /// The data as an unsigned little-endian value: 0 without data, and for a long item.
    pub data: u32,
}

impl Item {
    /// Whether this item has the tag and type of `prefix` (one of the constants here), whatever its
    /// data size: `is(REPORT_COUNT)` holds for `95 xx` and for `96 xx xx`.
    #[must_use]
    pub const fn is(self, prefix: u8) -> bool {
        self.prefix & !SIZE_MASK == prefix & !SIZE_MASK
    }
}

/// The first item of `descriptor` and the bytes after it. `None` when `descriptor` is empty or ends
/// inside the item.
#[must_use]
pub const fn split_item(descriptor: &[u8]) -> Option<(Item, &[u8])> {
    let [prefix, rest @ ..] = descriptor else {
        return None;
    };
    if *prefix == LONG_ITEM {
        let [data_len, _long_tag, data @ ..] = rest else {
            return None;
        };
        let Some((_, after)) = data.split_at_checked(*data_len as usize) else {
            return None;
        };
        return Some((
            Item {
                prefix: LONG_ITEM,
                data: 0,
            },
            after,
        ));
    }
    let len = match *prefix & SIZE_MASK {
        SIZE_MASK => 4,
        code => code as usize,
    };
    let Some((bytes, after)) = rest.split_at_checked(len) else {
        return None;
    };
    let data = match *bytes {
        [b0] => b0 as u32,
        [b0, b1] => u16::from_le_bytes([b0, b1]) as u32,
        [b0, b1, b2, b3] => u32::from_le_bytes([b0, b1, b2, b3]),
        _ => 0,
    };
    Some((
        Item {
            prefix: *prefix,
            data,
        },
        after,
    ))
}

/// The main items that carry the fields of a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportKind {
    /// [`INPUT`] items.
    Input,
    /// [`FEATURE`] items.
    Feature,
}

impl ReportKind {
    const fn prefix(self) -> u8 {
        match self {
            Self::Input => INPUT,
            Self::Feature => FEATURE,
        }
    }
}

/// The length in bytes of report `id` of `kind` as `descriptor` declares it, the report ID byte
/// included: the Report Size x Report Count bits of each main item of `kind` under Report ID `id`,
/// rounded up to whole bytes. Constant (padding) items count.
///
/// `None` when no such item is under Report ID `id`, when `id` is 0 (reserved: a report without an
/// ID has no ID byte), when the descriptor ends inside an item, or when it has a Push or Pop item,
/// whose saved global state this does not follow.
#[must_use]
pub const fn declared_report_len(descriptor: &[u8], kind: ReportKind, id: u8) -> Option<usize> {
    if id == 0 {
        return None;
    }
    let main = kind.prefix();
    let (mut size, mut count, mut current) = (0_u64, 0_u64, 0_u32);
    let mut bits: Option<u64> = None;
    let mut rest = descriptor;
    while !rest.is_empty() {
        let Some((item, after)) = split_item(rest) else {
            return None;
        };
        rest = after;
        if item.is(PUSH) || item.is(POP) {
            return None;
        }
        if item.is(REPORT_SIZE) {
            size = item.data as u64;
        }
        if item.is(REPORT_COUNT) {
            count = item.data as u64;
        }
        if item.is(REPORT_ID) {
            current = item.data;
        }
        if item.is(main) && current == id as u32 {
            let so_far = match bits {
                Some(so_far) => so_far,
                None => 0,
            };
            bits = Some(so_far.saturating_add(size.saturating_mul(count)));
        }
    }
    match bits {
        Some(bits) => Some(1 + bits.div_ceil(8) as usize),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_short_and_long_items() {
        #[rustfmt::skip]
        let d = [
            END_COLLECTION,
            REPORT_ID, 0x05,
            REPORT_COUNT_2, 0x00, 0x01,
            LOGICAL_MAXIMUM_3, 0xff, 0xff, 0x00, 0x00,
            LONG_ITEM, 0x02, 0x10, 0xaa, 0xbb,
            INPUT, 0x02,
        ];
        let mut read = [(0, 0); 6];
        let mut rest = &d[..];
        for slot in &mut read {
            let (item, after) = split_item(rest).unwrap();
            *slot = (item.prefix, item.data);
            rest = after;
        }
        assert_eq!(rest, []);
        assert_eq!(split_item(rest), None);
        assert_eq!(
            read,
            [
                (END_COLLECTION, 0),
                (REPORT_ID, 5),
                (REPORT_COUNT_2, 256),
                (LOGICAL_MAXIMUM_3, 0xffff),
                (LONG_ITEM, 0),
                (INPUT, 2),
            ]
        );
        let count = Item {
            prefix: REPORT_COUNT_2,
            data: 256,
        };
        assert!(count.is(REPORT_COUNT));
        assert!(!count.is(REPORT_SIZE));
    }

    #[test]
    fn truncated_items_are_rejected() {
        assert_eq!(split_item(&[LOGICAL_MAXIMUM_2, 0x01]), None);
        assert_eq!(split_item(&[LOGICAL_MAXIMUM_3, 0x01, 0x02, 0x03]), None);
        assert_eq!(split_item(&[LONG_ITEM, 0x03, 0x10, 0xaa, 0xbb]), None);
        assert_eq!(split_item(&[LONG_ITEM, 0x00]), None);
    }

    /// Report 1: a 1-bit field, 7 padding bits and a 16-bit field (Input), and 3 bits (Feature).
    /// Report 2: two bytes (Input).
    #[rustfmt::skip]
    const DESCRIPTOR: [u8; 30] = [
        REPORT_ID, 0x01,
        REPORT_SIZE, 0x01, REPORT_COUNT, 0x01, INPUT, 0x02,
        REPORT_COUNT, 0x07, INPUT, 0x03,
        REPORT_SIZE, 0x10, REPORT_COUNT, 0x01, INPUT, 0x02,
        REPORT_SIZE, 0x03, FEATURE, 0x02,
        REPORT_ID, 0x02,
        REPORT_SIZE, 0x08, REPORT_COUNT, 0x02, INPUT, 0x02,
    ];

    #[test]
    fn report_lengths_add_every_field_of_the_report() {
        let len = |kind, id| declared_report_len(&DESCRIPTOR, kind, id);
        assert_eq!(len(ReportKind::Input, 1), Some(4));
        assert_eq!(len(ReportKind::Feature, 1), Some(2));
        assert_eq!(len(ReportKind::Input, 2), Some(3));
        assert_eq!(len(ReportKind::Feature, 2), None);
        assert_eq!(len(ReportKind::Input, 3), None);
        assert_eq!(len(ReportKind::Input, 0), None);
    }

    #[test]
    fn report_lengths_refuse_what_they_cannot_follow() {
        let mut truncated = DESCRIPTOR;
        truncated[28] = REPORT_COUNT_2;
        assert_eq!(declared_report_len(&truncated, ReportKind::Input, 1), None);
        for global in [PUSH, POP] {
            let mut stacked = DESCRIPTOR;
            stacked[12] = global;
            stacked[13] = END_COLLECTION;
            assert_eq!(declared_report_len(&stacked, ReportKind::Input, 1), None);
        }
    }
}
