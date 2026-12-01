//! Replays `fixtures/descriptors.txt`: static facts, struct layouts, the HQA reference blob, and the
//! descriptor / attribute IOCTLs for 8 device configurations x 4 buffer sizes.
//!
//! The device's identity is static, the Bluetooth Magic Trackpad 2: the configurations of another
//! identity are counted as removed, and the port answers a device C had no product ID for (not yet
//! started, or after `PrepareHardware` zeroed it: HF-B30) as C answered the started trackpad.

use super::common;
use amtptp_core::hid::hidport::HID_DEVICE_ATTRIBUTES_WRITTEN_LEN;

use super::model::{completed, device, upper};
use amtptp_usb_bt::bluetooth as core_;
use amtptp_usb_bt::bluetooth::io::dispatch_internal_ioctl;
use amtptp_usb_bt::wellspring::input::MT2_FINGER_LEN;
use common::*;

use amtptp_core::hid::common::{MAX_FINGERS, PTP_COLLECTION_WINDOWS};
use amtptp_core::hid::descriptor::{
    FINGER_COLLECTION_U32_ID_LEN, FINGER_SEPARATOR_LEN, GLOBAL_RESET, TOUCHPAD_TLC_HEADER_LEN,
};
use amtptp_core::hid::feature::{
    DEVICE_CAPS_REPORT_LEN, HQA_BLOB, HQA_REPORT_LEN, INPUT_MODE_REPORT_LEN, SELECTIVE_REPORT_LEN,
};
use amtptp_core::hid::hidport::{
    HID_DEVICE_ATTRIBUTES_LEN, HID_XFER_PACKET_LEN, HidDeviceAttributes,
};
use amtptp_core::hid::input::{PTP_CONTACT_LEN, PTP_REPORT_LEN, PtpContact, PtpReport};
use amtptp_core::hid::ioctl;

const TOTAL: usize = 99;
const REMOVED_IDENTITY: &str =
    "removed: a device other than the Bluetooth Magic Trackpad 2 (the identity is static now)";
const STATIC_IDENTITY: &str =
    "static identity: answered as the started trackpad (C had no product ID yet, or HF-B30)";
const C_REPORT_DESCRIPTOR_LEN: usize = 493;
const REPORT_DESCRIPTOR_DELTA: usize = core_::REPORT_DESCRIPTOR.len() - C_REPORT_DESCRIPTOR_LEN;

fn to_legacy_c(bytes: &[u8]) -> Vec<u8> {
    let step = FINGER_COLLECTION_U32_ID_LEN + FINGER_SEPARATOR_LEN;
    let f3_reset = TOUCHPAD_TLC_HEADER_LEN
        + 2 * step
        + (FINGER_COLLECTION_U32_ID_LEN - 1 - GLOBAL_RESET.len());
    let f5_reset = TOUCHPAD_TLC_HEADER_LEN
        + 4 * step
        + (FINGER_COLLECTION_U32_ID_LEN - 1 - GLOBAL_RESET.len());
    let tail_start =
        TOUCHPAD_TLC_HEADER_LEN + 5 * FINGER_COLLECTION_U32_ID_LEN + 4 * FINGER_SEPARATOR_LEN;
    let scan_time_reset = tail_start + 21;
    let input_mode_max_offset = tail_start + 88 + 17;
    assert_eq!(bytes[input_mode_max_offset], PTP_COLLECTION_WINDOWS);

    let mut out = Vec::with_capacity(C_REPORT_DESCRIPTOR_LEN);
    out.extend_from_slice(&bytes[..f3_reset]);
    out.extend_from_slice(&bytes[f3_reset + 6..f5_reset]);
    out.extend_from_slice(&bytes[f5_reset + 6..scan_time_reset]);
    out.extend_from_slice(&bytes[scan_time_reset + 6..input_mode_max_offset]);
    out.push(MAX_FINGERS);
    out.extend_from_slice(&bytes[input_mode_max_offset + 1..]);
    out
}

