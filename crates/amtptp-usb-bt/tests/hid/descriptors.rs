//! Descriptor and layout verification tests:
//! - verifies that every generated report descriptor matches the legacy C fixtures byte for byte once
//!   the four intentional HID conformance fixes are accounted for; the `UsbUm` ones are the shipped
//!   descriptors of the USB driver's `CONFIG_TABLE` rows that took them over;
//! - pins which C oracle, if any, checks each `CONFIG_TABLE` row;
//! - verifies that walking the HID item stream produces zero global-state unit/physical-maximum leaks
//!   across finger collections, Scan Time, Contact Count, Button, and Feature TLCs;
//! - verifies `HID_DESCRIPTOR`, `HQA_BLOB`, and C struct sizes.

mod hashes;

use std::collections::BTreeMap;

#[path = "../../../amtptp-core/tests/support/legacy_descriptor.rs"]
mod legacy_descriptor;
use legacy_descriptor::{undo_shared_fixes, undo_spi_contact_id_fix};

use amtptp_core::hid::common::PTP_COLLECTION_WINDOWS;
use amtptp_core::hid::descriptor::{
    Axes, FINGER_COLLECTION_SPI_LEN, REPORT_DESCRIPTOR_SPI_LEN, TlcUsage, report_descriptor_spi,
};
use amtptp_core::hid::feature::{
    DEVICE_CAPS_REPORT_LEN, HQA_BLOB, HQA_REPORT_LEN, INPUT_MODE_REPORT_LEN,
    SELECTIVE_REPORT_DEVICE_MODE_STRUCT_LEN, SELECTIVE_REPORT_LEN,
};
use amtptp_core::hid::hidport::{HID_DESCRIPTOR_SPI, hid_descriptor};
use amtptp_core::hid::input::{SPI_PTP_CONTACT_LEN, SPI_PTP_REPORT_LEN};
use amtptp_core::hid::item::{
    BEGIN_COLLECTION, END_COLLECTION, FEATURE, INPUT, LOGICAL_MAXIMUM, LOGICAL_MAXIMUM_2,
    LOGICAL_MAXIMUM_3, LOGICAL_MINIMUM, PHYSICAL_MAXIMUM, PHYSICAL_MAXIMUM_2, PHYSICAL_MAXIMUM_3,
    REPORT_COUNT, REPORT_COUNT_2, REPORT_ID, REPORT_SIZE, UNIT, UNIT_2, UNIT_EXPONENT, USAGE,
    USAGE_PAGE, USAGE_PAGE_1,
};
use amtptp_usb_bt::ptp::descriptor::{
    FINGER_COLLECTION_U32_ID_LEN, HID_DESCRIPTOR_U32_ID, REPORT_DESCRIPTOR_U32_ID_LEN,
    report_descriptor_u32_id,
};
use amtptp_usb_bt::ptp::report::{PTP_CONTACT_LEN, PTP_REPORT_LEN};
use amtptp_usb_bt::usb::config::{CONFIG_TABLE, UsbModel, config_for_pid};
use amtptp_usb_bt::wellspring::config::MAGIC_TRACKPAD_2_PID;

// ---- per-family axis values (crosscut spec A4) for the km, flt and spi comparisons ----

const fn axes(
    x_logical_max: u16,
    x_physical_max: u16,
    y_physical_max: u16,
    y_logical_max: u16,
) -> Axes {
    Axes {
        x_logical_max,
        x_physical_max,
        y_physical_max,
        y_logical_max,
    }
}

const MAGIC_TRACKPAD2: Axes = axes(7612, 1600, 1149, 5065);
const WELLSPRING_T2: Axes = axes(20000, 1300, 850, 12000);
const SPI_SERIES1: Axes = axes(10666, 1118, 711, 7855);
const SPI_SERIES2: Axes = axes(10030, 1064, 773, 6880);
const SPI_SERIES3_13: Axes = axes(12992, 1352, 836, 7855);
const SPI_SERIES3_15: Axes = axes(15432, 1584, 992, 9446);

// Built in const/static context, exactly as a core crate would.
static KM_T2: [u8; REPORT_DESCRIPTOR_U32_ID_LEN] = report_descriptor_u32_id(WELLSPRING_T2);
static FLT_MT2: [u8; REPORT_DESCRIPTOR_U32_ID_LEN] = report_descriptor_u32_id(MAGIC_TRACKPAD2);
const SPI_S1: [u8; REPORT_DESCRIPTOR_SPI_LEN] =
    report_descriptor_spi(TlcUsage::TouchPad, SPI_SERIES1);

