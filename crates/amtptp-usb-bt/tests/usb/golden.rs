//! The golden vectors of the porting spec (usbkm.md §5, §6.3, §7.4, Appendices A-C), typed in from the
//! spec independently of the fixture files, updated for Step 2 descriptor cleanup, T2 13-inch descriptor,
//! `ContactTracker`, and `SET_FEATURE 0x04` mode-0 gating.

mod reader;
mod recovery;

use super::common;
use amtptp_core::hid::feature::HQA_REPORT;

use super::fake::FakeHw;
use super::model::Usb;
use amtptp_core::domain::ContactTracker;
use amtptp_core::domain::Reporting;
use amtptp_core::hid::hidport::{
    XferPacket as SetFeaturePacket, XferPacketMut as GetFeaturePacket,
};
use amtptp_core::hid::status::{Completion, STATUS_INVALID_BUFFER_SIZE};
use amtptp_usb_bt::usb::config::{FALLBACK_CONFIG, config_for_pid};
use amtptp_usb_bt::usb::feature::{get_feature, set_feature};
use amtptp_usb_bt::usb::hid::{
    HID_DESCRIPTOR, REPORT_DESCRIPTOR, REPORT_DESCRIPTOR_LEN, REPORT_DESCRIPTOR_T2_13,
    get_device_attributes, get_report_descriptor, get_report_descriptor_for,
};
use amtptp_usb_bt::usb::input::{PacketAction, parse_packet};
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::state::{DeviceState, UsbDeviceIds};
use amtptp_usb_bt::usb::wellspring::{
    ControlTransfer as _, set_wellspring_mode, wellspring_read_setup, wellspring_write_setup,
};
use common::{hex, to_legacy_c_u32};

/// Appendix A (legacy C, 493 bytes).
const APPENDIX_A: &str = "\
050D0905A10185050922A1022501094709429502750181027501950681039501752027FFFFFFFF09518102050126204E\
7510550E651109304614059501810246520326E02E09318102450055006500C0050D0922A10225010947094295027501\
81027501950681039501752027FFFFFFFF09518102050126204E7510550E651109304614059501810246520326E02E09\
318102450055006500C0050D0922A1022501094709429502750181027501950681039501752027FFFFFFFF0951810205\
0126204E7510550E651109304614059501810246520326E02E09318102C0050D0922A102250109470942950275018102\
7501950681039501752027FFFFFFFF09518102050126204E7510550E651109304614059501810246520326E02E093181\
02450055006500C0050D0922A1022501094709429502750181027501950681039501752027FFFFFFFF09518102050126\
204E7510550E651109304614059501810246520326E02E09318102C0050D550C66011047FFFF000027FFFF0000095681\
020954257F750881020509090125017501810295078103050D850709550959150026FF0075089502B1020600FF850809\
C5150026FF007508960001B102C0050D090EA10185040922A10209521500251075089501B102C0A10085060957095875\
0195022501B1029506B103C0C0";

fn report(action: PacketAction) -> [u8; 50] {
    match action {
        PacketAction::Deliver(r) => r,
        other @ PacketAction::Discard => {
            panic!("expected a report, got {other:?}");
        }
    }
}

/// Spaced hex as printed in the spec -> bytes.
fn spaced(s: &str) -> Vec<u8> {
    hex(&s.split_whitespace().collect::<String>())
}

/// §7.4 B input: two finger records (finger 0 active, finger 1 hover `major = 20 < 200`), N = 106.
fn two_finger_packet() -> Vec<u8> {
    spaced(
        "00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 0c fe b8 0b 00 00 00 00 00 00 00 00 00 00
         78 00 32 00 00 00 00 00 00 00 00 00 00 00 00 00 20 d1 f8 2a 00 00 00 00 00 00 00 00 00 00 0a 00
         00 00 00 00 00 00 00 00 00 00",
    )
}

#[test]
fn appendix_a_report_descriptor() {
    assert_eq!(REPORT_DESCRIPTOR_LEN, 511);
    assert_eq!(
        hex(&APPENDIX_A.to_ascii_lowercase()),
        to_legacy_c_u32(&REPORT_DESCRIPTOR, false)
    );
    let mut out = vec![0_u8; REPORT_DESCRIPTOR_LEN];
    assert_eq!(
        get_report_descriptor(Ok(&mut out)),
        Completion::success(REPORT_DESCRIPTOR_LEN)
    );
    assert_eq!(out, REPORT_DESCRIPTOR.to_vec());

    // 13-inch T2 (0x027a / 0x027b) selects the 12992x7855 descriptor.
    assert_eq!(
        get_report_descriptor_for(config_for_pid(0x027a), Ok(&mut out)),
        Completion::success(REPORT_DESCRIPTOR_LEN)
    );
    assert_eq!(out, REPORT_DESCRIPTOR_T2_13.to_vec());
    assert_eq!(
        hex(&APPENDIX_A.to_ascii_lowercase()),
        to_legacy_c_u32(&REPORT_DESCRIPTOR_T2_13, true)
    );
}