/// Value of a `facts` / `layout` key in the Rust port, or `None` for keys that describe private C
/// layout the port does not mirror.
fn port_value(key: &str) -> Option<i128> {
    // Distinct field values to locate offsets in the encoders.
    let attrs = HidDeviceAttributes {
        vendor_id: 0x1111,
        product_id: 0x2222,
        version_number: 0x3333,
    }
    .to_bytes();
    let find = |bytes: &[u8], needle: &[u8]| {
        bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p as i128)
    };
    let mut report = PtpReport {
        scan_time: 0x4455,
        contact_count: 0x66,
        is_button_clicked: 0x77,
        ..PtpReport::EMPTY
    };
    report.contacts[0] = PtpContact {
        confidence: true,
        tip_switch: false,
        contact_id: 0x8899_AABB,
        x: 0xCCDD,
        y: 0xEEF0,
    };
    let rb = report.to_bytes();
    let contact = &rb[1..=PTP_CONTACT_LEN];
    let v: i128 = match key {
        "sizeof_PTP_REPORT" => PTP_REPORT_LEN as i128,
        "sizeof_PTP_CONTACT" => PTP_CONTACT_LEN as i128,
        "sizeof_HID_XFER_PACKET" => HID_XFER_PACKET_LEN as i128,
        "sizeof_HID_DESCRIPTOR" => core_::HID_DESCRIPTOR.len() as i128,
        "sizeof_HID_DEVICE_ATTRIBUTES" => HID_DEVICE_ATTRIBUTES_LEN as i128,
        "sizeof_report_descriptor" => core_::REPORT_DESCRIPTOR.len() as i128,
        "PTP_LIST_POOL_TAG" => i128::from(core_::config::READ_BUFFER_POOL_TAG),
        "REPORT_BUFFER_SIZE" => core_::REPORT_BUFFER_SIZE as i128,
        "HID_XFER_PACKET_SIZE" => core_::HID_XFER_PACKET_SIZE as i128,
        "IOCTL_HID_GET_DEVICE_DESCRIPTOR" => i128::from(ioctl::IOCTL_HID_GET_DEVICE_DESCRIPTOR),
        "IOCTL_HID_GET_REPORT_DESCRIPTOR" => i128::from(ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR),
        "IOCTL_HID_READ_REPORT" => i128::from(ioctl::IOCTL_HID_READ_REPORT),
        "IOCTL_HID_WRITE_REPORT" => i128::from(ioctl::IOCTL_HID_WRITE_REPORT),
        "IOCTL_HID_GET_STRING" => i128::from(ioctl::IOCTL_HID_GET_STRING),
        "IOCTL_HID_ACTIVATE_DEVICE" => i128::from(ioctl::IOCTL_HID_ACTIVATE_DEVICE),
        "IOCTL_HID_DEACTIVATE_DEVICE" => i128::from(ioctl::IOCTL_HID_DEACTIVATE_DEVICE),
        "IOCTL_HID_GET_DEVICE_ATTRIBUTES" => i128::from(ioctl::IOCTL_HID_GET_DEVICE_ATTRIBUTES),
        "IOCTL_HID_SEND_IDLE_NOTIFICATION_REQUEST" => {
            i128::from(ioctl::IOCTL_HID_SEND_IDLE_NOTIFICATION_REQUEST)
        }
        "IOCTL_HID_SET_FEATURE" => i128::from(ioctl::IOCTL_HID_SET_FEATURE),
        "IOCTL_HID_GET_FEATURE" => i128::from(ioctl::IOCTL_HID_GET_FEATURE),
        "IOCTL_UMDF_HID_SET_OUTPUT_REPORT" => i128::from(ioctl::IOCTL_UMDF_HID_SET_OUTPUT_REPORT),
        "IOCTL_UMDF_HID_GET_INPUT_REPORT" => i128::from(ioctl::IOCTL_UMDF_HID_GET_INPUT_REPORT),
        "IOCTL_UMDF_HID_GET_FEATURE" => i128::from(ioctl::IOCTL_UMDF_HID_GET_FEATURE),
        "IOCTL_UMDF_HID_SET_FEATURE" => i128::from(ioctl::IOCTL_UMDF_HID_SET_FEATURE),
        "IOCTL_HID_GET_INPUT_REPORT" => i128::from(ioctl::IOCTL_HID_GET_INPUT_REPORT),
        "IOCTL_HID_SET_OUTPUT_REPORT" => i128::from(ioctl::IOCTL_HID_SET_OUTPUT_REPORT),
        "IOCTL_HID_GET_INDEXED_STRING" => i128::from(ioctl::IOCTL_HID_GET_INDEXED_STRING),
        // HID_OUT_CTL_CODE(102); not in ptp-hid because no driver handles it.
        "IOCTL_GET_PHYSICAL_DESCRIPTOR" => i128::from(ioctl::hid_out_ctl_code(102)),
        "off_HID_XFER_PACKET_reportBuffer" => core_::XFER_REPORT_BUFFER_OFFSET as i128,
        "off_HID_XFER_PACKET_reportBufferLen" => core_::XFER_REPORT_BUFFER_LEN_OFFSET as i128,
        "off_HID_XFER_PACKET_reportId" => core_::XFER_REPORT_ID_OFFSET as i128,
        "off_HID_DEVICE_ATTRIBUTES_Size" => find(&attrs, &32_u32.to_le_bytes())?,
        "off_HID_DEVICE_ATTRIBUTES_VendorID" => find(&attrs, &[0x11, 0x11])?,
        "off_HID_DEVICE_ATTRIBUTES_ProductID" => find(&attrs, &[0x22, 0x22])?,
        "off_HID_DEVICE_ATTRIBUTES_VersionNumber" => find(&attrs, &[0x33, 0x33])?,
        "off_HID_DEVICE_ATTRIBUTES_Reserved" => HID_DEVICE_ATTRIBUTES_WRITTEN_LEN as i128,
        "off_PTP_REPORT_ReportID" => find(&rb, &[0x05])?,
        "off_PTP_REPORT_Contacts" => find(&rb, &[0x01, 0xBB])?,
        "off_PTP_REPORT_ScanTime" => find(&rb, &[0x55, 0x44])?,
        "off_PTP_REPORT_ContactCount" => find(&rb, &[0x66])?,
        "off_PTP_REPORT_IsButtonClicked" => find(&rb, &[0x77])?,
        "off_PTP_CONTACT_ContactID" => find(contact, &[0xBB, 0xAA, 0x99, 0x88])?,
        "off_PTP_CONTACT_X" => find(contact, &[0xDD, 0xCC])?,
        "off_PTP_CONTACT_Y" => find(contact, &[0xF0, 0xEE])?,
        "sizeof_TRACKPAD_FINGER_TYPE5" => MT2_FINGER_LEN as i128,
        "sizeof_PTP_DEVICE_CAPS_FEATURE_REPORT" => DEVICE_CAPS_REPORT_LEN as i128,
        "sizeof_PTP_DEVICE_HQA_CERTIFICATION_REPORT" => HQA_REPORT_LEN as i128,
        "sizeof_PTP_DEVICE_INPUT_MODE_REPORT" => INPUT_MODE_REPORT_LEN as i128,
        "sizeof_PTP_DEVICE_SELECTIVE_REPORT_MODE_REPORT" => SELECTIVE_REPORT_LEN as i128,
        _ => return None,
    };
    Some(v)
}

