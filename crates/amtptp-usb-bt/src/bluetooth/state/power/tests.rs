use super::*;
use crate::bluetooth::state::{
    DeviceState, LowerReadClass, MAX_IMMEDIATE_READ_RETRIES, ReadAction,
};

/// In D0 with the source open, not configured.
fn ready() -> PowerState {
    let state = PowerState::new(false, false);
    state.enter_d0();
    state.open_source();
    state
}

fn ticket(start: SwitchStart) -> SwitchTicket {
    match start {
        SwitchStart::Send(ticket) => ticket,
        other @ (SwitchStart::Idle | SwitchStart::Configured | SwitchStart::Busy) => {
            panic!("expected a send, got {other:?}")
        }
    }
}

#[test]
fn a_switch_is_claimed_only_in_d0_with_the_source_open() {
    let state = PowerState::new(false, false);
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::Configure),
        SwitchStart::Idle
    );
    state.enter_d0();
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::Configure),
        SwitchStart::Idle
    );
    state.open_source();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(claimed.configures());
    let finished = state.finish_mode_switch(claimed, true);
    assert_eq!(
        finished,
        SwitchFinished {
            configured: true,
            retry: false,
            rerun: false
        }
    );
    assert!(state.load().configured());
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::Configure),
        SwitchStart::Configured
    );
}

/// Audit R7: the source closing while the switch runs starts a new epoch, so the switch cannot mark
/// the device configured afterwards (before, only `D0Exit` advanced the epoch).
#[test]
fn a_source_closing_during_the_switch_keeps_the_device_unconfigured() {
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.close_source();
    let finished = state.finish_mode_switch(claimed, true);
    assert!(!finished.configured && !finished.retry && !finished.rerun);
    assert!(!state.load().configured());
    // Closed and reopened (a cancelled removal) while the switch runs: the same flags, another
    // epoch.
    state.open_source();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.close_source();
    state.open_source();
    assert!(!state.finish_mode_switch(claimed, true).configured);
    assert!(!state.load().configured());
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
}

#[test]
fn a_failed_switch_asks_for_the_timer_only_while_nothing_changed() {
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, false).retry);
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.leave_d0();
    assert!(!state.finish_mode_switch(claimed, false).retry);
}

/// A caller that finds the claim taken leaves its request; the holder's release asks for the work
/// item, which then configures the device.
#[test]
fn a_caller_that_finds_the_claim_taken_is_answered_by_the_work_item() {
    let state = ready();
    let before_d0_exit = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    // D0Exit and the return to D0 while the switch runs; the restart finds the claim taken.
    state.leave_d0();
    state.enter_d0();
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::Configure),
        SwitchStart::Busy
    );
    let finished = state.finish_mode_switch(before_d0_exit, true);
    assert!(!finished.configured && !finished.retry && finished.rerun);
    assert!(!state.load().configured());
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::WorkItem));
    assert!(claimed.configures());
    assert!(state.finish_mode_switch(claimed, true).configured);
    // Without a request, the work item does not configure a device.
    let state = ready();
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Idle
    );
}

/// A report other than the multitouch report asks the work item, and only the work item, to send the
/// switch to a configured device again.
#[test]
fn another_report_asks_the_work_item_for_the_switch_again() {
    let device = DeviceState::new();
    let state = device.power();
    state.enter_d0();
    state.open_source();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    assert_eq!(
        device.on_read(LowerReadClass::OtherReport { report_id: 2 }),
        ReadAction::Retry
    );
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::Configure),
        SwitchStart::Configured
    );
    let again = ticket(state.begin_mode_switch(SwitchCaller::WorkItem));
    assert!(!again.configures());
    // A second request while the switch runs: the work item is asked to run again.
    state.request_mode_switch();
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Busy
    );
    let finished = state.finish_mode_switch(again, false);
    assert!(!finished.configured && !finished.retry && finished.rerun);
    assert!(state.load().configured(), "a failed switch again keeps it");
    // The request belongs to the epoch: D0Exit drops it.
    state.leave_d0();
    state.enter_d0();
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Idle
    );
}

#[test]
fn a_failed_read_unconfigures_only_the_device_it_saw() {
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    let seen = state.load();
    state.leave_d0();
    state.enter_d0();
    assert!(!state.unconfigure(seen), "another epoch");
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    let seen = state.load();
    assert!(state.unchanged_since(seen));
    assert!(state.unconfigure(seen));
    assert!(!state.unconfigure(seen), "already unconfigured");
    assert!(!state.load().configured());
}

/// The run of failed reads belongs to an epoch (before, `D0Exit` and the closing of the source kept
/// it).
#[test]
fn the_run_of_failed_reads_restarts_with_each_epoch() {
    let device = DeviceState::new();
    device.power().enter_d0();
    device.power().open_source();
    let failed = LowerReadClass::Failed { status: -1 };
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(device.on_read(failed), ReadAction::Retry);
    }
    device.power().close_source();
    device.power().open_source();
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(device.on_read(failed), ReadAction::Retry);
    }
    assert_eq!(device.on_read(failed), ReadAction::ArmTimer);
}

mod interleavings;
