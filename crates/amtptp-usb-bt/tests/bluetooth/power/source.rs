//! Power and read behavior while the vendor collection opens and closes, and the source's phase in
//! the power word across its work item and its removal callbacks (R7).

use std::rc::Rc;

use super::{bluetooth, in_flight, read_report, start, timer_starts};
use crate::common::{FORMAT_FAIL, RESOURCE_FAIL, SEND_FAIL};
use crate::model::{
    Bt, SOURCE_OBJECTS, count, device, pending_reads, source_arrives, source_opens,
};
use amtptp_core::hid::status::{STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS};
use amtptp_usb_bt::bluetooth::io::source::OpenOutcome;
use amtptp_usb_bt::bluetooth::io::{
    add_device, close_source, d0_entry, d0_exit, open_source, recovery_timer, recovery_work_item,
    self_managed_io_init, self_managed_io_restart, source_query_remove, source_remove_canceled,
    source_remove_complete,
};
use amtptp_usb_bt::bluetooth::{DeviceState, SourcePhase};

fn device_failures(m: &Bt) -> usize {
    count(&m.fw.calls, "WdfDeviceSetFailed")
}

/// The position of `call` in `calls`.
fn at(calls: &[String], call: &str) -> usize {
    calls
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("{call} in {calls:?}"))
}

/// Until the data source opens, the start sends nothing and parks the upper reads; when it opens, the
/// mode switch goes out and every parked read gets its lower read.
#[test]
fn the_source_opening_configures_the_device_and_serves_parked_reads() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert!(!state.source_open() && !state.device_configured());
    assert!(m.fw.calls.is_empty(), "{:?}", m.fw.calls);
    let _first = read_report(&state, &mut m);
    let _second = read_report(&state, &mut m);
    assert_eq!((m.fw.parked.len(), pending_reads(&m).len()), (2, 0));
    let _calls = m.take_calls();

    source_opens(&mut m, &state);
    assert!(state.device_configured());
    let calls = m.take_calls();
    assert_eq!(
        calls[..2],
        ["WdfIoTargetOpen(source)=00000000", "SourceOpened"]
    );
    assert!(
        at(&calls, "SourceOpened")
            < at(
                &calls,
                "WdfIoTargetSendIoctlSynchronously(SET_FEATURE,f10201)=00000000"
            )
    );
    assert_eq!(m.ext.mode_switches.len(), 1);
    assert_eq!(
        m.ext.mode_switches[0].payload,
        [0xF1, 0x02, 0x01].as_slice()
    );
    assert_eq!(pending_reads(&m).len(), 2);
}

/// The source going away (query-remove) unconfigures the device, cancels the reads in flight and
/// closes the target for the removal; the upper reads stay parked. Nothing opens it again until the
/// removal completes; then the next arrival opens it and configures the device.
#[test]
fn the_source_closing_cancels_reads_and_the_next_arrival_reconfigures() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _first = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 1);
    let _calls = m.take_calls();

    assert_eq!(source_query_remove(&mut m, &state), 1);
    assert_eq!(state.source_phase(), SourcePhase::QueryRemoved);
    assert!(!state.device_configured());
    assert_eq!(m.cancelled_labels(), "l1");
    assert_eq!(
        m.fw.calls.last().map(String::as_str),
        Some("WdfIoTargetCloseForQueryRemove")
    );
    assert_eq!(in_flight(&m), 0);
    assert_eq!(m.fw.parked.len(), 1, "the upper read stays parked");
    // Nothing is sent while the source is closed, and an arrival opens nothing.
    let _second = read_report(&state, &mut m);
    assert_eq!(recovery_work_item(&mut m, &state), None);
    recovery_timer(&mut m, &state);
    assert_eq!(source_arrives(&mut m, &state), 0);
    assert_eq!(
        pending_reads(&m),
        [1],
        "only the cancelled read is with the lower driver"
    );
    assert_eq!(m.ext.mode_switches.len(), 1);

    let _calls = m.take_calls();
    assert_eq!(source_remove_complete(&mut m, &state), 0);
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(
        m.fw.calls.last().map(String::as_str),
        Some("WdfIoTargetClose")
    );
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert_eq!(in_flight(&m), 2, "both parked reads get a lower read");
}