#[test]
fn appendix_b_hid_descriptor() {
    assert_eq!(
        HID_DESCRIPTOR,
        [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xFF, 0x01]
    );
}

#[test]
fn golden_a_header_only_button() {
    let mut packet = vec![0_u8; 46];
    packet[31] = 0x01;
    let mut expect = [0_u8; 50];
    expect[0] = 0x05;
    expect[49] = 0x01;
    for pid in [0xffff, 0x027a, 0x027c] {
        let r = report(parse_packet(
            config_for_pid(pid),
            &packet,
            Reporting::POWER_ON,
            0,
            &mut ContactTracker::new(),
        ));
        assert_eq!(r, expect);
    }
}

#[test]
fn golden_b_two_fingers_fallback() {
    let packet = two_finger_packet();
    assert_eq!(packet.len(), 106);
    // Finger 0: flags 03, ID 0, X 9500, Y 7000. Finger 1 is hover (major 20 < 200), ignored on frame 0.
    let want = spaced(
        "05 03 00 00 00 00 1c 25 58 1b 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 00",
    );
    for pid in [0xffff, 0x027c, 0x027d, 0x0277, 0x1234] {
        let r = report(parse_packet(
            config_for_pid(pid),
            &packet,
            Reporting::POWER_ON,
            0,
            &mut ContactTracker::new(),
        ));
        assert_eq!(r.to_vec(), want, "pid {pid:04x}");
    }
}

#[test]
fn golden_b_prime_13_inch() {
    let packet = two_finger_packet();
    // Finger 0: X = -500 + 6243 = 5743, Y = 7685 - 3000 = 4685; hover finger 1 ignored on frame 0.
    let want = spaced(
        "05 03 00 00 00 00 6f 16 4d 12 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 00",
    );
    for pid in [0x027a, 0x027b] {
        let r = report(parse_packet(
            config_for_pid(pid),
            &packet,
            Reporting::POWER_ON,
            0,
            &mut ContactTracker::new(),
        ));
        assert_eq!(r.to_vec(), want, "pid {pid:04x}");
    }
}

#[test]
fn six_fingers_are_limited_to_five_contacts() {
    let mut packet = [0_u8; 226];
    for finger in packet[46..].as_chunks_mut::<30>().0 {
        finger[18] = 110;
    }
    let PacketAction::Deliver(bytes) = parse_packet(
        &FALLBACK_CONFIG,
        &packet,
        Reporting::POWER_ON,
        0,
        &mut ContactTracker::new(),
    ) else {
        panic!("expected a report")
    };
    assert_eq!(bytes[48], 5);
}

#[test]
fn golden_d_bad_length_dropped() {
    assert_eq!(
        parse_packet(
            &FALLBACK_CONFIG,
            &[0_u8; 47],
            Reporting::POWER_ON,
            0,
            &mut ContactTracker::new(),
        ),
        PacketAction::Discard
    );
}

#[test]
fn wellspring_wire_bytes_6_3() {
    assert_eq!(
        wellspring_read_setup(&FALLBACK_CONFIG).to_bytes(),
        [0xA1, 0x01, 0x02, 0x03, 0x02, 0x00, 0x04, 0x00]
    );
    assert_eq!(
        wellspring_write_setup(&FALLBACK_CONFIG).to_bytes(),
        [0x21, 0x09, 0x02, 0x03, 0x02, 0x00, 0x04, 0x00]
    );

    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    hw.take_logs();
    assert_eq!(hw.serialized(|hw| set_wellspring_mode(&state, hw, true)), 0);
    assert_eq!(
        hw.take_logs().1,
        "in:a101020302000400:0200:00000000;out:2109020302000400:02010000:00000000"
    );
    assert!(state.wellspring_mode_on());
    assert_eq!(
        hw.serialized(|hw| set_wellspring_mode(&state, hw, false)),
        0
    );
    assert_eq!(
        hw.take_logs().1,
        "in:a101020302000400:0200:00000000;out:2109020302000400:02000000:00000000"
    );
    assert!(!state.wellspring_mode_on());
}

