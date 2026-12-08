//! The golden vectors of the input path, through the driver's own reader completion
//! ([`interrupt_packet`]) on the recording model: the selective-reporting switches, the mode switch
//! of `D0Entry`, the reporting clock, contact tracking and the mode-0 gate.

use super::two_finger_packet;
use crate::fake::FakeHw;
use crate::model::{Usb, UsbFramework};
use amtptp_core::domain::Reporting;
use amtptp_core::hid::hidport::XferPacket as SetFeaturePacket;
use amtptp_core::hid::status::Completion;
use amtptp_core::io::pipeline::park_upper_read;
use amtptp_usb_bt::usb::feature::set_feature;
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::reader::{Packet, interrupt_packet};
use amtptp_usb_bt::usb::state::DeviceState;

/// What the driver's reader completion ([`interrupt_packet`]) does with `packet` at QPC `counter`,
/// with one `READ_REPORT` parked (a new one, unless an earlier packet left one); the report it
/// completed that read with, if it did. The contacts are the ones `io`'s pipeline keeps from frame
/// to frame.
fn read(
    io: &mut Usb,
    state: &DeviceState,
    packet: &[u8],
    counter: i64,
) -> (Packet, Option<[u8; 50]>) {
    let upper = if let Some(&parked) = io.fw.parked.front() {
        parked
    } else {
        let upper = io.new_upper(vec![0; 50]);
        assert!(park_upper_read(io, upper));
        upper
    };
    assert_eq!(io.fw.parked.len(), 1);
    io.fw.counter = counter;
    let outcome = interrupt_packet(io, state, packet);
    let report = matches!(outcome, Packet::Delivered { failure: None, .. }).then(|| {
        let output = &io.fw.uppers[&upper].output;
        output.as_slice().try_into().expect("50 bytes")
    });
    (outcome, report)
}

/// The report [`read`] completed the parked read with.
fn delivered(io: &mut Usb, state: &DeviceState, packet: &[u8], counter: i64) -> [u8; 50] {
    match read(io, state, packet, counter) {
        (_, Some(report)) => report,
        (outcome, None) => panic!("expected a report, got {outcome:?}"),
    }
}

/// The reader's framework, with nothing parked yet.
fn reader() -> Usb {
    Usb::new(UsbFramework::default())
}

/// `SET_FEATURE` 0x06 `[06, bits]` for each combination, then the two-finger frame with the button byte
/// set: the surface switch decides the contacts, the button switch the button; `PrepareHardware`
/// restores both.
#[test]
fn selective_reporting_shapes_the_input_report() {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027c);
    let mut io = reader();
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut io), 0);
    let mut packet = two_finger_packet();
    packet[31] = 0x01;
    for (bits, contacts, button) in [(0_u8, 0_u8, 0_u8), (1, 1, 0), (2, 0, 1), (3, 1, 1)] {
        let switches = [0x06, bits];
        let c = set_feature(
            16,
            || {
                Some(SetFeaturePacket {
                    report_id: 0x06,
                    report_buffer: &switches,
                })
            },
            &state,
            &mut hw,
            &mut io,
        );
        assert_eq!(c, Completion::status(0));
        // With surface reports off, the contacts the host saw last are forgotten.
        if contacts == 0 {
            assert!(
                !io.pipeline.delivery.contacts.has_active_contacts(),
                "switch byte {bits}"
            );
        }
        let r = delivered(&mut io, &state, &packet, 0);
        assert_eq!((r[48], r[49]), (contacts, button), "switch byte {bits}");
        if contacts == 0 {
            assert!(r[1..46].iter().all(|&b| b == 0), "no contact data");
        }
    }
    let _logs = hw.take_logs();
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(state.reporting(), Reporting::POWER_ON);
}

#[test]
fn d0_entry_switches_the_mode_after_selective_reporting_off() {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027c);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    let set_switches = |hw: &mut FakeHw, bits: u8| {
        let switches = [0x06, bits];
        set_feature(
            16,
            || {
                Some(SetFeaturePacket {
                    report_id: 0x06,
                    report_buffer: &switches,
                })
            },
            &state,
            hw,
            &mut Usb::default(),
        )
    };
    assert_eq!(set_switches(&mut hw, 0x00), Completion::status(0));
    assert_eq!(
        state.reporting(),
        Reporting {
            surface: false,
            button: false,
        }
    );
    let _outcome = lifecycle::d0_exit(&state, &mut hw, &mut Usb::default());
    assert!(!state.wellspring_mode_on());
    let _before = hw.take_logs();
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);
    assert!(state.wellspring_mode_on());
    let (_, wire) = hw.take_logs();
    assert!(
        wire.contains("out:2109020302000400:02010000"),
        "mode switch sent: {wire}"
    );

    assert_eq!(set_switches(&mut hw, 0x03), Completion::status(0));
    let r = delivered(&mut reader(), &state, &two_finger_packet(), 0);
    assert_eq!(r[48], 1, "active contact reported again");
}