/// A resume before the source opened does nothing (C: HF-B11 marked the device configured and failed
/// the restart); a resume with the source open sends the mode switch.
#[test]
fn restart_waits_for_the_source() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(!state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 0);

    source_opens(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 2);
}

/// The source opening while the device is out of D0 only records it; the restart configures.
#[test]
fn the_source_opening_out_of_d0_waits_for_the_restart() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    source_opens(&mut m, &state);
    assert!(!state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 1);
}

/// A query-remove of the collection while a lower read is being formatted.
fn source_closes(io: &mut Bt) {
    let state = io.ext.state.clone().expect("the test sets the state");
    let _cancelled = source_query_remove(io, &state);
}

/// A query-remove of the source between the word's load and the format of a lower read fails the
/// format: the read is dropped quietly and the device is not restarted. The same format failure
/// with the source still open restarts it.
#[test]
fn a_source_closing_during_a_lower_read_does_not_fail_the_device() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    start(&state, &mut m);
    m.ext.state = Some(Rc::clone(&state));
    m.during_format = Some(source_closes);
    m.faults.format = Some(STATUS_INVALID_DEVICE_STATE);
    let _req = read_report(&state, &mut m);
    assert!(!state.source_open());
    assert_eq!(device_failures(&m), 0, "{:?}", m.fw.calls);
    assert_eq!((in_flight(&m), pending_reads(&m).len()), (0, 0));
    assert_eq!(m.fw.parked.len(), 1, "the upper read stays parked");

    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    m.faults.format = Some(FORMAT_FAIL);
    let _req = read_report(&state, &mut m);
    assert_eq!(device_failures(&m), 1, "{:?}", m.fw.calls);
}

/// A device with the source's work item about to open the target: in D0 after the first start, one
/// upper read parked, and the device state where a hook can reach it.
fn opening() -> (Rc<DeviceState>, Bt) {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    let _parked = read_report(&state, &mut m);
    let _calls = m.take_calls();
    (state, m)
}

/// The collection is surprise-removed after its target opened, while the run checks it.
fn removed_during_the_check(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _cancelled = source_remove_complete(m, &state);
}

/// R7 (i): a surprise removal while the work item checks the target it opened. The removal ends the
/// opening, so the run neither publishes the target nor sends it the mode switch. Before, the
/// source's state, its published target and the power word were three atomics: the run published
/// the closed target after the removal, the word said the source was open, and the mode switch to
/// the closed target failed every 2 s until the next arrival.
#[test]
fn a_removal_while_the_target_is_checked_is_not_undone() {
    let (state, mut m) = opening();
    m.ext.during_open = Some(removed_during_the_check);
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert!(!state.device_configured());
    assert_eq!(
        m.take_calls(),
        [
            "WdfIoTargetOpen(source)=00000000",
            "WdfTimerStop(recovery)=0",
            "WdfIoTargetClose",
        ],
        "not published, no mode switch, no timer"
    );
    assert_eq!(m.ext.mode_switches.len(), 0);

    // The next arrival opens it.
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert!(state.device_configured());
    assert_eq!(in_flight(&m), 1);
}

/// A query-remove after the target opened, while the run checks it.
fn query_removed_during_the_check(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _cancelled = source_query_remove(m, &state);
}

