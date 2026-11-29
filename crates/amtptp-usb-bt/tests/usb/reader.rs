//! The reader completion (`reader::interrupt_packet`) on the recording framework model: what the
//! lock covers, when the host's contact state is committed, and the mode recovery.

use super::fake::FakeHw;
use super::model::{Usb, completion, with_parked_reads};
use amtptp_core::hid::pipeline::{DeliveryStep, UpperReads as _, drain_completions};
use amtptp_usb_bt::usb::lifecycle::{self, ReaderFailureAction};
use amtptp_usb_bt::usb::reader::{
    Packet, interrupt_packet, mode_recovery_work_item, reader_stopped,
};
use amtptp_usb_bt::usb::state::DeviceState;
use amtptp_usb_bt::usb::status::{
    Completion, STATUS_BUFFER_TOO_SMALL, STATUS_CANCELLED, STATUS_SUCCESS,
};

/// A T2 trackpad (0x027a) in D0 with wellspring mode on.
fn started() -> (DeviceState, FakeHw) {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    assert_eq!(lifecycle::d0_entry(&state, &mut hw), 0);
    let _logs = hw.take_logs();
    (state, hw)
}

/// A Type4 frame with one finger pressed hard enough to count as touching.
fn touch_packet() -> [u8; 76] {
    let mut packet = [0_u8; 76];
    packet[64..66].copy_from_slice(&150_i16.to_le_bytes());
    packet
}

/// A Type4 frame without fingers.
const EMPTY_PACKET: [u8; 46] = [0; 46];

fn delivered(io: &mut Usb, state: &DeviceState, packet: &[u8]) -> Packet {
    let outcome = interrupt_packet(io, state, packet);
    assert!(matches!(outcome, Packet::Delivered { .. }), "{outcome:?}");
    outcome
}

/// The report is copied and `Information` set under the lock; the read completes after it.
#[test]
fn a_frame_serves_the_oldest_parked_read() {
    let (state, _hw) = started();
    let (mut io, uppers) = with_parked_reads(vec![vec![0xcc; 50]; 2]);
    assert_eq!(
        delivered(&mut io, &state, &touch_packet()),
        Packet::Delivered {
            contact_count: 1,
            button: 0,
            failure: None,
        }
    );
    assert_eq!(
        io.take_calls(),
        [
            "WdfIoQueueRetrieveNextRequest=u1",
            "KeQueryPerformanceCounter",
            "WdfRequestRetrieveOutputMemory(u1)=00000000",
            "WdfMemoryCopyFromBuffer(u1,len=50)=00000000",
            "WdfRequestSetInformation(u1,50)",
            "WdfRequestComplete(u1,00000000,info=50)",
        ]
    );
    assert_eq!(completion(&io, uppers[0]), Some(Completion::success(50)));
    assert_eq!(completion(&io, uppers[1]), None);
    assert_eq!(io.fw.parked_labels(), "u2");
}

/// Without a parked read the frame is dropped, and with a buffer that is too small the read fails:
/// either way the host has not seen the frame, so the contacts stay as it last saw them and the
/// liftoff still reaches it.
#[test]
fn a_frame_the_host_did_not_get_keeps_its_contact_state() {
    let (state, _hw) = started();
    let (mut io, uppers) = with_parked_reads(vec![vec![0; 50], vec![0; 10], vec![0; 50]]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    assert_eq!(
        (
            io.fw.uppers[&uppers[0]].output[1],
            io.fw.uppers[&uppers[0]].output[48]
        ),
        (0x03, 1)
    );

    // The liftoff frame meets a read whose buffer is too small.
    assert_eq!(
        delivered(&mut io, &state, &EMPTY_PACKET),
        Packet::Delivered {
            contact_count: 1,
            button: 0,
            failure: Some((DeliveryStep::Copy, STATUS_BUFFER_TOO_SMALL)),
        }
    );
    assert_eq!(
        completion(&io, uppers[1]),
        Some(Completion::status(STATUS_BUFFER_TOO_SMALL))
    );
    assert!(io.pipeline.delivery.contacts.has_active_contacts());

    // The next read still gets the liftoff.
    let _liftoff = delivered(&mut io, &state, &EMPTY_PACKET);
    let report = &io.fw.uppers[&uppers[2]].output;
    assert_eq!(
        (report[1], report[48]),
        (0x01, 1),
        "the contact of the last report the host got, lifted"
    );
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());

    // No read is parked now: the frame is dropped and changes nothing.
    let _calls = io.take_calls();
    assert_eq!(
        interrupt_packet(&mut io, &state, &touch_packet()),
        Packet::NoParkedRead
    );
    assert_eq!(io.take_calls(), ["WdfIoQueueRetrieveNextRequest=8000001a"]);
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
}

