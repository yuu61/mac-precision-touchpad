use super::*;

/// `prepare` + a successful send, as the glue registers a read.
fn sent<const N: usize>(tracker: &mut ReadTracker<u32, N>, read: u32) -> Option<ReadTicket> {
    let ticket = tracker.prepare(read)?;
    assert_eq!(
        tracker.complete_send(read, ticket, true),
        PostSendAction::None
    );
    Some(ticket)
}

#[test]
fn reads_fill_the_slots() {
    let mut tracker = ReadTracker::<u32, 2>::new();
    let first = sent(&mut tracker, 1).expect("free slot");
    let _second = sent(&mut tracker, 2).expect("free slot");
    assert_eq!(tracker.prepare(3), None);
    assert_eq!(tracker.in_flight(), 2);
    assert_eq!(tracker.finish(1, first), LowerReadOrigin::Current);
    assert_eq!(tracker.in_flight(), 1);
    assert!(sent(&mut tracker, 3).is_some());
}

#[test]
fn suspend_hands_out_the_reads_and_makes_them_stale() {
    let mut tracker = ReadTracker::<u32, 4>::new();
    let old = sent(&mut tracker, 10).expect("free slot");
    let reads = tracker.suspend();
    assert!(reads.iter().eq([10]));
    assert_eq!(tracker.in_flight(), 0);
    assert_eq!(tracker.epoch(), 1);
    let new = sent(&mut tracker, 11).expect("free slot");
    assert_eq!(tracker.finish(10, old), LowerReadOrigin::Stale);
    assert_eq!(tracker.in_flight(), 1);
    assert_eq!(tracker.finish(11, new), LowerReadOrigin::Current);
    assert!(tracker.suspend().iter().eq([]));
    assert_eq!(tracker.epoch(), 2);
}

#[test]
fn suspend_during_prepare_defers_cancel_until_send_succeeds() {
    let mut tracker = ReadTracker::<u32, 4>::new();
    let sent_t = sent(&mut tracker, 1).expect("slot");
    let prep_ok = tracker.prepare(2).expect("slot");
    let prep_fail = tracker.prepare(3).expect("slot");

    // Suspend hands out only already-sent read 1; 2 and 3 are still unsent!
    let suspended = tracker.suspend();
    assert!(suspended.iter().eq([1]));
    assert_eq!(tracker.in_flight(), 0);

    // Read 2's WdfRequestSend succeeds -> deferred CancelSent; completion is Stale.
    assert_eq!(
        tracker.complete_send(2, prep_ok, true),
        PostSendAction::CancelSent
    );
    assert_eq!(tracker.finish(2, prep_ok), LowerReadOrigin::Stale);

    // Read 3's WdfRequestSend fails -> DeleteUnsent (never cancelled as sent).
    assert_eq!(
        tracker.complete_send(3, prep_fail, false),
        PostSendAction::DeleteUnsent
    );
    assert_eq!(tracker.finish(1, sent_t), LowerReadOrigin::Stale);
}

#[test]
fn synchronous_completion_before_complete_send_is_safe_even_on_handle_reuse() {
    let mut tracker = ReadTracker::<u32, 2>::new();
    let t1 = tracker.prepare(42).expect("slot");

    // Completion runs inside WdfRequestSend, deletes handle 42, and another thread reuses 42!
    assert_eq!(tracker.finish(42, t1), LowerReadOrigin::Current);
    let t2 = tracker.prepare(42).expect("reused handle");

    // Outer thread's complete_send for t1 must NOT touch t2's slot.
    assert_eq!(tracker.complete_send(42, t1, true), PostSendAction::None);
    assert_eq!(tracker.in_flight(), 1);
    assert_eq!(tracker.complete_send(42, t2, true), PostSendAction::None);
    assert_eq!(tracker.finish(42, t2), LowerReadOrigin::Current);
}

mod interleavings;
