//! The power callbacks and the reader's failures on the recording model, with the fake USB side
//! and the driver's own calls in one log ([`Usb::linked`]): what `D0Entry` and `D0Exit` do, in
//! which order, `EvtUsbTargetPipeReadersFailed` and the reader watchdog (KM-X8).

use core::cell::RefCell;
use std::rc::Rc;

use super::mode::prepared;
use super::model::{Usb, completion, park_reads};
use super::reader::{delivered, touch_packet};
use amtptp_core::hid::status::{
    Completion, STATUS_CANCELLED, STATUS_DEVICE_NOT_CONNECTED, STATUS_SUCCESS,
};
use amtptp_core::io::pipeline::{UpperReads as _, drain_completions};
use amtptp_usb_bt::usb::lifecycle::{self, MAX_READER_RESTARTS, ReaderFailureAction};
use amtptp_usb_bt::usb::reader::Escalation;
use amtptp_usb_bt::usb::state::DeviceState;

/// A reader failure of a device that stayed: on hardware `STATUS_UNSUCCESSFUL` with
/// `USBD_STATUS_XACT_ERROR`.
const STALL: (i32, i32) = (0xC000_0001_u32 as i32, 0xC000_0011_u32 as i32);

/// `D0Exit`: the pipe stops, then the reader watchdog, and only then does the trackpad go to mouse
/// mode. After that, a running mode recovery is waited for, the mode-retry timer stopped, the
/// contacts forgotten and the parked reads cancelled.
#[test]
fn d0_exit_stops_the_watchdog_before_the_switch_to_mouse_mode() {
    let (state, mut hw) = prepared();
    let mut io = Usb::linked(&hw);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut io),
        STATUS_SUCCESS
    );
    let uppers = park_reads(&mut io, vec![vec![0; 50]; 3]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    let (status, usbd_status) = STALL;
    assert_eq!(
        lifecycle::on_readers_failed(&mut io, &state, status, usbd_status),
        ReaderFailureAction::Restart
    );
    let _logs = hw.take_logs();
    let _calls = io.take_calls();

    let exit = lifecycle::d0_exit(&state, &mut hw, &mut io);
    assert_eq!(exit.mode_switch_status, STATUS_SUCCESS);
    assert_eq!(exit.drained, 2);
    assert_eq!(
        hw.take_logs().0,
        [
            "iotarget_stop:pipe=0,action=1",
            "WdfTimerStop(watchdog,wait)",
            "ctl_xfer:setup=a101020302000400,mdlen=4,dir=in,st=0x00000000",
            "ctl_xfer:setup=2109020302000400,mdlen=4,dir=out,st=0x00000000",
            "WdfWorkItemFlush",
            "WdfTimerStop(mode_retry,wait)",
        ]
    );
    assert_eq!(
        io.take_calls(),
        [
            "WdfTimerStop(watchdog,wait)",
            "WdfWorkItemFlush",
            "WdfTimerStop(mode_retry,wait)",
            "WdfIoQueueRetrieveNextRequest=u2",
            "WdfRequestComplete(u2,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=u3",
            "WdfRequestComplete(u3,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=8000001a",
        ]
    );
    assert!(!io.ext.watchdog_started.get());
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

/// The reader watchdog was started by a reader failure, and its time comes while `D0Exit` switches
/// the trackpad to mouse mode (on a trackpad that stopped answering, each transfer takes up to the
/// synchronous I/O timeout). The timer is stopped by then, so its callback cannot fail the device
/// in the middle of its power-down.
#[test]
fn the_reader_watchdog_cannot_fail_the_device_during_d0_exit() {
    let (state, mut hw) = prepared();
    let state: &'static DeviceState = Box::leak(Box::new(state));
    let mut io = Usb::default();
    assert_eq!(lifecycle::d0_entry(state, &mut hw, &mut io), STATUS_SUCCESS);
    let (status, usbd_status) = STALL;
    assert_eq!(
        lifecycle::on_readers_failed(&mut io, state, status, usbd_status),
        ReaderFailureAction::Restart
    );
    assert!(io.ext.watchdog_started.get());

    // The timer's callback runs inside the OFF transfer if the timer is still started then.
    let started = Rc::clone(&io.ext.watchdog_started);
    let escalations = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&escalations);
    hw.during_transfer = Some(Box::new(move || {
        if started.get() {
            let mut timer = Usb::default();
            let _failed = lifecycle::reader_watchdog(&mut timer, state);
            seen.borrow_mut().extend(timer.ext.escalations);
        }
    }));
    let _exit = lifecycle::d0_exit(state, &mut hw, &mut io);
    assert!(hw.during_transfer.is_none(), "the OFF transfer was sent");
    assert_eq!(*escalations.borrow(), []);
    assert_eq!(io.ext.escalations, []);
}