/// A packet in another format while raw mode is requested (the trackpad fell back to mouse mode)
/// queues the mode recovery once, takes no parked read and forgets the contacts. After the work
/// item ran, the next such packet queues it again.
#[test]
fn a_mouse_packet_queues_the_mode_recovery_once() {
    let (state, mut hw) = started();
    let (mut io, _uppers) = with_parked_reads(vec![vec![0; 50]; 2]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    let _calls = io.take_calls();

    let mouse_packet = [0_u8; 8];
    assert_eq!(
        interrupt_packet(&mut io, &state, &mouse_packet),
        Packet::RecoveryQueued
    );
    assert_eq!(io.take_calls(), ["WdfWorkItemEnqueue"]);
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
    assert_eq!(
        interrupt_packet(&mut io, &state, &mouse_packet),
        Packet::RecoveryPending
    );
    assert_eq!(io.take_calls(), Vec::<String>::new());
    assert_eq!(io.fw.parked_labels(), "u2", "no read was taken");

    // The work item switches the mode off and on again.
    mode_recovery_work_item(&mut hw, &state);
    let (_ops, wire) = hw.take_logs();
    assert_eq!(wire.matches("out:").count(), 2, "{wire}");
    assert!(state.wellspring_mode_on());
    assert_eq!(
        interrupt_packet(&mut io, &state, &mouse_packet),
        Packet::RecoveryQueued
    );
}

/// With wellspring mode off nothing is delivered: the read stays parked and is not failed.
#[test]
fn nothing_is_delivered_while_wellspring_mode_is_off() {
    let (state, mut hw) = started();
    let (mut io, uppers) = with_parked_reads(vec![vec![0; 50]]);
    let _exit = lifecycle::d0_exit(&state, &mut hw);
    assert!(!state.wellspring_mode_on());
    assert_eq!(
        interrupt_packet(&mut io, &state, &touch_packet()),
        Packet::ModeOff
    );
    assert_eq!(io.take_calls(), Vec::<String>::new());
    assert_eq!(completion(&io, uppers[0]), None);
    assert_eq!(io.fw.parked_labels(), "u1");
}

/// After a reader failure the watchdog stays due until a valid frame arrives: a packet in another
/// format (it queues the mode recovery) does not end it.
#[test]
fn only_a_valid_frame_ends_a_reader_failure() {
    let (state, _hw) = started();
    let (mut io, _uppers) = with_parked_reads(vec![vec![0; 50]; 2]);
    assert_eq!(
        lifecycle::on_readers_failed(&state, 0xC000_0001_u32 as i32, 0xC000_0011_u32 as i32),
        ReaderFailureAction::Restart
    );
    assert!(lifecycle::reader_watchdog_due(&state));
    assert_eq!(
        interrupt_packet(&mut io, &state, &[0_u8; 8]),
        Packet::RecoveryQueued
    );
    assert!(lifecycle::reader_watchdog_due(&state));
    let _touch = delivered(&mut io, &state, &touch_packet());
    assert!(!lifecycle::reader_watchdog_due(&state));
}

/// `D0Exit` ends with the parked reads cancelled, after a running mode recovery finished and the
/// mode-retry timer it may have started was stopped.
#[test]
fn stopping_the_reader_cancels_the_parked_reads() {
    let (state, _hw) = started();
    let (mut io, uppers) = with_parked_reads(vec![vec![0; 50]; 3]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    let _calls = io.take_calls();
    assert_eq!(reader_stopped(&mut io), 2);
    assert_eq!(
        io.take_calls(),
        [
            "WdfWorkItemFlush",
            "WdfTimerStop(mode_retry,wait)",
            "WdfIoQueueRetrieveNextRequest=u2",
            "WdfRequestComplete(u2,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=u3",
            "WdfRequestComplete(u3,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=8000001a",
        ]
    );
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
    assert_eq!(
        completion(&io, uppers[2]),
        Some(Completion::status(STATUS_CANCELLED))
    );
    // A completion another processor queued meanwhile is still made in order.
    let late = io.new_upper(vec![0; 50]);
    let queued =
        io.with_delivery(|_, delivery| delivery.completions.enqueue((late, STATUS_SUCCESS)));
    drain_completions(&mut io, queued);
    assert_eq!(
        completion(&io, late),
        Some(Completion::status(STATUS_SUCCESS))
    );
}
