//! Who sends the mode switch, and what happens when the device or its source changes while one is
//! with the lower driver (HF-X1); which requests a switch answers, and the flush of the source's
//! queue after a configuring switch (HF-B8).

use std::rc::Rc;

use super::{in_flight, read_report, start, timer_starts};
use crate::common::SEND_FAIL;
use crate::model::{Bt, count, device, source_opens};
use amtptp_usb_bt::bluetooth::io::{
    d0_entry, d0_exit, recovery_timer, recovery_work_item, self_managed_io_init,
    self_managed_io_restart, source_query_remove, source_remove_canceled, source_remove_complete,
};
use amtptp_usb_bt::bluetooth::{DeviceState, SourcePhase};

/// A device whose first mode switch failed: in D0, source open, not configured, the timer started.
fn waiting_for_the_timer() -> (Rc<DeviceState>, Bt) {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    assert!(!state.device_configured());
    m.ext.mode_switch_status = 0;
    let _calls = m.take_calls();
    (state, m)
}

fn work_item_queued(m: &Bt) -> bool {
    count(&m.fw.calls, "WdfWorkItemEnqueue") > 0
}

/// The collection is surprise-removed while the timer's switch is with the lower driver.
fn source_removed(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _cancelled = source_remove_complete(m, &state);
}

/// A query-remove and its cancellation while the timer's switch is with the lower driver.
fn source_closes_and_reopens(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _cancelled = source_query_remove(m, &state);
    assert!(source_remove_canceled(m, &state));
}

/// The source is removed while the recovery timer's mode switch runs, and the switch then succeeds:
/// the device stays unconfigured and no timer is started (before, the switch marked the device
/// configured with its source closed). The source arriving again configures it.
#[test]
fn a_switch_that_outlives_its_source_does_not_configure_the_device() {
    let (state, mut m) = waiting_for_the_timer();
    let _parked = read_report(&state, &mut m);
    m.ext.during_mode_switch = Some(source_removed);
    recovery_timer(&mut m, &state);
    assert!(!state.device_configured());
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(timer_starts(&m), 0);
    assert_eq!(in_flight(&m), 0);

    source_opens(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 3);
    assert_eq!(in_flight(&m), 1, "the parked read gets its lower read");
}

/// The same with the removal cancelled before the switch returns: the source is open again, but in
/// another epoch, so the switch that was sent to the closed source still does not configure the
/// device; the work item the reopening queued does.
#[test]
fn a_switch_sent_before_a_cancelled_removal_does_not_configure_the_device() {
    let (state, mut m) = waiting_for_the_timer();
    let _parked = read_report(&state, &mut m);
    m.ext.during_mode_switch = Some(source_closes_and_reopens);
    recovery_timer(&mut m, &state);
    assert!(state.source_open() && !state.device_configured());
    assert_eq!(timer_starts(&m), 0);
    assert!(work_item_queued(&m));

    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert!(state.device_configured());
    assert_eq!(in_flight(&m), 1);
}

/// `D0Exit`, `D0Entry` and `SelfManagedIoRestart` while the recovery timer's mode switch runs (it can
/// take the full 5 s timeout).
fn power_cycle(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _exited = d0_exit(m, &state);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(m, &state), 0);
}

/// A mode switch that began before `D0Exit` is still running when the device returns to D0: the
/// restart does not send a second one, the stale switch cannot configure the device, and its sender
/// queues the work item, which configures it.
#[test]
fn a_stale_switch_hands_the_restart_to_the_work_item() {
    let (state, mut m) = waiting_for_the_timer();
    m.ext.during_mode_switch = Some(power_cycle);
    recovery_timer(&mut m, &state);
    assert_eq!(m.ext.mode_switches.len(), 2, "the restart sent no switch");
    assert!(!state.device_configured());
    assert_eq!(timer_starts(&m), 0);
    assert!(work_item_queued(&m));

    let _parked = read_report(&state, &mut m);
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 3);
    assert_eq!(in_flight(&m), 1);
}

/// The source reopens after a cancelled removal: the removal callback sends nothing (it must not
/// wait for a request to the target) and queues the work item, which configures the device.
#[test]
fn a_reopened_source_is_configured_by_the_work_item() {
    let state = DeviceState::new();
    let mut m = device();
    start(&state, &mut m);
    let _parked = read_report(&state, &mut m);
    assert_eq!(source_query_remove(&mut m, &state), 1);
    let _calls = m.take_calls();

    assert!(source_remove_canceled(&mut m, &state));
    assert_eq!(
        m.take_calls(),
        ["WdfIoTargetOpen(reopen)=00000000", "WdfWorkItemEnqueue"]
    );
    assert!(state.source_open() && !state.device_configured());
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert_eq!(in_flight(&m), 1);
}