/// `D0Entry` forgets the tracked contacts itself: `PrepareHardware`, which runs before it, is
/// pageable and must not take the pipeline's spin lock.
#[test]
fn d0_entry_forgets_the_contacts() {
    let (state, mut hw) = prepared();
    let mut io = Usb::default();
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut io),
        STATUS_SUCCESS
    );
    let _uppers = park_reads(&mut io, vec![vec![0; 50]]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    assert!(io.pipeline.delivery.contacts.has_active_contacts());
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut io),
        STATUS_SUCCESS
    );
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
}

/// `EvtUsbTargetPipeReadersFailed` does nothing for a device that is gone, starts the reader
/// watchdog with each restart, and fails the device once the restarts are spent. The watchdog
/// passes once a valid packet arrived since the failure, and fails the device otherwise.
#[test]
fn reader_failures_start_the_watchdog_and_a_stalled_device_is_failed() {
    let (state, mut hw) = prepared();
    let mut io = Usb::default();
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut io),
        STATUS_SUCCESS
    );
    for gone in [STATUS_CANCELLED, STATUS_DEVICE_NOT_CONNECTED] {
        assert_eq!(
            lifecycle::on_readers_failed(&mut io, &state, gone, 0),
            ReaderFailureAction::Stop
        );
    }
    assert_eq!(io.take_calls(), Vec::<String>::new());
    assert!(!lifecycle::reader_watchdog(&mut io, &state));

    let (status, usbd_status) = STALL;
    assert_eq!(
        lifecycle::on_readers_failed(&mut io, &state, status, usbd_status),
        ReaderFailureAction::Restart
    );
    assert_eq!(io.take_calls(), ["WdfTimerStart(watchdog)"]);
    let _uppers = park_reads(&mut io, vec![vec![0; 50]]);
    let _touch = delivered(&mut io, &state, &touch_packet());
    let _calls = io.take_calls();
    assert!(!lifecycle::reader_watchdog(&mut io, &state), "a frame came");
    assert_eq!(io.take_calls(), Vec::<String>::new());

    for _ in 0..MAX_READER_RESTARTS {
        assert_eq!(
            lifecycle::on_readers_failed(&mut io, &state, status, usbd_status),
            ReaderFailureAction::Restart
        );
    }
    let _calls = io.take_calls();
    assert!(lifecycle::reader_watchdog(&mut io, &state), "no frame came");
    assert_eq!(
        io.ext.escalations,
        [Escalation::ReaderStall(MAX_READER_RESTARTS)]
    );
    assert_eq!(
        lifecycle::on_readers_failed(&mut io, &state, status, usbd_status),
        ReaderFailureAction::FailDevice
    );
    assert_eq!(
        io.ext.escalations,
        [
            Escalation::ReaderStall(MAX_READER_RESTARTS),
            Escalation::ReaderRestarts(status)
        ]
    );
    assert_eq!(
        io.take_calls(),
        [
            "WdfDeviceSetFailed(AttemptRestart)",
            "WdfDeviceSetFailed(AttemptRestart)"
        ],
        "no watchdog for the last failure"
    );
}