/// The `UsbUm` descriptors, each with a product ID that C served it to (usbum.md 8.3): the USB
/// driver's row for that ID ships it. `AmtPtp7a` is named by WS7A's 0x0259, an alias of the 0x0252
/// row: C gave 0x0252 (WS5A) `AmtPtp5`, whose range is smaller than its input (usbum B18), and the
/// row has the WS7A geometry instead.
const UM_ROWS: [(u16, &str); 6] = [
    (0x0236, "AmtPtp3ReportDescriptor"),
    (0x0245, "AmtPtp5ReportDescriptor"),
    (0x024c, "AmtPtp6ReportDescriptor"),
    (0x0259, "AmtPtp7aReportDescriptor"),
    (0x0290, "AmtPtp8ReportDescriptor"),
    (MAGIC_TRACKPAD_2_PID, "AmtPtpMt2ReportDescriptor"),
];

/// The rows of C's `UsbKm` table: the T2 rows and the fallback (`config_row` in
/// tests/usb/fixtures/descriptors.txt). The USB replays compare them with C's records (`in_c_table`).
/// The other rows were not in that table: C's `UsbKm` answered their product IDs with the fallback.
const USB_KM_ROWS: [u16; 5] = [0xffff, 0x027a, 0x027b, 0x027c, 0x027d];

/// The rows no C descriptor checks: WS9 (0x0272), which C served `AmtPtp8` with a range smaller than
/// its input (usbum B18). [`ws9_is_the_ws8_descriptor_with_its_own_range`] pins it to the WS8 row.
const NO_C_ORACLE_ROWS: [u16; 1] = [0x0272];

/// The descriptor the USB driver ships for `pid`.
fn shipped(pid: u16) -> &'static [u8; REPORT_DESCRIPTOR_U32_ID_LEN] {
    &config_for_pid(pid).descriptor
}

/// One parsed fixture file: named byte entries plus the `sizeof` key/value pairs.
struct Fixture {
    entries: BTreeMap<String, Vec<u8>>,
    sizes: BTreeMap<String, usize>,
}

/// Parses the fixture format (see `cmp.py`): `<name> len=<n>` starts an entry, hex bytes follow until the
/// next entry or a `sizeof` line. Asserts that every entry has exactly the declared number of bytes.
fn parse(text: &str) -> Fixture {
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut declared: BTreeMap<String, usize> = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("sizeof") {
            current = None;
            for kv in rest.split_whitespace() {
                let (k, v) = kv.split_once('=').expect("sizeof key=value");
                sizes.insert(k.to_owned(), v.parse().expect("sizeof value"));
            }
            continue;
        }
        let mut words = line.split_whitespace();
        if let (Some(name), Some(len)) = (words.next(), words.next())
            && let Some(len) = len.strip_prefix("len=")
        {
            assert!(words.next().is_none(), "trailing text after {name} len=");
            let name = name.to_owned();
            assert!(
                !entries.contains_key(&name),
                "duplicate fixture entry {name}"
            );
            declared.insert(name.clone(), len.parse().expect("len value"));
            entries.insert(name.clone(), Vec::new());
            current = Some(name);
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let name = current.as_ref().expect("hex bytes outside an entry");
        let bytes = entries.get_mut(name).expect("entry");
        for tok in line.split_whitespace() {
            assert_eq!(tok.len(), 2, "bad hex token {tok:?} in {name}");
            bytes.push(u8::from_str_radix(tok, 16).expect("hex byte"));
        }
    }
    for (name, bytes) in &entries {
        assert_eq!(
            bytes.len(),
            declared[name],
            "{name}: parsed byte count != len="
        );
    }
    Fixture { entries, sizes }
}

fn um() -> Fixture {
    parse(include_str!("fixtures/um.txt"))
}
fn km() -> Fixture {
    parse(include_str!("fixtures/km.txt"))
}
fn spi() -> Fixture {
    parse(include_str!("fixtures/spi.txt"))
}
fn flt() -> Fixture {
    parse(include_str!("fixtures/flt.txt"))
}
fn hqa() -> Fixture {
    parse(include_str!("fixtures/hqa.txt"))
}