/// Keys that describe private C layout (the Rust context layout is free, spec 3.1), or the undocumented
/// structures of the HIDCLASS detour, which the port removed (the data source replaces it).
fn is_unmirrored(key: &str) -> bool {
    is_removed_detour_layout(key) || is_private_layout(key)
}

/// The detour's layout: `DRIVER_EXTENSION`, `IO_CLIENT_EXTENSION`, `HIDCLASS_DRIVER_EXTENSION` and
/// the major-function indexes it patched.
fn is_removed_detour_layout(key: &str) -> bool {
    key.starts_with("off_HIDCLASS_DRIVER_EXTENSION_")
        || matches!(
            key,
            "off_DRIVER_EXTENSION_EXT_IoClientExtension"
                | "off_IO_CLIENT_EXTENSION_ClientIdentificationAddress"
                | "sizeof_HIDCLASS_DRIVER_EXTENSION"
                | "IRP_MJ_INTERNAL_DEVICE_CONTROL"
                | "IRP_MJ_MAXIMUM_FUNCTION"
        )
}

fn is_private_layout(key: &str) -> bool {
    key.starts_with("off_DEVICE_CONTEXT_")
        || key.starts_with("off_WORKER_REQUEST_CONTEXT_")
        || key.starts_with("off_QUEUE_CONTEXT_")
        || matches!(
            key,
            "sizeof_DEVICE_CONTEXT"
                | "sizeof_WORKER_REQUEST_CONTEXT"
                | "sizeof_QUEUE_CONTEXT"
                | "sizeof_BCM5974_PARAM"
        )
}

