//! Golden vectors for the SPI model table and HID descriptors.

use amtptp_core::hid::common::{MAX_FINGERS, PTP_COLLECTION_WINDOWS};
use amtptp_core::hid::descriptor::{
    FINGER_COLLECTION_SPI_LEN, FINGER_SEPARATOR_LEN, GLOBAL_RESET, SPI_CONTACT_ID_LOGICAL_MAX,
    SPI_CONTACT_ID_MAX_OFFSETS, TOUCHPAD_TLC_HEADER_LEN,
};
use amtptp_core::hid::feature::{DEVICE_CAPS_REPORT, HQA_BLOB};
use amtptp_core::spi::descriptors::{
    HID_DESCRIPTOR, REPORT_DESCRIPTOR_F1, REPORT_DESCRIPTOR_F1_TOUCHSCREEN, REPORT_DESCRIPTOR_F2,
    REPORT_DESCRIPTOR_F2_TOUCHSCREEN, REPORT_DESCRIPTOR_F3A, REPORT_DESCRIPTOR_F3A_TOUCHSCREEN,
    REPORT_DESCRIPTOR_F3B, REPORT_DESCRIPTOR_F3B_TOUCHSCREEN, REPORT_DESCRIPTOR_LEN,
    device_attributes,
};
use amtptp_core::spi::device::{
    APPLE_VENDOR_ID, DeviceConfig, Family, ReportType, family_for_product, lookup_trackpad,
};
use amtptp_core::spi::status::STATUS_SUCCESS;
/// Minimal SHA-256 (FIPS 180-4) for checking the spec's descriptor hashes.
#[path = "../../support/sha256.rs"]
mod sha256;

use sha256::sha256;

