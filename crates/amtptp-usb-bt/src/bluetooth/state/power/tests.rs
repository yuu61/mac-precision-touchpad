use super::*;
use crate::bluetooth::state::{
    DeviceState, LowerReadClass, MAX_IMMEDIATE_READ_RETRIES, ReadAction,
};

/// The source work item opens the source: `Closed` -> `Opening` -> `Open`.
fn open_source(state: &PowerState) {
    let opening = state.begin_source_open().expect("the source is closed");
    assert!(state.finish_source_open(opening));
}

/// In D0 with the source open, not configured.
fn ready() -> PowerState {
    let state = PowerState::new(false, false);
    state.enter_d0();
    open_source(&state);
    state
}

/// `source_remove_complete`: `QueryRemoved` until the target is closed, then `Closed`.
fn remove(state: &PowerState) {
    state.query_remove_source();
    assert!(state.end_query_remove(false));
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
    open_source(&state);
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

/// HF-X1: the source closing while the switch runs starts a new epoch, so the switch cannot mark
/// the device configured afterwards (before, only `D0Exit` advanced the epoch).
#[test]
fn a_source_closing_during_the_switch_keeps_the_device_unconfigured() {
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    remove(&state);
    let finished = state.finish_mode_switch(claimed, true);
    assert!(!finished.configured && !finished.retry && !finished.rerun);
    assert!(!state.load().configured());
    // Closed and reopened (a cancelled removal) while the switch runs: the same phase, another
    // epoch.
    open_source(&state);
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.query_remove_source();
    assert!(state.end_query_remove(true));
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

/// A timeout and two refusals, as the mode switch's caller notes them: a run of three.
fn a_run_of_three(state: &PowerState) {
    assert_eq!(state.note_switch_failure(true), Some(1));
    assert_eq!(state.note_switch_failure(false), Some(2));
    assert_eq!(state.note_switch_failure(false), Some(3));
}

/// A run of failures starts only with a timeout; any failure goes on with it, a timeout too.
#[test]
fn a_run_of_failures_starts_with_a_timeout() {
    let state = ready();
    assert_eq!(state.note_switch_failure(false), None);
    assert_eq!(state.note_switch_failure(false), None);
    a_run_of_three(&state);
    assert_eq!(state.note_switch_failure(true), Some(4));
}

/// The run belongs to its epoch and to the unconfigured device: it ends when the device leaves D0,
/// when the source closes or is query-removed, and when a configuring switch succeeds. A switch
/// that fails leaves it to its caller.
#[test]
fn the_run_ends_with_its_epoch_or_a_configuration() {
    let state = ready();
    a_run_of_three(&state);
    state.leave_d0();
    assert_eq!(state.note_switch_failure(false), None, "leaving D0");

    let state = ready();
    a_run_of_three(&state);
    assert!(state.close_open_source());
    assert_eq!(state.note_switch_failure(false), None, "closing the source");

    let state = ready();
    a_run_of_three(&state);
    state.query_remove_source();
    assert_eq!(state.note_switch_failure(false), None, "a query-remove");

    let state = ready();
    a_run_of_three(&state);
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    assert_eq!(state.note_switch_failure(false), None, "a configuration");

    let state = ready();
    a_run_of_three(&state);
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, false).retry);
    assert_eq!(state.note_switch_failure(false), Some(4), "a failed switch");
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
    open_source(state);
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

/// Whether a report's request for the switch is in the word.
fn switch_wanted(state: &PowerState) -> bool {
    state.word.load(Ordering::SeqCst) & SWITCH_WANTED != 0
}

/// A switch of either kind that succeeds while nothing changed answers the reports that asked
/// for a switch while it was sent; one that fails leaves the request for the work item. A `D0Exit`
/// or the source's closing drops the requests made before it, and leaves one made after it while
/// the overtaken switch is sent. Before, every such request ran the work item once more.
#[test]
fn a_switch_that_succeeds_answers_the_requests_made_while_it_was_sent() {
    // A configuring switch.
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.request_mode_switch();
    let finished = state.finish_mode_switch(claimed, true);
    assert!(finished.configured && !finished.rerun);
    assert!(!switch_wanted(&state));
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Configured
    );

    // The same switch, failed.
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.request_mode_switch();
    let finished = state.finish_mode_switch(claimed, false);
    assert!(finished.retry && finished.rerun);
    assert!(switch_wanted(&state));

    // The same switch, overtaken by a power cycle.
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    state.leave_d0();
    state.enter_d0();
    state.request_mode_switch();
    let finished = state.finish_mode_switch(claimed, true);
    assert!(!finished.configured && finished.rerun);
    assert!(switch_wanted(&state));

    // A switch sent again to a configured device.
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    state.request_mode_switch();
    let again = ticket(state.begin_mode_switch(SwitchCaller::WorkItem));
    state.request_mode_switch();
    assert!(!state.finish_mode_switch(again, true).rerun);
    assert!(!switch_wanted(&state));
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Configured
    );

    // The same switch, failed.
    state.request_mode_switch();
    let again = ticket(state.begin_mode_switch(SwitchCaller::WorkItem));
    state.request_mode_switch();
    assert!(state.finish_mode_switch(again, false).rerun);
    assert!(switch_wanted(&state));
    assert!(state.load().configured());

    // The same switch, overtaken by the closing of the source and its return.
    let again = ticket(state.begin_mode_switch(SwitchCaller::WorkItem));
    assert!(state.close_open_source());
    open_source(&state);
    state.request_mode_switch();
    assert!(state.finish_mode_switch(again, true).rerun);
    assert!(switch_wanted(&state));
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
    open_source(device.power());
    let failed = LowerReadClass::Failed { status: -1 };
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(device.on_read(failed), ReadAction::Retry);
    }
    remove(device.power());
    open_source(device.power());
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(device.on_read(failed), ReadAction::Retry);
    }
    assert_eq!(device.on_read(failed), ReadAction::ArmTimer);
}