/// The 16 descriptors: (fixture file, entry name, Rust builder output downgraded only at the four
/// intentional HID conformance fixes so every other byte is verified against the C fixture).
fn all_sixteen_as_legacy_c() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let spi_pad = |a| to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchPad, a));
    let spi_ts = |a| to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchScreen, a));
    let um_rows = UM_ROWS
        .iter()
        .map(|&(pid, name)| ("um", name, to_legacy_um(shipped(pid))));
    um_rows
        .chain([
            (
                "km",
                "AmtPtpT2ReportDescriptor",
                to_legacy_c_u32(&report_descriptor_u32_id(WELLSPRING_T2)),
            ),
            ("spi", "S1", spi_pad(SPI_SERIES1)),
            ("spi", "S1T", spi_ts(SPI_SERIES1)),
            ("spi", "S2", spi_pad(SPI_SERIES2)),
            ("spi", "S2T", spi_ts(SPI_SERIES2)),
            ("spi", "S3a", spi_pad(SPI_SERIES3_13)),
            ("spi", "S3aT", spi_ts(SPI_SERIES3_13)),
            ("spi", "S3b", spi_pad(SPI_SERIES3_15)),
            ("spi", "S3bT", spi_ts(SPI_SERIES3_15)),
            (
                "flt",
                "PtpReportDescriptorMagicTrackpad2",
                to_legacy_c_u32(&report_descriptor_u32_id(MAGIC_TRACKPAD2)),
            ),
        ])
        .collect()
}

/// Converts a clean 9-byte-contact Rust report descriptor into its legacy C counterpart by undoing
/// the three shared descriptor fixes (finger 3/5 `GLOBAL_RESET`, post-Scan-Time `GLOBAL_RESET`, and
/// `Input Mode` `LOGICAL_MAXIMUM` `3 -> 16`).
fn to_legacy_c_u32(bytes: &[u8]) -> Vec<u8> {
    undo_shared_fixes(bytes, FINGER_COLLECTION_U32_ID_LEN)
}

/// Converts a clean SPI Rust report descriptor into its legacy C counterpart by undoing the SPI
/// `ContactID` logical maximum fix (`4 -> 3`) and the three shared descriptor fixes.
const LEGACY_SETTINGS_TLC: &[u8] = &[
    0x06, 0, 0xff, 9, 1, 0xa1, 1, 0x85, 9, 9, 1, 0x15, 0, 0x26, 0xff, 0, 0x75, 8, 0x95, 3, 0xb1, 2,
    0xc0,
];
fn to_legacy_um(bytes: &[u8]) -> Vec<u8> {
    let mut legacy = to_legacy_c_u32(bytes);
    legacy.extend_from_slice(LEGACY_SETTINGS_TLC);
    legacy
}

fn to_legacy_c_spi(bytes: &[u8]) -> Vec<u8> {
    let mut patched = bytes.to_vec();
    undo_spi_contact_id_fix(&mut patched);
    let mut legacy = undo_shared_fixes(&patched, FINGER_COLLECTION_SPI_LEN);
    legacy.extend_from_slice(LEGACY_SETTINGS_TLC);
    legacy
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y).or_else(|| {
        if a.len() == b.len() {
            None
        } else {
            Some(a.len().min(b.len()))
        }
    })
}

#[test]
fn all_sixteen_descriptors_differ_from_c_only_at_documented_fixes() {
    let files = [("um", um()), ("km", km()), ("spi", spi()), ("flt", flt())];
    let total: usize = files.iter().map(|(_, f)| f.entries.len()).sum();
    assert_eq!(total, 16, "the fixtures must hold exactly 16 descriptors");
    let cases = all_sixteen_as_legacy_c();
    assert_eq!(cases.len(), 16);
    for (file, fixture) in &files {
        let mapped = cases.iter().filter(|(f, _, _)| f == file).count();
        assert_eq!(
            mapped,
            fixture.entries.len(),
            "every {file} entry must be mapped to a builder"
        );
    }
    for (file, name, built_as_c) in &cases {
        let fixture = &files.iter().find(|(f, _)| f == file).expect("file").1;
        let golden = fixture
            .entries
            .get(*name)
            .unwrap_or_else(|| panic!("{file}:{name} missing"));
        assert_eq!(
            first_difference(built_as_c, golden),
            None,
            "{file}:{name}: first differing byte (built len {}, golden len {})",
            built_as_c.len(),
            golden.len()
        );
        assert_eq!(built_as_c, golden, "{file}:{name}");
    }
}

