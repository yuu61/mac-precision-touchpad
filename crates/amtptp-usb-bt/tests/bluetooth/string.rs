//! `IOCTL_HID_GET_STRING`: answered from the strings read from the data source, the string and its
//! NUL in UTF-16LE (`hid_string`).

use super::common::INFO_IN;
use super::model::{Bt, completed, device, hid_strings, upper};
use amtptp_core::hid::ioctl::IOCTL_HID_GET_STRING;
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_STATE, STATUS_NOT_SUPPORTED,
};
use amtptp_usb_bt::bluetooth::DeviceState;
use amtptp_usb_bt::bluetooth::io::dispatch_internal_ioctl;

/// A device whose source gave `strings` (`None`: not opened yet).
fn with_strings(strings: Option<[&str; 3]>) -> Bt {
    let mut m = device();
    m.ext.strings =
        strings.map(|[manufacturer, product, serial]| hid_strings(manufacturer, product, serial));
    m
}

/// Sends a `GET_STRING` for `type3` with an output buffer of `out_len` bytes: its completion and
/// output buffer.
fn get_string(m: &mut Bt, type3: usize, out_len: usize) -> (Option<(NtStatus, usize)>, Vec<u8>) {
    let state = DeviceState::new();
    let request = upper(m, out_len, 0xCC);
    m.ext.string_request = type3;
    dispatch_internal_ioctl(m, &state, request, out_len, 0, IOCTL_HID_GET_STRING);
    (completed(m, request), m.fw.uppers[&request].output.clone())
}

/// `text` and its NUL in UTF-16LE.
fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Each string ID gets its string and one NUL, whatever the language; `Information` is their
/// length in bytes.
#[test]
fn each_id_gets_its_string_and_one_nul() {
    let mut m = with_strings(Some(["Maker", "Pad \u{e9}", "TESTSERIAL01"]));
    for (id, text) in [
        (0x0E, "Maker"),
        (0x0F, "Pad \u{e9}"),
        (0x10, "TESTSERIAL01"),
    ] {
        for language in [0, 0x0409, 0x0411] {
            let (done, output) = get_string(&mut m, (language << 16) | id, 64);
            let want = utf16le(text);
            assert_eq!(done, Some((0, want.len())), "{id:#x} {language:#x}");
            assert_eq!(output[..want.len()], want);
            assert!(output[want.len()..].iter().all(|&b| b == 0xCC));
        }
    }
}

/// An empty string is answered as a lone NUL.
#[test]
fn an_empty_string_is_a_lone_nul() {
    let mut m = with_strings(Some(["Maker", "", "TESTSERIAL01"]));
    let (done, output) = get_string(&mut m, 0x0409_000F, 8);
    assert_eq!(done, Some((0, 2)));
    assert_eq!(output[..3], [0, 0, 0xCC]);
}

/// Another string ID is not supported (it was `STATUS_INVALID_PARAMETER`), and the output buffer is
/// not retrieved. A failed request keeps its `Information` (the model's preset).
#[test]
fn another_id_is_not_supported() {
    let mut m = with_strings(Some(["Maker", "Magic Trackpad", "TESTSERIAL01"]));
    for id in [0, 1, 0x0D, 0x11, 0xFFFF] {
        let _calls = m.take_calls();
        let (done, output) = get_string(&mut m, 0x0409_0000 | id, 64);
        assert_eq!(done, Some((STATUS_NOT_SUPPORTED, INFO_IN)), "{id:#x}");
        assert!(output.iter().all(|&b| b == 0xCC));
        assert!(
            !m.fw
                .calls
                .iter()
                .any(|call| call.starts_with("WdfRequestRetrieve")),
            "{:?}",
            m.fw.calls
        );
    }
}

/// Before the source was opened every request fails with `STATUS_INVALID_DEVICE_STATE`, the ones
/// for another string ID too.
#[test]
fn before_the_source_opened_the_state_is_invalid() {
    let mut m = with_strings(None);
    for id in [0x0E, 0x0F, 0x10, 0x11] {
        let (done, _) = get_string(&mut m, 0x0409_0000 | id, 64);
        assert_eq!(
            done,
            Some((STATUS_INVALID_DEVICE_STATE, INFO_IN)),
            "{id:#x}"
        );
    }
}

/// A buffer too short for the string and its NUL fails the request with the status of retrieving
/// it, and nothing is written.
#[test]
fn a_short_buffer_gets_nothing() {
    let mut m = with_strings(Some(["Maker", "Magic Trackpad", "TESTSERIAL01"]));
    let (done, output) = get_string(&mut m, 0x0409_000F, 29);
    assert_eq!(done, Some((STATUS_BUFFER_TOO_SMALL, INFO_IN)));
    assert!(output.iter().all(|&b| b == 0xCC));
    let (done, _) = get_string(&mut m, 0x0409_000F, 30);
    assert_eq!(done, Some((0, 30)), "exactly the string and its NUL");
}