/// One opening at a time: a second run of the work item finds the source `Opening` or `Open` and
/// opens nothing. An opening that fails leaves the source `Closed` for the next arrival.
#[test]
fn the_source_is_opened_by_one_run_at_a_time() {
    let state = PowerState::new(false, false);
    let first = state.begin_source_open().expect("closed");
    assert_eq!(state.load().phase(), SourcePhase::Opening);
    assert_eq!(state.begin_source_open(), None);
    assert!(state.abort_source_open(first));
    assert_eq!(state.load().phase(), SourcePhase::Closed);
    assert!(!state.finish_source_open(first), "an ended opening");
    let second = state.begin_source_open().expect("closed again");
    assert_ne!(second, first, "another generation");
    assert!(state.finish_source_open(second));
    assert_eq!(state.load().phase(), SourcePhase::Open);
    assert_eq!(state.begin_source_open(), None);
    assert!(!state.abort_source_open(second));
    assert_eq!(state.load().phase(), SourcePhase::Open);
}

/// A `D0Exit` and the return to D0 while the target is being opened change the epoch, not the
/// opening: the run still publishes the source.
#[test]
fn a_power_cycle_does_not_end_an_opening() {
    let state = PowerState::new(false, false);
    state.enter_d0();
    let opening = state.begin_source_open().expect("closed");
    state.leave_d0();
    state.enter_d0();
    assert!(state.finish_source_open(opening));
    assert_eq!(state.load().phase(), SourcePhase::Open);
}

/// The collection is surprise-removed while a run checks it, and the next arrival's run begins
/// before the first one finishes. The first run's ticket is of an ended opening, so it neither
/// publishes the source nor closes it; the second one does (the target object is the same: before,
/// the first run's compare-exchange took the second run's `Opening` for its own).
#[test]
fn a_removal_ends_an_opening_and_the_next_run_owns_the_next() {
    let state = PowerState::new(false, false);
    let first = state.begin_source_open().expect("closed");
    remove(&state);
    assert_eq!(state.load().phase(), SourcePhase::Closed);
    let second = state.begin_source_open().expect("closed by the removal");
    assert!(!state.finish_source_open(first));
    assert!(!state.abort_source_open(first));
    assert_eq!(state.load().phase(), SourcePhase::Opening);
    assert!(state.finish_source_open(second));
    assert_eq!(state.load().phase(), SourcePhase::Open);
    // The generation has three bits: it wraps, and a ticket of the same opening still holds.
    for _ in 0..9 {
        remove(&state);
        let opening = state.begin_source_open().expect("closed");
        assert!(state.finish_source_open(opening));
    }
}

/// A query-remove while a run checks the target ends the opening: the run does not publish it, and
/// the removal callbacks reopen it (`Open`, with a request to configure) or close it. Nothing but
/// them leaves `QueryRemoved`.
#[test]
fn a_query_remove_ends_an_opening_and_its_callbacks_own_the_source() {
    for reopened in [true, false] {
        let state = PowerState::new(false, false);
        state.enter_d0();
        let opening = state.begin_source_open().expect("closed");
        state.query_remove_source();
        assert!(!state.finish_source_open(opening));
        assert!(!state.abort_source_open(opening));
        assert_eq!(state.begin_source_open(), None, "an arrival meanwhile");
        assert!(!state.close_open_source());
        assert_eq!(state.load().phase(), SourcePhase::QueryRemoved);
        assert!(state.end_query_remove(reopened));
        if reopened {
            assert_eq!(state.load().phase(), SourcePhase::Open);
            // The request: the work item configures the device.
            assert!(ticket(state.begin_mode_switch(SwitchCaller::WorkItem)).configures());
        } else {
            assert_eq!(state.load().phase(), SourcePhase::Closed);
        }
        assert!(!state.end_query_remove(reopened), "only from QueryRemoved");
    }
}

/// Only a query-remove's callbacks end it: in any other phase, the end of a cancelled removal
/// changes nothing (it relies on the removal callbacks of one target not overlapping).
#[test]
fn a_cancelled_removal_changes_nothing_outside_its_query_remove() {
    let closed = PowerState::new(false, false);
    let opening = PowerState::new(false, false);
    let _ticket = opening.begin_source_open().expect("closed");
    for state in [closed, opening, ready()] {
        for reopened in [true, false] {
            let before = state.load();
            assert!(!state.end_query_remove(reopened));
            assert_eq!(state.load(), before, "{:?}", before.phase());
        }
    }
}

/// The removal callbacks and the device's cleanup move the source from the phases they own, and
/// each starts a new epoch when the source leaves `Open`.
#[test]
fn every_close_of_an_open_source_starts_a_new_epoch() {
    for close in [
        PowerState::query_remove_source as fn(&PowerState),
        remove,
        |state: &PowerState| assert!(state.close_open_source()),
    ] {
        let state = ready();
        let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
        assert!(state.finish_mode_switch(claimed, true).configured);
        let seen = state.load();
        close(&state);
        assert!(!state.load().source_open() && !state.load().configured());
        assert!(!state.unchanged_since(seen));
    }
    let state = PowerState::new(false, false);
    assert!(!state.close_open_source(), "closed already");
    assert_eq!(state.load().phase(), SourcePhase::Closed);
}

mod interleavings;