/// Every `CONFIG_TABLE` row is checked by exactly one C oracle, or is listed as checked by none: a
/// new row has to be placed here.
#[test]
fn every_usb_row_has_one_c_oracle_or_is_listed_without_one() {
    let mut class: BTreeMap<u16, Vec<&str>> = BTreeMap::new();
    for (pid, name) in UM_ROWS {
        let row = config_for_pid(pid);
        assert!(row.matches(pid), "{pid:#06x} falls back to the generic row");
        class.entry(row.identification).or_default().push(name);
    }
    for id in USB_KM_ROWS {
        class.entry(id).or_default().push("UsbKm");
    }
    for id in NO_C_ORACLE_ROWS {
        class.entry(id).or_default().push("none");
    }
    let mut rows: Vec<u16> = CONFIG_TABLE.iter().map(|row| row.identification).collect();
    rows.sort_unstable();
    assert_eq!(
        class.keys().copied().collect::<Vec<_>>(),
        rows,
        "the classes cover exactly the rows"
    );
    for row in CONFIG_TABLE {
        let oracles = &class[&row.identification];
        assert_eq!(oracles.len(), 1, "{:#06x}: {oracles:?}", row.identification);
        // The `UsbKm` class is what `in_c_table` (tests/usb) picks: the replays compare those rows,
        // and only those, with C.
        assert_eq!(
            row.minor_tip.is_some(),
            oracles[0] == "UsbKm",
            "{:#06x}",
            row.identification
        );
    }
}

/// The WS9 row has no C descriptor of its own: its descriptor differs from the WS8 row's
/// (`AmtPtp8`, which C served it) only where their sensor ranges do, so it keeps the physical size
/// that `AmtPtp8` pins.
#[test]
fn ws9_is_the_ws8_descriptor_with_its_own_range() {
    let (ws8, ws9) = (config_for_pid(0x0290), config_for_pid(0x0272));
    assert_eq!(ws9.identification, 0x0272);
    let differing =
        |a: &[u8], b: &[u8]| -> Vec<usize> { (0..a.len()).filter(|&i| a[i] != b[i]).collect() };
    let same_size = |row: &UsbModel| report_descriptor_u32_id(row.profile.axes((1, 1)));
    let ranges = differing(&same_size(ws9), &same_size(ws8));
    assert!(!ranges.is_empty(), "WS9's range is not WS8's");
    assert_eq!(differing(&ws9.descriptor, &ws8.descriptor), ranges);
}

#[test]
fn clean_descriptor_lengths_per_driver() {
    assert_eq!(shipped(MAGIC_TRACKPAD_2_PID).len(), 511);
    assert_eq!(KM_T2.len(), 511);
    assert_eq!(FLT_MT2.len(), 511);
    assert_eq!(SPI_S1.len(), 496);
}

#[test]
fn const_and_static_builders_match_fixtures_after_fix_projection() {
    assert_eq!(
        to_legacy_um(shipped(MAGIC_TRACKPAD_2_PID)),
        um().entries["AmtPtpMt2ReportDescriptor"]
    );
    assert_eq!(
        to_legacy_c_u32(&KM_T2),
        km().entries["AmtPtpT2ReportDescriptor"]
    );
    assert_eq!(
        to_legacy_c_u32(&FLT_MT2),
        flt().entries["PtpReportDescriptorMagicTrackpad2"]
    );
    assert_eq!(to_legacy_c_spi(&SPI_S1), spi().entries["S1"]);
}

#[test]
fn hidfilter_is_the_usbum_mt2_prefix() {
    assert_eq!(
        FLT_MT2[..],
        shipped(MAGIC_TRACKPAD_2_PID)[..REPORT_DESCRIPTOR_U32_ID_LEN]
    );
}

#[test]
fn touchscreen_variants_differ_only_at_byte_3() {
    for axes in [SPI_SERIES1, SPI_SERIES2, SPI_SERIES3_13, SPI_SERIES3_15] {
        let pad = report_descriptor_spi(TlcUsage::TouchPad, axes);
        let ts = report_descriptor_spi(TlcUsage::TouchScreen, axes);
        let diffs: Vec<usize> = (0..pad.len()).filter(|&i| pad[i] != ts[i]).collect();
        assert_eq!(diffs, [3]);
        assert_eq!((pad[3], ts[3]), (0x05, 0x04));
    }
}