#[test]
fn input_scan_time_restarts_on_d0_entry() {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    hw.qpc_freq = 24_000_000;
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);
    let pack = [0_u8; 46];
    let mut io = reader();
    // An empty packet is not a raw frame: the reader takes it for a sign that the trackpad left raw
    // mode, and samples no clock.
    assert_eq!(
        read(&mut io, &state, &[], 0),
        (Packet::RecoveryQueued, None)
    );
    let scan_time = |io: &mut Usb, counter| {
        let report = delivered(io, &state, &pack, counter);
        u16::from_le_bytes([report[46], report[47]])
    };

    assert_eq!(scan_time(&mut io, 200_000), 0);
    assert_eq!(scan_time(&mut io, 204_800), 2);
    let _outcome = lifecycle::d0_exit(&state, &mut hw, &mut io);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut io), 0);
    assert_eq!(scan_time(&mut io, 900_000), 0);
    assert_eq!(scan_time(&mut io, 902_400), 1);
}

#[test]
fn multi_finger_tracking_liftoff_and_mode0_gate() {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);

    // Build a 2-finger Type4 packet where both fingers are active (major = 300 >= 200).
    let mut f0 = vec![0_u8; 46 + 2 * 30];
    // Finger 0 at (-500, 3000), major 300, minor 200.
    f0[50..52].copy_from_slice(&(-500_i16).to_le_bytes());
    f0[52..54].copy_from_slice(&3000_i16.to_le_bytes());
    f0[64..66].copy_from_slice(&150_i16.to_le_bytes());
    f0[66..68].copy_from_slice(&100_i16.to_le_bytes());
    // Finger 1 at (1500, 3000), major 300, minor 0 (still confident: < 2500).
    f0[80..82].copy_from_slice(&1500_i16.to_le_bytes());
    f0[82..84].copy_from_slice(&3000_i16.to_le_bytes());
    f0[94..96].copy_from_slice(&150_i16.to_le_bytes());

    let mut io = reader();
    let r0 = delivered(&mut io, &state, &f0, 0);
    assert_eq!(r0[48], 2);
    assert_eq!(
        (r0[1], u32::from_le_bytes([r0[2], r0[3], r0[4], r0[5]])),
        (0x03, 0)
    );
    assert_eq!(
        (r0[10], u32::from_le_bytes([r0[11], r0[12], r0[13], r0[14]])),
        (0x03, 1)
    );

    // Finger 0 lifts: 1-finger packet containing only finger 1 near (1510, 3000).
    let mut f1 = vec![0_u8; 46 + 30];
    f1[50..52].copy_from_slice(&1510_i16.to_le_bytes());
    f1[52..54].copy_from_slice(&3000_i16.to_le_bytes());
    f1[64..66].copy_from_slice(&150_i16.to_le_bytes());
    let r1 = delivered(&mut io, &state, &f1, 100);
    assert_eq!(r1[48], 2, "slot 0 liftoff + slot 1 active");
    assert_eq!(
        (r1[1], u32::from_le_bytes([r1[2], r1[3], r1[4], r1[5]])),
        (0x01, 0)
    );
    assert_eq!(
        (r1[10], u32::from_le_bytes([r1[11], r1[12], r1[13], r1[14]])),
        (0x03, 1)
    );

    // Next frame: liftoff finished, only ID 1 remains.
    let r2 = delivered(&mut io, &state, &f1, 200);
    assert_eq!(r2[48], 1);
    assert_eq!(
        (r2[1], u32::from_le_bytes([r2[2], r2[3], r2[4], r2[5]])),
        (0x03, 1)
    );

    // Mode 0 switches Wellspring mode off and forgets the contacts; the reader drops the packet
    // and leaves the read parked.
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
            &mut io,
        ),
        Completion::status(0)
    );
    assert!(!state.wellspring_mode_on());
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
    assert_eq!(read(&mut io, &state, &f1, 300), (Packet::ModeOff, None));
    assert_eq!(io.fw.parked.len(), 1, "the read stays parked");
}
