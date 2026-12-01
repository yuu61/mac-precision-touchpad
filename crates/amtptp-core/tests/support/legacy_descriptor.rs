//! Projections of the port's report descriptors back to the bytes of the C drivers, so that the
//! replays can compare every other byte with what the C oracle recorded.
//!
//! The fixes that all port descriptors share are undone here, once, for the `hid` and `spi` test
//! binaries here and the `usb` and `bluetooth` ones of `amtptp-usb-bt` (included through `#[path]`).
//! A fix of one model's geometry is undone by the test that compares that model.
#![allow(
    dead_code,
    reason = "Each integration test target uses a different subset of the projections"
)]

use amtptp_core::hid::common::{MAX_FINGERS, PTP_COLLECTION_WINDOWS};
use amtptp_core::hid::descriptor::{
    FINGER_SEPARATOR_LEN, GLOBAL_RESET, SPI_CONTACT_ID_LOGICAL_MAX, SPI_CONTACT_ID_MAX_OFFSETS,
    TOUCHPAD_TLC_HEADER_LEN,
};
use amtptp_core::hid::item::LOGICAL_MAXIMUM;

/// The bytes the shared fixes add: three `GLOBAL_RESET` items.
pub const SHARED_FIXES_LEN: usize = 3 * GLOBAL_RESET.len();

/// Undoes the three fixes every port descriptor shares: the `GLOBAL_RESET` after the third and the
/// fifth finger collection, the one after Scan Time, and the Input Mode logical maximum (the port
/// declares [`PTP_COLLECTION_WINDOWS`], C declared 16). `finger_collection_len` is the length of one
/// finger collection of the descriptor's contact format.
pub fn undo_shared_fixes(bytes: &[u8], finger_collection_len: usize) -> Vec<u8> {
    let step = finger_collection_len + FINGER_SEPARATOR_LEN;
    let reset_in_finger = finger_collection_len - 1 - GLOBAL_RESET.len();
    let f3_reset = TOUCHPAD_TLC_HEADER_LEN + 2 * step + reset_in_finger;
    let f5_reset = TOUCHPAD_TLC_HEADER_LEN + 4 * step + reset_in_finger;
    let tail_start = TOUCHPAD_TLC_HEADER_LEN + 5 * finger_collection_len + 4 * FINGER_SEPARATOR_LEN;
    // Scan Time ends 21 bytes into the tail
    // (`05 0d 55 0c 66 01 10 47 ff ff 00 00 27 ff ff 00 00 09 56 81 02`).
    let scan_time_reset = tail_start + 21;
    // The Input Mode logical maximum, 17 bytes into the configuration TLC.
    let input_mode_max = tail_start + 88 + 17;

    assert_eq!(
        &bytes[f3_reset..f3_reset + GLOBAL_RESET.len()],
        &GLOBAL_RESET
    );
    assert_eq!(
        &bytes[f5_reset..f5_reset + GLOBAL_RESET.len()],
        &GLOBAL_RESET
    );
    assert_eq!(
        &bytes[scan_time_reset..scan_time_reset + GLOBAL_RESET.len()],
        &GLOBAL_RESET
    );
    assert_eq!(bytes[input_mode_max - 1], LOGICAL_MAXIMUM);
    assert_eq!(bytes[input_mode_max], PTP_COLLECTION_WINDOWS);

    let mut out = Vec::with_capacity(bytes.len() - SHARED_FIXES_LEN);
    out.extend_from_slice(&bytes[..f3_reset]);
    out.extend_from_slice(&bytes[f3_reset + GLOBAL_RESET.len()..f5_reset]);
    out.extend_from_slice(&bytes[f5_reset + GLOBAL_RESET.len()..scan_time_reset]);
    out.extend_from_slice(&bytes[scan_time_reset + GLOBAL_RESET.len()..input_mode_max]);
    out.push(MAX_FINGERS);
    out.extend_from_slice(&bytes[input_mode_max + 1..]);
    out
}

/// Undoes the SPI `ContactID` fix in place: the port declares a logical maximum of
/// [`SPI_CONTACT_ID_LOGICAL_MAX`] (4), C declared 3.
pub fn undo_spi_contact_id_fix(bytes: &mut [u8]) {
    for offset in SPI_CONTACT_ID_MAX_OFFSETS {
        assert_eq!(
            bytes[offset - 1],
            LOGICAL_MAXIMUM,
            "Logical Maximum item at {offset}"
        );
        assert_eq!(
            bytes[offset], SPI_CONTACT_ID_LOGICAL_MAX,
            "contact-ID maximum at {offset}"
        );
        bytes[offset] = 3;
    }
}