/// R7 (ii): a query-remove while the work item checks the target. The run leaves the target to the
/// removal callbacks: it neither publishes nor closes it. A cancelled removal reopens it and the
/// recovery work item configures the device; a completed one closes it.
#[test]
fn a_query_remove_while_the_target_is_checked_leaves_it_to_the_callbacks() {
    for cancelled in [true, false] {
        let (state, mut m) = opening();
        m.ext.during_open = Some(query_removed_during_the_check);
        assert_eq!(source_arrives(&mut m, &state), 1);
        assert_eq!(state.source_phase(), SourcePhase::QueryRemoved);
        let calls = m.take_calls();
        assert_eq!(count(&calls, "WdfIoTargetClose"), 0, "{calls:?}");
        assert_eq!(count(&calls, "SourceOpened"), 0, "{calls:?}");
        assert_eq!(m.ext.mode_switches.len(), 0);

        if cancelled {
            assert!(source_remove_canceled(&mut m, &state));
            assert_eq!(state.source_phase(), SourcePhase::Open);
            assert!(!state.device_configured());
            assert_eq!(recovery_work_item(&mut m, &state), Some(0));
            assert!(state.device_configured());
            assert_eq!(in_flight(&m), 1);
        } else {
            assert_eq!(source_remove_complete(&mut m, &state), 0);
            assert_eq!(state.source_phase(), SourcePhase::Closed);
            assert_eq!(
                m.take_calls().last().map(String::as_str),
                Some("WdfIoTargetClose")
            );
            assert_eq!(source_arrives(&mut m, &state), 1);
            assert!(state.device_configured());
        }
    }
}

/// The collection is removed while the run checks it, and a new arrival's run (the work item can
/// run twice at once) opens the same target object again before the first run finishes.
fn removed_and_reopened_by_the_next_run(m: &mut Bt) {
    removed_during_the_check(m);
    let state = m.ext.state.clone().expect("the test sets the state");
    assert_eq!(source_arrives(m, &state), 1);
    assert!(state.device_configured());
}

/// R7 (iii): the first run's opening ended with the removal, so its finish cannot take the second
/// run's opening for its own (before, its compare-exchange `Opening` -> `Open` had no generation and
/// succeeded): the source is published and configured once, by the second run.
#[test]
fn a_run_whose_opening_was_removed_does_not_take_the_next_one() {
    let (state, mut m) = opening();
    m.ext.during_open = Some(removed_and_reopened_by_the_next_run);
    assert_eq!(source_arrives(&mut m, &state), 1);
    let calls = m.take_calls();
    assert_eq!(count(&calls, "SourceOpened"), 1, "{calls:?}");
    assert_eq!(count(&calls, "WdfIoTargetClose"), 1, "{calls:?}");
    assert_eq!(m.ext.mode_switches.len(), 1);
    assert_eq!(state.source_phase(), SourcePhase::Open);
    assert!(state.device_configured());
    assert_eq!(timer_starts(&m), 0);
}

/// The vendor collection arrives again and its work item runs while the removal callback closes the
/// target (a retry of the link, or another collection).
fn arrival_before_the_close(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    assert_eq!(
        source_arrives(m, &state),
        0,
        "the removal callbacks hold the source"
    );
}

/// The removal callback holds the source (`QueryRemoved`) until `WdfIoTargetClose` returned, after
/// a query-remove and after a surprise removal: a run of the work item meanwhile opens nothing.
/// After a query-remove WDF would let it open the target (its open state is already closed), and the
/// close would then close the target under the run, which would publish it with no removal
/// callbacks left to come. The link waits for the next run.
#[test]
fn a_run_while_the_removal_closes_the_target_opens_nothing() {
    for query_removed in [true, false] {
        let state = Rc::new(DeviceState::new());
        let mut m = device();
        m.ext.state = Some(Rc::clone(&state));
        start(&state, &mut m);
        if query_removed {
            let _cancelled = source_query_remove(&mut m, &state);
        }
        m.ext.before_close = Some(arrival_before_the_close);
        let _calls = m.take_calls();
        let _cancelled = source_remove_complete(&mut m, &state);
        assert_eq!(state.source_phase(), SourcePhase::Closed);
        let calls = m.take_calls();
        assert_eq!(
            count(&calls, "WdfIoTargetOpen(source)=00000000"),
            0,
            "{calls:?}"
        );
        assert_eq!(open_source(&mut m, &state), 1);
        assert!(state.device_configured());
    }
}

/// `D0Exit` after the target opened, while the run checks it.
fn d0_exit_during_the_check(m: &mut Bt) {
    let state = m.ext.state.clone().expect("the test sets the state");
    let _exited = d0_exit(m, &state);
}