#[test]
fn hid_descriptors_match_clean_lengths() {
    assert_eq!(
        HID_DESCRIPTOR_U32_ID,
        hid_descriptor(u16::try_from(REPORT_DESCRIPTOR_U32_ID_LEN).expect("u16"))
    );
    assert_eq!(
        HID_DESCRIPTOR_SPI,
        hid_descriptor(u16::try_from(REPORT_DESCRIPTOR_SPI_LEN).expect("u16"))
    );
    assert_eq!(
        HID_DESCRIPTOR_U32_ID,
        [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xff, 0x01]
    );
    assert_eq!(
        HID_DESCRIPTOR_SPI,
        [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xf0, 0x01]
    );
}

#[test]
fn item_stream_has_no_global_state_leaks() {
    fn verify_globals(desc: &[u8]) {
        let mut usage_page: u16 = 0;
        let mut logical_min: i64 = 0;
        let mut logical_max: u64 = 0;
        let mut physical_max: u64 = 0;
        let mut unit_exponent: u8 = 0;
        let mut unit: u32 = 0;
        let mut report_size: u32 = 0;
        let mut report_count: u32 = 0;
        let mut report_id: u8 = 0;
        let mut usages: Vec<u16> = Vec::new();
        let mut saw_input_mode = false;

        let mut i = 0;
        while i < desc.len() {
            let prefix = desc[i];
            let size = match prefix & 3 {
                3 => 4,
                s => s as usize,
            };
            let payload = &desc[i + 1..i + 1 + size];
            match (prefix, payload) {
                (USAGE_PAGE, &[p0]) => usage_page = u16::from(p0),
                (USAGE_PAGE_1, &[p0, p1]) => usage_page = u16::from_le_bytes([p0, p1]),
                (LOGICAL_MINIMUM, &[p0]) => logical_min = i64::from(p0 as i8),
                (LOGICAL_MAXIMUM, &[p0]) => logical_max = u64::from(p0),
                (LOGICAL_MAXIMUM_2, &[p0, p1]) => {
                    logical_max = u64::from(u16::from_le_bytes([p0, p1]));
                }
                (LOGICAL_MAXIMUM_3, &[p0, p1, p2, p3]) => {
                    logical_max = u64::from(u32::from_le_bytes([p0, p1, p2, p3]));
                }
                (PHYSICAL_MAXIMUM, &[p0]) => physical_max = u64::from(p0),
                (PHYSICAL_MAXIMUM_2, &[p0, p1]) => {
                    physical_max = u64::from(u16::from_le_bytes([p0, p1]));
                }
                (PHYSICAL_MAXIMUM_3, &[p0, p1, p2, p3]) => {
                    physical_max = u64::from(u32::from_le_bytes([p0, p1, p2, p3]));
                }
                (UNIT_EXPONENT, &[p0]) => unit_exponent = p0,
                (UNIT, &[p0]) => unit = u32::from(p0),
                (UNIT_2, &[p0, p1]) => unit = u32::from(u16::from_le_bytes([p0, p1])),
                (REPORT_SIZE, &[p0]) => report_size = u32::from(p0),
                (REPORT_COUNT, &[p0]) => report_count = u32::from(p0),
                (REPORT_COUNT_2, &[p0, p1]) => {
                    report_count = u32::from(u16::from_le_bytes([p0, p1]));
                }
                (REPORT_ID, &[p0]) => report_id = p0,
                (USAGE, &[p0]) => usages.push(u16::from(p0)),
                (BEGIN_COLLECTION | END_COLLECTION, &[_]) | (END_COLLECTION, &[]) => {
                    usages.clear();
                }
                (INPUT | FEATURE, &[p0]) => {
                    let is_const = p0 & 0x01 != 0;
                    if is_const {
                        // Constant padding fields also must not carry stale physical/unit globals.
                        assert_eq!(unit, 0, "unit leaked onto const padding");
                        assert_eq!(unit_exponent, 0, "unit_exponent leaked onto const padding");
                        assert_eq!(physical_max, 0, "physical_max leaked onto const padding");
                    } else {
                        for &u in &usages {
                            match (usage_page, u) {
                                // X / Y coordinates: cm (0x11), exponent -2 (0x0e), non-zero physical max
                                (0x01, 0x30 | 0x31) => {
                                    assert_eq!(unit, 0x11);
                                    assert_eq!(unit_exponent, 0x0e);
                                    assert!(physical_max > 0);
                                    assert_eq!(report_size, 16);
                                    assert_eq!(report_count, 1);
                                }
                                // Scan Time: seconds (0x1001), exponent -4 (0x0c), physical max 0xFFFF
                                (0x0d, 0x56) => {
                                    assert_eq!(report_id, 0x05);
                                    assert_eq!(unit, 0x1001);
                                    assert_eq!(unit_exponent, 0x0c);
                                    assert_eq!(physical_max, 0xFFFF);
                                    assert_eq!(logical_max, 0xFFFF);
                                    assert_eq!(report_size, 16);
                                    assert_eq!(report_count, 1);
                                }
                                // Input Mode (Report 0x04): logical range 0..=3, no physical/unit leak
                                (0x0d, 0x52) => {
                                    saw_input_mode = true;
                                    assert_eq!(report_id, 0x04);
                                    assert_eq!(logical_min, 0);
                                    assert_eq!(logical_max, u64::from(PTP_COLLECTION_WINDOWS));
                                    assert_eq!(unit, 0);
                                    assert_eq!(unit_exponent, 0);
                                    assert_eq!(physical_max, 0);
                                }
                                // Every other field must have clean unit=0, exp=0, physical_max=0!
                                other => {
                                    assert_eq!(unit, 0, "unit leaked onto {other:#x?}");
                                    assert_eq!(
                                        unit_exponent, 0,
                                        "unit_exponent leaked onto {other:#x?}"
                                    );
                                    assert_eq!(
                                        physical_max, 0,
                                        "physical_max leaked onto {other:#x?}"
                                    );
                                }
                            }
                        }
                    }
                    usages.clear();
                }
                other => panic!("unexpected HID item {other:#04x?} at {i}"),
            }
            i += 1 + size;
        }
        assert!(saw_input_mode);
    }

    for (pid, _) in UM_ROWS {
        verify_globals(shipped(pid));
    }
    verify_globals(&KM_T2);
    verify_globals(&FLT_MT2);
    verify_globals(&SPI_S1);
    verify_globals(&report_descriptor_spi(
        TlcUsage::TouchScreen,
        SPI_SERIES3_15,
    ));
}

