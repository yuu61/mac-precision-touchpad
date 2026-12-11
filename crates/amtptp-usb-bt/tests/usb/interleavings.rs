//! Callbacks that run while a mode switch is on the wire (inside its control transfer, under the
//! mode-switch lock), and a mode switch that runs between the reader's mode check and its pipeline
//! lock.
//!
//! A callback that needs the mode-switch lock cannot run inside a transfer (the fake asserts it), so
//! the reader and the mode-retry timer are the ones that do.

use super::fake::FakeHw;
use super::mode::{FAILED, FRAME, MOUSE_PACKET, mode, prepared, set_input_mode, started};
use super::model::{Usb, UsbFramework, completion, with_parked_reads};
use super::reader::touch_packet;
use amtptp_core::hid::status::{Completion, STATUS_SUCCESS};
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::mode::{AppliedMode, RecoveryClaim};
use amtptp_usb_bt::usb::reader::{
    ModeRetried, Packet, interrupt_packet, mode_recovery_work_item, mode_retry_timer,
};
use amtptp_usb_bt::usb::state::DeviceState;
use amtptp_usb_bt::usb::wellspring::Recovered;
use core::cell::{Cell, RefCell};
use std::rc::Rc;

/// The device state, for the length of the test binary, so that a callback inside another one can
/// hold it.
fn leak(state: DeviceState) -> &'static DeviceState {
    Box::leak(Box::new(state))
}

/// Arms `hw` to run the reader on `packet` inside its next control transfer; the cell gets what the
/// reader did.
fn packet_during_transfer(
    hw: &mut FakeHw,
    io: &Rc<RefCell<Usb>>,
    state: &'static DeviceState,
    packet: &'static [u8],
) -> Rc<Cell<Option<Packet>>> {
    let seen = Rc::new(Cell::new(None));
    let (io, cell) = (Rc::clone(io), Rc::clone(&seen));
    hw.during_transfer = Some(Box::new(move || {
        cell.set(Some(interrupt_packet(&mut *io.borrow_mut(), state, packet)));
    }));
    seen
}

/// A frame that arrives while the switch to mouse mode is on the wire is dropped, the reader
/// forgets the contacts, and the read stays parked, whether the switch then succeeds or fails. A
/// frame before the switch is delivered.
#[test]
fn a_frame_during_the_switch_to_mouse_mode_is_not_delivered() {
    for status in [0, FAILED] {
        let (state, mut hw) = started();
        let state = leak(state);
        let (io, uppers) = with_parked_reads(vec![vec![0xcc; 50]; 2]);
        let io = Rc::new(RefCell::new(io));
        assert!(matches!(
            interrupt_packet(&mut *io.borrow_mut(), state, &touch_packet()),
            Packet::Delivered { failure: None, .. }
        ));
        assert!(io.borrow().pipeline.delivery.contacts.has_active_contacts());
        hw.set_inject("ctl_write", status);
        let seen = packet_during_transfer(&mut hw, &io, state, &FRAME);
        let expected = if status == 0 {
            Completion::success(0)
        } else {
            Completion::status(status)
        };
        // `set_input_mode` forgets the contacts on a reader of its own: these are the reader's.
        assert_eq!(set_input_mode(state, &mut hw, 0), expected);
        assert_eq!(seen.get(), Some(Packet::ModeOff));
        assert!(!io.borrow().pipeline.delivery.contacts.has_active_contacts());
        assert_eq!(completion(&io.borrow(), uppers[1]), None, "u2 stays parked");
        let applied = if status == 0 {
            AppliedMode::Mouse
        } else {
            AppliedMode::Unknown
        };
        assert_eq!(state.mode(), mode(true, false, applied));
    }
}

/// While a mode recovery is on the wire, the mode-retry timer finds the recovery claimed and
/// claims no second one from the budget.
#[test]
fn the_mode_retry_timer_during_a_recovery_claims_nothing() {
    let (state, mut hw) = prepared();
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    hw.set_inject("ctl_read", 0);
    let state = leak(state);
    let io = Rc::new(RefCell::new(Usb::new(UsbFramework::default())));
    assert_eq!(
        interrupt_packet(&mut *io.borrow_mut(), state, &MOUSE_PACKET),
        Packet::RecoveryQueued
    );
    let retried = Rc::new(Cell::new(None));
    let (timer_io, cell) = (Rc::clone(&io), Rc::clone(&retried));
    hw.during_transfer = Some(Box::new(move || {
        cell.set(Some(mode_retry_timer(&mut *timer_io.borrow_mut(), state)));
    }));
    assert_eq!(
        mode_recovery_work_item(&mut hw, state).recovered,
        Recovered::Switched
    );
    assert_eq!(
        retried.get(),
        Some(ModeRetried::Claimed(RecoveryClaim::Pending))
    );
    assert_eq!(state.mode_recoveries(), 1);
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));
}

/// Known and left as it is: the reader takes a mouse packet as a sign that the trackpad left raw
/// mode once raw frames are requested, even while the switch to raw frames is still on the wire. A
/// mouse packet the trackpad sent before it switched then queues a recovery, which switches the
/// trackpad off and on again after the switch, and spends one recovery of the budget until the next
/// frame.
#[test]
fn a_mouse_packet_during_the_switch_to_raw_frames_queues_a_recovery() {
    let (state, mut hw) = started();
    let state = leak(state);
    assert_eq!(set_input_mode(state, &mut hw, 0), Completion::success(0));
    let io = Rc::new(RefCell::new(Usb::new(UsbFramework::default())));
    let seen = packet_during_transfer(&mut hw, &io, state, &MOUSE_PACKET);
    let _logs = hw.take_logs();
    assert_eq!(set_input_mode(state, &mut hw, 3), Completion::success(0));
    assert_eq!(seen.get(), Some(Packet::RecoveryQueued));
    assert!(io.borrow().ext.recovery_queued);
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));
    assert_eq!(
        mode_recovery_work_item(&mut hw, state).recovered,
        Recovered::Switched
    );
    assert_eq!(state.mode_recoveries(), 1);
}

/// What a frame does when `before_lock` runs between the reader's mode check and its pipeline lock.
fn frame_with(before_lock: Option<fn(&mut Usb)>) -> (Packet, &'static DeviceState, Usb) {
    let (state, _hw) = started();
    let state = leak(state);
    let (mut io, _uppers) = with_parked_reads(vec![vec![0xcc; 50]]);
    io.ext.state = Some(state);
    io.before_lock = before_lock;
    let packet = interrupt_packet(&mut io, state, &FRAME);
    (packet, state, io)
}

/// The switch to mouse mode runs after the reader found frames delivered but before it took the
/// pipeline lock: the check under the lock drops the frame, and the read stays parked. Without the
/// switch, the same frame is delivered.
#[test]
fn a_switch_to_mouse_mode_before_the_reader_takes_the_lock_drops_the_frame() {
    let (packet, state, io) = frame_with(None);
    assert!(
        matches!(packet, Packet::Delivered { failure: None, .. }),
        "{packet:?}"
    );
    assert!(completion(&io, 1).is_some());
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));

    let (packet, state, io) = frame_with(Some(|io: &mut Usb| {
        let state = io.ext.state.expect("the device state");
        let mut hw = FakeHw::new(0x027a);
        assert_eq!(set_input_mode(state, &mut hw, 0), Completion::success(0));
    }));
    assert_eq!(packet, Packet::ModeOff);
    assert_eq!(completion(&io, 1), None, "u1 stays parked");
    assert_eq!(state.mode(), mode(true, false, AppliedMode::Mouse));
}