#[test]
fn feature_reports_5_5_and_5_6() {
    let mut caps = [0xaa_u8; 3];
    let c = get_feature(16, || {
        Some(GetFeaturePacket {
            report_id: 0x07,
            report_buffer: &mut caps,
        })
    });
    assert_eq!(c, Completion::success(3));
    assert_eq!(caps, [0x07, 0x05, 0x00]);

    let mut hqa = [0xaa_u8; 257];
    let c = get_feature(16, || {
        Some(GetFeaturePacket {
            report_id: 0x08,
            report_buffer: &mut hqa,
        })
    });
    assert_eq!(c, Completion::success(257));
    assert_eq!(hqa, HQA_REPORT);
    let mut short = [0_u8; 256];
    let c = get_feature(16, || {
        Some(GetFeaturePacket {
            report_id: 0x08,
            report_buffer: &mut short,
        })
    });
    assert_eq!(c, Completion::status(STATUS_INVALID_BUFFER_SIZE));

    // SET 0x04: short report -> INVALID_BUFFER_SIZE; mode 0 while on -> switches Wellspring mode off;
    // mode 3 while off -> switches Wellspring mode on; mode 3/7 while on -> no transfer.
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);
    hw.take_logs();

    assert_eq!(
        set_feature(
            16,
            || Some(SetFeaturePacket {
                report_id: 0x04,
                report_buffer: &[0x04]
            }),
            &state,
            &mut hw,
            &mut Usb::default(),
        ),
        Completion::status(STATUS_INVALID_BUFFER_SIZE)
    );
    assert_eq!(hw.take_logs().1, "-");

    let mode0 = [0x04_u8, 0x00];
    assert_eq!(
        set_feature(
            16,
            || Some(SetFeaturePacket {
                report_id: 0x04,
                report_buffer: &mode0
            }),
            &state,
            &mut hw,
            &mut Usb::default(),
        ),
        Completion::status(0)
    );
    assert!(!state.wellspring_mode_on());
    assert_eq!(
        hw.take_logs().1,
        "in:a101020302000400:0200:00000000;out:2109020302000400:02000000:00000000"
    );

    let mode3 = [0x04_u8, 0x03];
    assert_eq!(
        set_feature(
            16,
            || Some(SetFeaturePacket {
                report_id: 0x04,
                report_buffer: &mode3
            }),
            &state,
            &mut hw,
            &mut Usb::default(),
        ),
        Completion::status(0)
    );
    assert!(state.wellspring_mode_on());
    assert_eq!(
        hw.take_logs().1,
        "in:a101020302000400:0200:00000000;out:2109020302000400:02010000:00000000"
    );

    for mode in [3_u8, 7] {
        let report = [0x04, mode];
        let c = set_feature(
            16,
            || {
                Some(SetFeaturePacket {
                    report_id: 0x04,
                    report_buffer: &report,
                })
            },
            &state,
            &mut hw,
            &mut Usb::default(),
        );
        assert_eq!(c, Completion::status(0), "mode {mode}");
        assert_eq!(hw.take_logs().1, "-");
    }

    for bits in [0_u8, 1, 2, 3] {
        let report = [0x06, bits];
        let c = set_feature(
            16,
            || {
                Some(SetFeaturePacket {
                    report_id: 0x06,
                    report_buffer: &report,
                })
            },
            &state,
            &mut hw,
            &mut Usb::default(),
        );
        assert_eq!(c, Completion::status(0));
        assert_eq!(
            state.reporting(),
            Reporting {
                surface: bits & 1 != 0,
                button: bits & 2 != 0,
            },
            "switch byte {bits}"
        );
    }
    let c = set_feature(
        16,
        || {
            Some(SetFeaturePacket {
                report_id: 0x06,
                report_buffer: &[0x06],
            })
        },
        &state,
        &mut hw,
        &mut Usb::default(),
    );
    assert_eq!(c, Completion::status(0));
    assert_eq!(state.reporting(), Reporting::POWER_ON);
}

#[test]
fn attributes_5_3() {
    let ids = UsbDeviceIds {
        vendor_id: 0x05ac,
        product_id: 0x0273,
        bcd_device: 0x0905,
    };
    let mut out = [0x11_u8; 32];
    assert_eq!(
        get_device_attributes(Ok(&mut out), ids),
        Completion::success(32)
    );
    assert_eq!(
        out[..10],
        [0x20, 0, 0, 0, 0xac, 0x05, 0x73, 0x02, 0x01, 0x00]
    );
    assert_eq!(out[10..], [0; 22]);
}