/// The work item sends the switch again for a report other than the multitouch report; a second
/// request comes while it runs, and finds the claim taken.
fn another_request(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    state.power().request_mode_switch();
    assert_eq!(recovery_work_item(m, &state), None, "the claim is taken");
}

/// A configured device whose work item is about to send the switch again, with a second request
/// coming while it runs.
fn switching_again() -> (Rc<DeviceState>, Bt) {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    start(&state, &mut m);
    state.power().request_mode_switch();
    let _calls = m.take_calls();
    m.ext.during_mode_switch = Some(another_request);
    (state, m)
}

/// The switch answers a request that came while it was sent, when it succeeds (the report was
/// mostly sent before the trackpad took the switch). Before, the work item ran once more and sent
/// the switch a third time.
#[test]
fn a_request_during_a_switch_that_succeeds_is_answered_by_it() {
    let (state, mut m) = switching_again();
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert!(!work_item_queued(&m));
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(m.ext.mode_switches.len(), 2);
}

/// A switch that fails leaves the request: the work item runs once more and sends it again.
#[test]
fn a_request_during_a_switch_that_fails_runs_the_work_item_once_more() {
    let (state, mut m) = switching_again();
    m.ext.mode_switch_status = SEND_FAIL;
    assert_eq!(recovery_work_item(&mut m, &state), Some(SEND_FAIL));
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert!(work_item_queued(&m));
    assert!(state.device_configured());
    m.ext.mode_switch_status = 0;
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert_eq!(m.ext.mode_switches.len(), 3);
    assert_eq!(recovery_work_item(&mut m, &state), None);
}

/// The calls of `calls` from the first one that starts with `prefix`.
fn position(calls: &[String], prefix: &str) -> usize {
    calls
        .iter()
        .position(|call| call.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} in {calls:?}"))
}

/// A configuring switch that succeeded flushes the source's queue while the device is not yet
/// configured, and only then issues the reads that parked upper reads are missing. HIDCLASS queued
/// what the trackpad sent while no read was pending (stale frames, or mode-lost markers if the
/// trackpad came back in mouse mode); the first reads would have returned all of it at once, each
/// marker asking for another switch.
#[test]
fn a_configuring_switch_flushes_the_source_before_the_reads() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    let _parked = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 0, "no read without the source");
    let _calls = m.take_calls();
    source_opens(&mut m, &state);
    let calls = m.take_calls();
    let switch = position(&calls, "WdfIoTargetSendIoctlSynchronously(SET_FEATURE");
    let flush = position(
        &calls,
        "WdfIoTargetSendIoctlSynchronously(FLUSH_QUEUE)=00000000",
    );
    let read = position(&calls, "WdfRequestCreate");
    assert!(switch < flush && flush < read, "{calls:?}");
    assert_eq!(m.ext.flushed_configured, [false]);
    assert!(state.device_configured());
    assert_eq!(in_flight(&m), 1);
}

/// No flush after a configuring switch that failed, nor after a switch sent again to a configured
/// device: its reads are pending, so HIDCLASS completes them instead of queueing. A flush that
/// fails leaves the configuration as it is.
#[test]
fn only_a_configuring_switch_that_succeeded_flushes() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    m.ext.mode_switch_status = SEND_FAIL;
    start(&state, &mut m);
    assert!(!state.device_configured());
    assert_eq!(m.ext.flushed_configured, []);
    m.ext.mode_switch_status = 0;
    m.ext.flush_status = SEND_FAIL;
    recovery_timer(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(m.ext.flushed_configured, [false]);
    let _upper = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 1);
    state.power().request_mode_switch();
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert_eq!(m.ext.mode_switches.len(), 3);
    assert_eq!(m.ext.flushed_configured.len(), 1);
}

/// The work item configures the device for a restart that found the claim taken; when that switch
/// fails, the 2 s timer tries again.
#[test]
fn a_failed_switch_of_the_work_item_starts_the_timer() {
    let (state, mut m) = waiting_for_the_timer();
    m.ext.during_mode_switch = Some(power_cycle);
    recovery_timer(&mut m, &state);
    assert!(work_item_queued(&m));
    m.ext.mode_switch_status = SEND_FAIL;
    let _calls = m.take_calls();
    assert_eq!(recovery_work_item(&mut m, &state), Some(SEND_FAIL));
    assert_eq!(timer_starts(&m), 1);
    assert!(!work_item_queued(&m));
    assert!(!state.device_configured());
    m.ext.mode_switch_status = 0;
    recovery_timer(&mut m, &state);
    assert!(state.device_configured());
}
