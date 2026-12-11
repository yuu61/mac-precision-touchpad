//! Who sends the mode switch, and what happens when the device or its source changes while one is
//! with the lower driver (HF-X1).

use std::rc::Rc;

use super::{in_flight, read_report, start, timer_starts};
use crate::common::SEND_FAIL;
use crate::model::{Bt, count, device, source_opens};
use amtptp_usb_bt::bluetooth::io::{
    d0_entry, d0_exit, recovery_timer, recovery_work_item, self_managed_io_restart,
    source_query_remove, source_remove_canceled, source_remove_complete,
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
/// request that comes while it runs is answered by one more run, not by a second sender.
fn another_request(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    state.power().request_mode_switch();
    assert_eq!(recovery_work_item(m, &state), None, "the claim is taken");
}

#[test]
fn a_request_during_the_switch_again_runs_the_work_item_once_more() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    start(&state, &mut m);
    state.power().request_mode_switch();
    let _calls = m.take_calls();
    m.ext.during_mode_switch = Some(another_request);
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert!(work_item_queued(&m));
    assert_eq!(recovery_work_item(&mut m, &state), Some(0));
    assert_eq!(m.ext.mode_switches.len(), 3);
    assert_eq!(recovery_work_item(&mut m, &state), None);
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