fn check_keys(r: &Rec, checked: &mut usize, unmirrored: &mut usize) {
    for (k, v) in r.fields.iter().skip(1) {
        if k == "sizeof_report_descriptor" {
            assert_eq!(num(v), C_REPORT_DESCRIPTOR_LEN as i128, "{}: {k}", r.case());
            assert_eq!(
                port_value(k),
                Some((C_REPORT_DESCRIPTOR_LEN + REPORT_DESCRIPTOR_DELTA) as i128)
            );
            *checked += 1;
        } else if let Some(p) = port_value(k) {
            assert_eq!(p, num(v), "{}: {k}", r.case());
            *checked += 1;
        } else {
            assert!(is_unmirrored(k), "{}: unexpected key {k}", r.case());
            *unmirrored += 1;
        }
    }
}

#[test]
fn replay_descriptors() {
    let recs = load("descriptors.txt");
    assert_eq!(recs.len(), TOTAL);
    let mut tally = Tally::default();
    let (mut checked, mut unmirrored) = (0, 0);
    for r in &recs {
        match r.case() {
            "facts" | "layout" => {
                check_keys(r, &mut checked, &mut unmirrored);
                tally.add("static facts/layout");
            }
            "hqa_blob_reference" => {
                assert_eq!(r.bytes("bytes"), HQA_BLOB);
                tally.add("static facts/layout");
            }
            case if !is_bluetooth_trackpad(r) => {
                assert!(!case.starts_with("desc-bt-"), "{case}");
                tally.add(REMOVED_IDENTITY);
            }
            case if state_identity(r.get("st_in")) == (0, 0) => {
                // `desc-<configuration>-<request>`: C's record of the started trackpad.
                let (_, request) = case
                    .strip_prefix("desc-")
                    .and_then(|rest| rest.split_once('-'))
                    .expect("desc-<configuration>-<request>");
                let started = recs
                    .iter()
                    .find(|x| x.case() == format!("desc-bt-{request}"))
                    .expect("the started trackpad's record");
                replay_ioctl(r, started);
                tally.add(STATIC_IDENTITY);
            }
            _ => {
                replay_ioctl(r, r);
                let s = status(r.get("status"));
                tally.add(if s == 0xC000_0023_u32 as i32 {
                    "framework status (stub model, README 5)"
                } else {
                    "driver-decided"
                });
            }
        }
    }
    // Private C layout: 22 DEVICE_CONTEXT offsets + 2 + 2 context offsets + 4 private sizes + 5
    // HIDCLASS members. The removed detour: 4 offsets and sizes + 2 major-function indexes.
    assert_eq!(
        unmirrored,
        35 + 6,
        "keys not mirrored (private C layout, removed detour)"
    );
    assert_eq!(
        checked,
        28 + 27 - 6,
        "keys checked against the port (facts + layout)"
    );
    let total = tally.assert(&[
        ("static facts/layout", 3),
        ("driver-decided", 6),
        ("framework status (stub model, README 5)", 6),
        (REMOVED_IDENTITY, 60),
        (STATIC_IDENTITY, 24),
    ]);
    assert_eq!(total, TOTAL);
}