/// A `D0Exit` while the run checks the target does not end the opening (it changes the epoch, not
/// the source's generation): the run publishes the source, and the restart configures the device.
#[test]
fn a_d0_exit_while_the_target_is_checked_does_not_strand_the_opening() {
    let (state, mut m) = opening();
    m.ext.during_open = Some(d0_exit_during_the_check);
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert_eq!(state.source_phase(), SourcePhase::Open);
    assert!(!state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), 0);
    assert!(state.device_configured());
}

/// A collection of another trackpad is closed again, after the run's claim ended in `Closed`; then
/// the next link is tried. One that fails to open is retried by name after 1 s.
#[test]
fn another_trackpads_collection_is_closed_and_a_failed_open_is_retried() {
    let (state, mut m) = opening();
    m.ext.open_outcomes = vec![OpenOutcome::OtherDevice, OpenOutcome::Failed(SEND_FAIL)];
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(
        m.take_calls(),
        ["WdfIoTargetOpen(source)=00000000", "WdfIoTargetClose"]
    );
    assert_eq!(source_arrives(&mut m, &state), 1);
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(
        m.take_calls(),
        [
            "WdfIoTargetOpen(source)=c000009d",
            "WdfTimerStart(source,-10000000)"
        ]
    );
    assert!(m.ext.links.retry_due());
    assert_eq!(open_source_again(&mut m, &state), 1);
    assert!(state.device_configured());
}

/// The source's retry timer queued the work item, which runs.
fn open_source_again(m: &mut Bt, state: &DeviceState) -> usize {
    open_source(m, state)
}

/// The reopening after a cancelled removal fails: the source is `Closed`, and its link is opened by
/// name after 1 s.
#[test]
fn a_failed_reopening_is_retried_by_name() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _cancelled = source_query_remove(&mut m, &state);
    m.ext.reopen_status = SEND_FAIL;
    let _calls = m.take_calls();
    assert!(!source_remove_canceled(&mut m, &state));
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(
        m.take_calls(),
        [
            "WdfIoTargetOpen(reopen)=c000009d",
            "WdfTimerStart(source,-10000000)"
        ]
    );
    assert!(m.ext.links.retry_due());
    assert_eq!(open_source_again(&mut m, &state), 1);
    assert!(state.device_configured());
}

/// `SelfManagedIoCleanup` closes an open source after cancelling its reads, and leaves a source
/// closed for a query-remove to its removal callbacks.
#[test]
fn cleanup_closes_only_an_open_source() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _req = read_report(&state, &mut m);
    let _calls = m.take_calls();
    assert!(close_source(&mut m, &state));
    assert_eq!(state.source_phase(), SourcePhase::Closed);
    assert_eq!(m.cancelled_labels(), "l1");
    assert_eq!(
        m.fw.calls.last().map(String::as_str),
        Some("WdfIoTargetClose")
    );
    assert!(!close_source(&mut m, &state));

    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _cancelled = source_query_remove(&mut m, &state);
    let _calls = m.take_calls();
    assert!(!close_source(&mut m, &state));
    assert_eq!(m.fw.calls, Vec::<String>::new());
    assert_eq!(state.source_phase(), SourcePhase::QueryRemoved);
}

/// `AddDevice` creates the data source's target, work item and retry timer after C's objects
/// (before, the first `SelfManagedIoInit` created them, and every use checked for NULL). A failure
/// to create one fails `AddDevice`.
#[test]
fn add_device_creates_the_source_objects_last() {
    let mut m = device();
    assert_eq!(add_device(&mut m), STATUS_SUCCESS);
    let names: Vec<&str> =
        m.fw.calls
            .iter()
            .map(|call| call.split('=').next().unwrap_or(call))
            .collect();
    assert_eq!(names[names.len() - 3..], SOURCE_OBJECTS);
    for (failing, name) in SOURCE_OBJECTS.iter().enumerate() {
        let mut m = device();
        m.ext.add_fault = Some((name, RESOURCE_FAIL));
        assert_eq!(add_device(&mut m), RESOURCE_FAIL, "{name}");
        let created =
            m.fw.calls
                .iter()
                .filter(|call| {
                    SOURCE_OBJECTS
                        .iter()
                        .any(|o| call.split('=').next() == Some(*o))
                })
                .count();
        assert_eq!(created, failing + 1, "{name}: nothing after it");
    }
}