#[test]
fn sha256_self_test() {
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn report_descriptor_hashes_spec_5_1() {
    let table: [(&[u8; REPORT_DESCRIPTOR_LEN], bool, &str); 8] = [
        (
            &REPORT_DESCRIPTOR_F1,
            true,
            "21a4d11df641c918bbe5b9718c7b054f6d399b21d4296b81bd3e9f85cc617cd3",
        ),
        (
            &REPORT_DESCRIPTOR_F1_TOUCHSCREEN,
            true,
            "868c9d50ac9ca620a578e717daf8dfb215086e83e8bf175851b712a6f809b1aa",
        ),
        (
            &REPORT_DESCRIPTOR_F2,
            false,
            "5dab7a973382bbada6cedb4c47e0f1d7bc2d72d263ed5fd86545f96f2f8c9a3f",
        ),
        (
            &REPORT_DESCRIPTOR_F2_TOUCHSCREEN,
            false,
            "d4d5f0b8146fa01c0421653fff153cee5ff73679576546a1e8378f44cf479bbe",
        ),
        (
            &REPORT_DESCRIPTOR_F3A,
            false,
            "fb0db27b1cdf967200ffd68b01005a15ffcebfd0e2786f8dba7bd163b324fcf9",
        ),
        (
            &REPORT_DESCRIPTOR_F3A_TOUCHSCREEN,
            false,
            "28d6043da39c1cc339b20f49f20059f5bf91c32573ca74c25b9fa865e01582bf",
        ),
        (
            &REPORT_DESCRIPTOR_F3B,
            false,
            "31cd97cce4b5bfafc67bb490a1b3d2f2cf0d573c03e811181e2e7b424490361b",
        ),
        (
            &REPORT_DESCRIPTOR_F3B_TOUCHSCREEN,
            false,
            "976e5046059319cf83acb73000237753a9d2e74e52f5f73da65b5f74b16359d7",
        ),
    ];
    for (desc, is_f1, hash) in table {
        let mut patched = desc.to_vec();
        for offset in SPI_CONTACT_ID_MAX_OFFSETS {
            assert_eq!(patched[offset], SPI_CONTACT_ID_LOGICAL_MAX);
            patched[offset] = 3;
        }
        let step = FINGER_COLLECTION_SPI_LEN + FINGER_SEPARATOR_LEN;
        if is_f1 {
            for finger in 0..5 {
                let y_max_off = TOUCHPAD_TLC_HEADER_LEN + finger * step + 54;
                assert_eq!(&patched[y_max_off..y_max_off + 2], &6217_u16.to_le_bytes());
                patched[y_max_off..y_max_off + 2].copy_from_slice(&7855_u16.to_le_bytes());
            }
        }
        let f3_reset = TOUCHPAD_TLC_HEADER_LEN
            + 2 * step
            + (FINGER_COLLECTION_SPI_LEN - 1 - GLOBAL_RESET.len());
        let f5_reset = TOUCHPAD_TLC_HEADER_LEN
            + 4 * step
            + (FINGER_COLLECTION_SPI_LEN - 1 - GLOBAL_RESET.len());
        let tail_start =
            TOUCHPAD_TLC_HEADER_LEN + 5 * FINGER_COLLECTION_SPI_LEN + 4 * FINGER_SEPARATOR_LEN;
        let scan_time_reset = tail_start + 21;
        let input_mode_max_offset = tail_start + 88 + 17;
        assert_eq!(patched[input_mode_max_offset], PTP_COLLECTION_WINDOWS);

        let mut c_bytes = Vec::with_capacity(501);
        c_bytes.extend_from_slice(&patched[..f3_reset]);
        c_bytes.extend_from_slice(&patched[f3_reset + 6..f5_reset]);
        c_bytes.extend_from_slice(&patched[f5_reset + 6..scan_time_reset]);
        c_bytes.extend_from_slice(&patched[scan_time_reset + 6..input_mode_max_offset]);
        c_bytes.push(MAX_FINGERS);
        c_bytes.extend_from_slice(&patched[input_mode_max_offset + 1..]);
        c_bytes.extend_from_slice(&[
            6, 0, 255, 9, 1, 161, 1, 133, 9, 9, 1, 21, 0, 38, 255, 0, 117, 8, 149, 3, 177, 2, 192,
        ]);
        assert_eq!(sha256(&c_bytes), hash);
    }
}

#[test]
fn hqa_blob_hash() {
    assert_eq!(
        sha256(&HQA_BLOB),
        "b57b851d567808906f61a0122273da05c972140f1007355390aaf5dda8a072af"
    );
    assert_eq!(DEVICE_CAPS_REPORT, [0x07, 0x05, 0x00]);
}

#[test]
fn appendix_a_head_and_family_patches() {
    assert_eq!(
        REPORT_DESCRIPTOR_F1[..16],
        [
            0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x05, 0x09, 0x22, 0xA1, 0x02, 0x25, 0x01,
            0x09, 0x47
        ]
    );
    assert_eq!(
        REPORT_DESCRIPTOR_F1[REPORT_DESCRIPTOR_LEN - 5..],
        [0x06, 0xB1, 0x03, 0xC0, 0xC0]
    );
    // F1 -> F2 patch at the first finger collection; F1 Y logical maximum is 6217 (0x1849).
    let f1 = &REPORT_DESCRIPTOR_F1;
    let f2 = &REPORT_DESCRIPTOR_F2;
    assert_eq!(
        (f1[43], f1[44], f1[54], f1[61], f1[62], f1[64], f1[65]),
        (0xaa, 0x29, 0x5e, 0xc7, 0x02, 0x49, 0x18)
    );
    assert_eq!(
        (f2[43], f2[44], f2[54], f2[61], f2[62], f2[64], f2[65]),
        (0x2e, 0x27, 0x28, 0x05, 0x03, 0xe0, 0x1a)
    );
}

#[test]
fn hid_descriptor_spec_5_3() {
    assert_eq!(
        HID_DESCRIPTOR,
        [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xf0, 0x01]
    );
}

#[test]
fn attributes_spec_4_2() {
    let mut cfg = DeviceConfig::new();
    let mut lower = [0_u8; 32];
    lower[..10].copy_from_slice(&[0x20, 0, 0, 0, 0xac, 0x05, 0x78, 0x02, 0x34, 0x12]);
    assert_eq!(cfg.identify(STATUS_SUCCESS, &lower), Ok(()));
    let mut buf = [0xEE_u8; 32];
    device_attributes(&cfg).write_to(&mut buf).unwrap();
    assert_eq!(
        buf[..10],
        [0x20, 0, 0, 0, 0x10, 0x89, 0x78, 0x02, 0x34, 0x12]
    );
    assert!(buf[10..].iter().all(|&b| b == 0), "Reserved zeroed");
}

#[test]
fn table_and_families_spec_8() {
    let f2 = lookup_trackpad(APPLE_VENDOR_ID, 0x0272).unwrap();
    assert_eq!(
        (f2.x_min, f2.x_max, f2.y_min, f2.y_max),
        (-4750, 5280, -150, 6730)
    );
    let f3b = lookup_trackpad(APPLE_VENDOR_ID, 0x0278).unwrap();
    assert_eq!((f3b.x_min, f3b.y_max), (-7456, 9283));
    assert_eq!(family_for_product(0x0291), Some(Family::F1));
    assert_eq!(family_for_product(0x0277), Some(Family::F3a));
    assert!(
        lookup_trackpad(APPLE_VENDOR_ID, 0x0280).is_none(),
        "0x0280 is a USB KMDF binding, not an SPI model"
    );
    assert!(Family::F1.report_descriptor(ReportType::INVALID).is_none());
}