/// Replays the IOCTL of `r` on its state, and checks the outcome against `want`, a record of
/// the same IOCTL and output length.
fn replay_ioctl(r: &Rec, want: &Rec) {
    assert_eq!(
        (r.get("ioctl"), r.get("outlen")),
        (want.get("ioctl"), want.get("outlen"))
    );
    let state = core_::DeviceState::with(&parse_state(r.get("st_in")));
    let code = r.num("ioctl") as u32;
    let c_outlen = r.num("outlen") as usize;
    let outlen = if code == ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR
        && (C_REPORT_DESCRIPTOR_LEN - 1..=C_REPORT_DESCRIPTOR_LEN).contains(&c_outlen)
    {
        c_outlen + REPORT_DESCRIPTOR_DELTA
    } else {
        c_outlen
    };
    let mut m = device();
    let req = upper(&mut m, outlen, 0xCC);
    dispatch_internal_ioctl(&mut m, &state, req, outlen, 0, code);
    let (s, info) = completed(&m, req).expect("completed");
    let output = &m.fw.uppers[&req].output;
    assert_eq!(st(s), want.get("status"), "{}", r.case());
    let expected_info = if s == 0 && code == ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR {
        want.num("info") + REPORT_DESCRIPTOR_DELTA as i128
    } else {
        want.num("info")
    };
    assert_eq!(info as i128, expected_info, "{}", r.case());
    let mut expected = want.bytes("out");
    match (s, code) {
        (0, ioctl::IOCTL_HID_GET_DEVICE_ATTRIBUTES) => {
            expected[10..32].fill(0);
            assert_eq!(*output, expected, "{}", r.case());
        }
        (0, ioctl::IOCTL_HID_GET_DEVICE_DESCRIPTOR) => {
            assert_eq!(&output[..9], &core_::HID_DESCRIPTOR, "{}", r.case());
            expected[7..9].copy_from_slice(&(core_::REPORT_DESCRIPTOR.len() as u16).to_le_bytes());
            assert_eq!(*output, expected, "{}", r.case());
        }
        (0, ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR) => {
            let n = core_::REPORT_DESCRIPTOR.len();
            assert_eq!(&output[..n], &core_::REPORT_DESCRIPTOR, "{}", r.case());
            assert_eq!(
                to_legacy_c(&output[..n]),
                expected[..C_REPORT_DESCRIPTOR_LEN],
                "{}",
                r.case()
            );
            assert!(
                output[n..].iter().all(|&b| b == 0xCC)
                    && expected[C_REPORT_DESCRIPTOR_LEN..]
                        .iter()
                        .all(|&b| b == 0xCC),
                "{}",
                r.case()
            );
        }
        (_, ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR) if outlen != c_outlen => {
            assert!(output.iter().all(|&b| b == 0xCC), "{}", r.case());
        }
        _ => {
            assert_eq!(*output, expected, "{}", r.case());
        }
    }
    let expected_ev: Vec<String> = events(want)
        .into_iter()
        .map(|ev| {
            if code == ioctl::IOCTL_HID_GET_REPORT_DESCRIPTOR {
                ev.replace("len=493", "len=511")
                    .replace("info=493", "info=511")
            } else {
                ev
            }
        })
        .collect();
    assert_eq!(
        port_calls(&m.fw.calls),
        c_calls(&expected_ev),
        "{}",
        r.case()
    );
    assert_eq!(
        state.snapshot(),
        parse_state(r.get("st_in")),
        "state unchanged"
    );
}
