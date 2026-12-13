//! Stop/resume, PnP restart and recovery sequences of the corrected driver (no C oracle: these are the
//! cases where the C driver was wrong; see `wire.rs` and `lifecycle.rs` for the replayed records).
//!
//! They run the driver's own callbacks (`amtptp_usb_bt::bluetooth::io`) on the recording framework
//! model. This file has the PnP, power and timer sequences; `read` the lower reads, `source` the
//! data source.

mod read;
mod source;
mod switch;
mod timeout;

use std::rc::Rc;

use super::common;
use super::model::framework::{Memory, Read, Upper};
use super::model::{
    Bt, complete_read, completed, count, device, pending_reads, read_buffer, source_opens, upper,
};

use amtptp_core::hid::ioctl::IOCTL_HID_READ_REPORT;
use amtptp_core::hid::status::STATUS_CANCELLED;
use amtptp_core::io::read_tracker::ReadTicket;
use amtptp_usb_bt::bluetooth::DeviceState;
use amtptp_usb_bt::bluetooth::io::{
    ReadCompletion, d0_entry, d0_exit, dispatch_internal_ioctl, prepare_hardware, recovery_timer,
    recovery_work_item, self_managed_io_init, self_managed_io_restart,
};
use common::{SEND_FAIL, TRUE_STATUS_FAIL};

/// A Bluetooth Magic Trackpad 2.
fn bluetooth() -> (DeviceState, Bt) {
    (DeviceState::new(), device())
}

/// `D0Entry` + `SelfManagedIoInit`, then the data source opens, as at the first start.
fn start(state: &DeviceState, m: &mut Bt) {
    assert_eq!(d0_entry(state), 0);
    assert_eq!(self_managed_io_init(m, state), 0);
    source_opens(m, state);
}

/// An upper `READ_REPORT` from HIDCLASS.
fn read_report(state: &DeviceState, m: &mut Bt) -> Upper {
    let req = upper(m, 50, 0xEE);
    dispatch_internal_ioctl(m, state, req, 50, 0, IOCTL_HID_READ_REPORT);
    req
}

/// `WdfTimerStart` calls since the last `take_calls`.
fn timer_starts(m: &Bt) -> usize {
    count(&m.fw.calls, "WdfTimerStart")
}

/// Lower reads of the current epoch in flight.
fn in_flight(m: &Bt) -> usize {
    m.pipeline.reads.in_flight()
}

/// `Init -> D0Exit -> PrepareHardware -> D0Entry -> Restart` (a resource rebalance): the restart
/// sends the mode switch again and configures the device (C zeroed the IDs in `PrepareHardware`, so
/// its mode switch failed from then on: HF-B30).
#[test]
fn pnp_restart_sends_the_mode_switch_again() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    assert!(state.device_configured());
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(prepare_hardware(&mut m, &state), 0);
    assert!(!state.device_configured());
    assert_eq!(d0_entry(&state), 0);
    let _calls = m.take_calls();
    assert_eq!(self_managed_io_restart(&mut m, &state), 0);
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert_eq!(m.ext.mode_switches[1].report_id, 0xF1);
    assert_eq!(
        m.ext.mode_switches[1].payload,
        [0xF1, 0x02, 0x01].as_slice()
    );
    assert!(state.device_configured());
    assert_eq!(timer_starts(&m), 0);
}

/// The lower driver fails the `SET_FEATURE` (HF-B13: C took a `TRUE` send for success): the start
/// reports success, the device stays unconfigured and the recovery timer is started. The next
/// attempt configures it.
#[test]
fn a_failed_mode_switch_is_retried_by_the_timer() {
    let (state, mut m) = bluetooth();
    m.ext.mode_switch_status = TRUE_STATUS_FAIL;
    start(&state, &mut m);
    assert!(!state.device_configured());
    assert!(
        m.fw.calls
            .contains(&"WdfIoTargetSendIoctlSynchronously(SET_FEATURE,f10201)=c0000001".to_owned())
    );
    assert_eq!(timer_starts(&m), 1);
    m.ext.mode_switch_status = 0;
    recovery_timer(&mut m, &state);
    assert!(state.device_configured());
}

/// A recovery timer that fires after `D0Exit` does nothing: no mode switch, no read, no new timer.
#[test]
fn recovery_timer_after_d0_exit_does_nothing() {
    let (state, mut m) = bluetooth();
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    assert_eq!(timer_starts(&m), 1);
    let exited = d0_exit(&mut m, &state);
    assert!(exited.timer_was_queued);
    m.ext.mode_switch_status = 0;
    let _calls = m.take_calls();
    recovery_timer(&mut m, &state);
    assert_eq!(m.fw.calls, Vec::<String>::new());
    assert!(!state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 1);
}