#[test]
fn hqa_blob_matches_fixture() {
    let f = hqa();
    assert_eq!(f.entries.len(), 1);
    assert_eq!(f.entries["DEFAULT_PTP_HQA_BLOB"][..], HQA_BLOB[..]);
}

#[test]
fn c_struct_sizes_match_the_c_harness() {
    // `sizeof` lines printed by the C harness for each driver's own headers.
    let um = um().sizes;
    assert_eq!(um["PTP_CONTACT"], PTP_CONTACT_LEN);
    assert_eq!(um["PTP_REPORT"], PTP_REPORT_LEN);
    assert_eq!(um["SEL"], SELECTIVE_REPORT_LEN); // UsbUm: {ReportID, bits}
    assert_eq!(um["UMAPP"], 4);
    assert_eq!(um["CAPS"], DEVICE_CAPS_REPORT_LEN);
    assert_eq!(um["HQA"], HQA_REPORT_LEN);
    let km = km().sizes;
    assert_eq!(km["PTP_CONTACT"], PTP_CONTACT_LEN);
    assert_eq!(km["PTP_REPORT"], PTP_REPORT_LEN);
    assert_eq!(km["SEL"], SELECTIVE_REPORT_DEVICE_MODE_STRUCT_LEN); // UsbKm: {ReportID, DeviceMode, bits}
    assert_eq!(km["UMAPP"], 4);
    let spi = spi().sizes;
    assert_eq!(spi["PTP_CONTACT"], SPI_PTP_CONTACT_LEN);
    assert_eq!(spi["PTP_REPORT"], SPI_PTP_REPORT_LEN);
    assert_eq!(spi["SEL"], SELECTIVE_REPORT_DEVICE_MODE_STRUCT_LEN); // SpiKm: {ReportID, DeviceMode, bits}
    assert_eq!(spi["UMAPP"], 4);
    assert_eq!(INPUT_MODE_REPORT_LEN, 2);
}