/// Upper reads parked while the mode switch failed get their lower reads when the timer configures the
/// device.
#[test]
fn recovery_timer_serves_the_parked_reads() {
    let (state, mut m) = bluetooth();
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    let _first = read_report(&state, &mut m);
    let _second = read_report(&state, &mut m);
    assert_eq!(m.fw.parked.len(), 2);
    assert_eq!(pending_reads(&m).len(), 0);
    m.ext.mode_switch_status = 0;
    recovery_timer(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(pending_reads(&m).len(), 2);
    assert_eq!(in_flight(&m), 2);
}

/// A failed retry arms the timer again while the device is in D0, and issues no read.
#[test]
fn failed_recovery_rearms_the_timer() {
    let (state, mut m) = bluetooth();
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    let _parked = read_report(&state, &mut m);
    recovery_timer(&mut m, &state);
    assert_eq!(timer_starts(&m), 2);
    assert_eq!(pending_reads(&m).len(), 0);
    assert!(!state.device_configured());
}

/// The timer armed before a stop fires after the successful restart: the device is configured, so it
/// neither sends the mode switch again nor issues a read.
#[test]
fn stale_timer_after_successful_restart_does_nothing() {
    let (state, mut m) = bluetooth();
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(d0_entry(&state), 0);
    m.ext.mode_switch_status = 0;
    assert_eq!(self_managed_io_restart(&mut m, &state), 0);
    assert!(state.device_configured());
    let _calls = m.take_calls();
    recovery_timer(&mut m, &state);
    // The backlog finds nothing parked.
    assert_eq!(m.fw.calls, ["WdfIoQueueGetState=0"]);
    assert_eq!(m.ext.mode_switches.len(), 2);
}

/// An upper read parked between `D0Exit` and the restart gets its lower read from the restart.
#[test]
fn restart_resumes_reads_parked_while_stopped() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    let _parked = read_report(&state, &mut m);
    assert_eq!(pending_reads(&m).len(), 0, "no read for a stopped device");
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), 0);
    assert_eq!(pending_reads(&m).len(), 1);
}

/// After `D0Exit` neither the work item nor the timer sends a read.
#[test]
fn no_read_is_sent_after_d0_exit() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _parked = read_report(&state, &mut m);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    let _late = read_report(&state, &mut m);
    let _calls = m.take_calls();
    assert_eq!(recovery_work_item(&mut m, &state), None);
    recovery_timer(&mut m, &state);
    assert_eq!(m.fw.calls, Vec::<String>::new());
    assert_eq!(in_flight(&m), 0);
}

/// `D0Exit` runs while the first lower read is being sent (it was registered, its send has not
/// returned).
fn suspend_during_send(io: &mut Bt, _read: Read, _memory: Memory, _ticket: ReadTicket) {
    io.during_send = None;
    let state = io.ext.state.clone().expect("the test sets the state");
    let _exited = d0_exit(io, &state);
}

/// A suspend between the registration of a lower read and the return of its send: the suspend does
/// not cancel a read that is not sent yet; the sender cancels it once the send returned, with a
/// reference taken under the lock. Its completion is stale.
#[test]
fn a_suspend_during_the_send_cancels_the_read_once_it_is_sent() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    start(&state, &mut m);
    m.ext.state = Some(Rc::clone(&state));
    m.during_send = Some(suspend_during_send);
    let upper = read_report(&state, &mut m);
    let calls = m.take_calls();
    let at = |call: &str| {
        calls
            .iter()
            .position(|c| c == call)
            .unwrap_or_else(|| panic!("{call} in {calls:?}"))
    };
    assert!(at("WdfRequestSend(l1)=1") < at("WdfObjectReference(l1)"));
    assert!(at("WdfObjectReference(l1)") < at("WdfRequestCancelSentRequest(l1)"));
    assert_eq!(m.cancelled_labels(), "l1");
    assert_eq!(
        completed(&m, upper).map(|(status, _)| status),
        Some(STATUS_CANCELLED),
        "the suspend completed the parked read"
    );
    assert!(!state.device_configured());
    assert_eq!(
        complete_read(&mut m, &state, 1, STATUS_CANCELLED, 0, &read_buffer(&[], 0)),
        ReadCompletion::Stale
    );
}
