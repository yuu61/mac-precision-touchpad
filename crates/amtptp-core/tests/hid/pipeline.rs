//! The read pipeline (`amtptp_core::io::pipeline`) against the recording framework model: the order
//! of the framework calls, what is deleted on which path, and what the lock covers.

#[path = "../support/framework.rs"]
mod framework;

use amtptp_core::domain::{Contact, ContactMatching, ContactTracker};
use amtptp_core::domain::{Reporting, report_input};
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_CANCELLED, STATUS_DEVICE_DATA_ERROR,
    STATUS_INVALID_DEVICE_STATE, STATUS_NO_MORE_ENTRIES, STATUS_UNSUCCESSFUL,
};
use amtptp_core::io::delivery::EnqueueOutcome;
use amtptp_core::io::pipeline::{
    Delivered, DeliveryStep, IssueFailure, Issued, LowerReads as _, ReadRefused, admit_owed,
    cancel_in_flight_reads, deliver_to_parked_read, drain_completions, drain_parked_reads,
    issue_lower_read, park_upper_read, unserved_parked_reads,
};
use amtptp_core::io::read_tracker::{LowerReadOrigin, ReadTicket, ReadTracker};
use framework::{Framework, Memory, Model, Read};

type Io = Model<()>;

const RESOURCES: NtStatus = 0xC000_009A_u32 as NtStatus;

/// The tracker's own admission: a free slot.
fn admit(
    _: &mut Framework,
    reads: &mut ReadTracker<Read>,
    (): &mut (),
    read: Read,
) -> Result<ReadTicket, ()> {
    reads.prepare(read).ok_or(())
}

fn issue(io: &mut Io) -> Issued<()> {
    issue_lower_read(io, (), admit)
}

/// An upper read with a 4-byte output buffer, parked.
fn parked(io: &mut Io) -> u32 {
    let upper = io.new_upper(vec![0xEE; 4]);
    assert!(park_upper_read(io, upper));
    upper
}

/// One touching contact, so the tracker has something to remember.
fn touch(contacts: &mut ContactTracker) {
    let _frame = report_input(
        contacts,
        ContactMatching::Position,
        &[Contact {
            tip_switch: true,
            confidence: true,
            ..Contact::EMPTY
        }],
        false,
        Reporting {
            surface: true,
            button: true,
        },
    );
}

#[test]
fn a_sent_read_is_registered_before_the_send() {
    let mut io = Io::new(());
    assert_eq!(issue(&mut io), Issued::Sent);
    assert_eq!(
        io.take_calls(),
        [
            "WdfRequestCreate=l1",
            "WdfMemoryCreateFromLookaside=m1",
            "WdfIoTargetFormatRequestForInternalIoctl(l1,m1)=00000000",
            "WdfRequestSetCompletionRoutine(l1)",
            "WdfRequestSend(l1)=1",
        ]
    );
    assert_eq!(io.pipeline.reads.in_flight(), 1);
    assert_eq!(io.fw.pending_labels(), "l1");
}

#[test]
fn every_failed_step_deletes_what_was_created() {
    let mut io = Io::new(());
    io.faults.create = Some(RESOURCES);
    assert_eq!(
        issue(&mut io),
        Issued::Failed(IssueFailure::Create(RESOURCES))
    );
    assert_eq!(io.take_calls(), ["WdfRequestCreate=c000009a"]);

    io.faults.create = None;
    io.faults.memory = Some(RESOURCES);
    assert_eq!(
        issue(&mut io),
        Issued::Failed(IssueFailure::Memory(RESOURCES))
    );
    assert_eq!(
        io.take_calls(),
        [
            "WdfRequestCreate=l1",
            "WdfMemoryCreateFromLookaside=c000009a",
            "WdfObjectDelete(l1)",
        ]
    );

    io.faults.memory = None;
    io.faults.format = Some(STATUS_INVALID_DEVICE_STATE);
    assert_eq!(
        issue(&mut io),
        Issued::Failed(IssueFailure::Format(STATUS_INVALID_DEVICE_STATE))
    );
    assert_eq!(
        io.take_calls()[2..],
        [
            "WdfIoTargetFormatRequestForInternalIoctl(l2,m1)=c0000184",
            "WdfObjectDelete(m1)",
            "WdfObjectDelete(l2)",
        ]
    );

    io.faults.format = None;
    io.faults.send = true;
    assert_eq!(issue(&mut io), Issued::Failed(IssueFailure::Send));
    assert_eq!(
        io.take_calls()[3..],
        [
            "WdfRequestSetCompletionRoutine(l3)",
            "WdfRequestSend(l3)=0",
            "WdfObjectDelete(m2)",
            "WdfObjectDelete(l3)",
        ]
    );
    assert_eq!(io.pipeline.reads.in_flight(), 0);
    assert_eq!(io.fw.pending_labels(), "-");
}

#[test]
fn a_refused_read_is_deleted_unsent() {
    let mut io = Io::new(());
    let refused = issue_lower_read(&mut io, (), |_, _, (), _| {
        Err::<ReadTicket, _>("not configured")
    });
    assert_eq!(refused, Issued::Refused("not configured"));
    assert_eq!(
        io.take_calls()[3..],
        [
            "WdfRequestSetCompletionRoutine(l1)",
            "WdfObjectDelete(m1)",
            "WdfObjectDelete(l1)",
        ]
    );
}

/// A suspend that runs while `WdfRequestSend` is in progress does not cancel the read (it is not
/// sent yet). The sender cancels it once the send has succeeded, with a reference taken under the
/// lock.
#[test]
fn a_suspend_during_the_send_cancels_the_read_after_it() {
    fn suspend(io: &mut Io, _read: Read, _memory: Memory, _ticket: ReadTicket) {
        let cancelled = cancel_in_flight_reads(io, |pipeline| pipeline.reads.suspend());
        assert_eq!(cancelled, 0, "a read that is being sent is not cancelled");
    }
    let mut io = Io::new(());
    io.during_send = Some(suspend);
    assert_eq!(issue(&mut io), Issued::Sent);
    assert_eq!(
        io.take_calls()[4..],
        [
            "WdfRequestSend(l1)=1",
            "WdfObjectReference(l1)",
            "WdfRequestCancelSentRequest(l1)",
        ]
    );
    assert_eq!(io.pipeline.reads.in_flight(), 0);
    // The cancelled read completes as a stale one.
    let (_memory, ticket) = io.complete_lower(1);
    assert_eq!(io.pipeline.reads.finish(1, ticket), LowerReadOrigin::Stale);
}

/// The completion routine can run, and delete the read, before `WdfRequestSend` returns. The sender
/// then finds the read unregistered and does not touch it (the model panics on any call that names
/// a deleted read).
#[test]
fn a_read_that_completes_inside_the_send_is_left_alone() {
    fn complete(io: &mut Io, read: Read, memory: Memory, ticket: ReadTicket) {
        let (_memory, _ticket) = io.complete_lower(read);
        let origin = io.with_pipeline(|_, pipeline| pipeline.reads.finish(read, ticket));
        assert_eq!(origin, LowerReadOrigin::Current);
        io.delete_read(read);
        io.delete_read_memory(memory);
    }
    let mut io = Io::new(());
    io.during_send = Some(complete);
    assert_eq!(issue(&mut io), Issued::Sent);
    assert_eq!(
        io.take_calls()[4..],
        [
            "WdfRequestSend(l1)=1",
            "WdfObjectDelete(l1)",
            "WdfObjectDelete(m1)",
        ]
    );
    assert_eq!(io.pipeline.reads.in_flight(), 0);
}

#[test]
fn suspending_references_under_the_lock_and_cancels_outside_it() {
    let mut io = Io::new(());
    assert_eq!(issue(&mut io), Issued::Sent);
    assert_eq!(issue(&mut io), Issued::Sent);
    let _calls = io.take_calls();
    let cancelled = cancel_in_flight_reads(&mut io, |pipeline| {
        touch(&mut pipeline.delivery.contacts);
        pipeline.delivery.contacts.reset();
        pipeline.reads.suspend()
    });
    assert_eq!(cancelled, 2);
    assert_eq!(
        io.take_calls(),
        [
            "WdfObjectReference(l1)",
            "WdfObjectReference(l2)",
            "WdfRequestCancelSentRequest(l1)",
            "WdfRequestCancelSentRequest(l2)",
        ]
    );
    assert_eq!(io.cancelled_labels(), "l1,l2");
    assert_eq!(io.pipeline.reads.in_flight(), 0);
}

#[test]
fn unserved_reads_are_the_parked_ones_without_a_read_in_flight() {
    let mut io = Io::new(());
    for _ in 0..3 {
        let _upper = parked(&mut io);
    }
    assert_eq!(unserved_parked_reads(&mut io), 3);
    assert_eq!(issue(&mut io), Issued::Sent);
    assert_eq!(unserved_parked_reads(&mut io), 2);
}

/// [`issue_lower_read`] with the shared admission, for a device that reads (`configured`) or not.
fn issue_owed(io: &mut Io, configured: bool) -> Issued<ReadRefused> {
    issue_lower_read(io, (), |locked, reads, (), read| {
        admit_owed(locked, reads, configured, read)
    })
}

/// A lower read is admitted for a configured device, for a parked upper read that no read in flight
/// serves, into a free slot; the refusal names the first of those that fails.
#[test]
fn a_read_is_admitted_for_an_owed_parked_read_of_a_configured_device() {
    let mut io = Io::new(());
    assert_eq!(
        issue_owed(&mut io, true),
        Issued::Refused(ReadRefused::NotOwed)
    );
    let _upper = parked(&mut io);
    assert_eq!(
        issue_owed(&mut io, false),
        Issued::Refused(ReadRefused::NotConfigured)
    );
    assert_eq!(issue_owed(&mut io, true), Issued::Sent);
    assert_eq!(
        issue_owed(&mut io, true),
        Issued::Refused(ReadRefused::NotOwed),
        "the read in flight serves the parked read"
    );

    // More parked reads than the tracker has slots.
    for _ in 0..40 {
        let _upper = parked(&mut io);
    }
    let refused = loop {
        match issue_owed(&mut io, true) {
            Issued::Sent => {}
            other @ (Issued::Refused(_) | Issued::Failed(_)) => break other,
        }
    };
    assert_eq!(refused, Issued::Refused(ReadRefused::TooManyInFlight));
    assert!(unserved_parked_reads(&mut io) > 0);
    assert_eq!(
        issue_owed(&mut io, false),
        Issued::Refused(ReadRefused::NotConfigured),
        "checked first"
    );
}

#[test]
fn an_upper_read_the_queue_refuses_is_completed_with_that_status() {
    let mut io = Io::new(());
    io.faults.park = Some(STATUS_INVALID_DEVICE_STATE);
    let upper = io.new_upper(vec![0; 4]);
    assert!(!park_upper_read(&mut io, upper));
    assert_eq!(
        io.take_calls(),
        [
            "WdfRequestForwardToIoQueue(u1)=c0000184",
            "WdfRequestComplete(u1,c0000184,info=0)",
        ]
    );
    assert_eq!(io.fw.parked_labels(), "-");
}

/// Serves the oldest parked read with `report` and completes it.
fn deliver(io: &mut Io, report: Result<[u8; 4], NtStatus>) -> Option<(DeliveryStep, NtStatus)> {
    let delivered = io.with_pipeline(|locked, pipeline| {
        deliver_to_parked_read(locked, &mut pipeline.delivery, |_, contacts| {
            touch(contacts);
            report
        })
    });
    match delivered {
        Delivered::Queued {
            completion,
            failure,
        } => {
            drain_completions(io, completion);
            failure
        }
        Delivered::NoParkedRead(status) => panic!("no parked read: {status:#x}"),
    }
}

#[test]
fn a_delivered_report_commits_the_contacts_and_sets_the_length() {
    let mut io = Io::new(());
    let upper = parked(&mut io);
    let _calls = io.take_calls();
    assert_eq!(deliver(&mut io, Ok([1, 2, 3, 4])), None);
    assert_eq!(
        io.take_calls(),
        [
            "WdfIoQueueRetrieveNextRequest=u1",
            "WdfRequestRetrieveOutputMemory(u1)=00000000",
            "WdfMemoryCopyFromBuffer(u1,len=4)=00000000",
            "WdfRequestSetInformation(u1,4)",
            "WdfRequestComplete(u1,00000000,info=4)",
        ]
    );
    assert_eq!(io.fw.uppers[&upper].output, [1, 2, 3, 4]);
    assert!(io.pipeline.delivery.contacts.has_active_contacts());
}

/// A report that does not reach the host leaves the contacts as the host last saw them: the read
/// completes with the failure, and the next report still starts from the old contacts.
#[test]
fn a_report_that_is_not_delivered_does_not_commit_the_contacts() {
    let mut io = Io::new(());

    // No report.
    let _first = parked(&mut io);
    assert_eq!(
        deliver(&mut io, Err(STATUS_DEVICE_DATA_ERROR)),
        Some((DeliveryStep::Report, STATUS_DEVICE_DATA_ERROR))
    );
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());

    // No output memory.
    let _second = parked(&mut io);
    io.fw.output_memory_fault = Some(STATUS_UNSUCCESSFUL);
    assert_eq!(
        deliver(&mut io, Ok([0; 4])),
        Some((DeliveryStep::OutputMemory, STATUS_UNSUCCESSFUL))
    );
    io.fw.output_memory_fault = None;
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());

    // A buffer that is too short.
    let short = io.new_upper(vec![0xEE; 3]);
    assert!(park_upper_read(&mut io, short));
    let _calls = io.take_calls();
    assert_eq!(
        deliver(&mut io, Ok([0; 4])),
        Some((DeliveryStep::Copy, STATUS_BUFFER_TOO_SMALL))
    );
    assert_eq!(
        io.take_calls()[2..],
        [
            "WdfMemoryCopyFromBuffer(u3,len=4)=c0000023",
            "WdfRequestComplete(u3,c0000023,info=0)",
        ]
    );
    assert_eq!(io.fw.uppers[&short].output, [0xEE; 3]);
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
}

#[test]
fn without_a_parked_read_the_report_is_dropped() {
    let mut io = Io::new(());
    let delivered = io.with_pipeline(|locked, pipeline| {
        deliver_to_parked_read(locked, &mut pipeline.delivery, |_, contacts| {
            touch(contacts);
            Ok([0_u8; 4])
        })
    });
    assert_eq!(delivered, Delivered::NoParkedRead(STATUS_NO_MORE_ENTRIES));
    assert!(!io.pipeline.delivery.contacts.has_active_contacts());
}

/// Two processors make reports at once: the first becomes the drainer, the second only queues its
/// read. The drainer completes both, in the order the reports were made.
#[test]
fn upper_reads_complete_in_report_order() {
    let mut io = Io::new(());
    let first = parked(&mut io);
    let second = parked(&mut io);
    let _calls = io.take_calls();
    let (drainer, queued) = io.with_pipeline(|_, pipeline| {
        let completions = &mut pipeline.delivery.completions;
        (
            completions.enqueue((first, 0)),
            completions.enqueue((second, STATUS_CANCELLED)),
        )
    });
    // The parked reads were queued for completion without going through the manual queue.
    io.fw.parked.clear();
    assert_eq!(queued, EnqueueOutcome::Queued);
    drain_completions(&mut io, queued);
    assert_eq!(io.take_calls(), Vec::<String>::new());
    drain_completions(&mut io, drainer);
    assert_eq!(
        io.take_calls(),
        [
            "WdfRequestComplete(u1,00000000,info=0)",
            "WdfRequestComplete(u2,c0000120,info=0)",
        ]
    );
}

#[test]
fn draining_completes_every_parked_read() {
    let mut io = Io::new(());
    let _first = parked(&mut io);
    let _second = parked(&mut io);
    let _calls = io.take_calls();
    assert_eq!(drain_parked_reads(&mut io, STATUS_CANCELLED), 2);
    assert_eq!(
        io.take_calls(),
        [
            "WdfIoQueueRetrieveNextRequest=u1",
            "WdfRequestComplete(u1,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=u2",
            "WdfRequestComplete(u2,c0000120,info=0)",
            "WdfIoQueueRetrieveNextRequest=8000001a",
        ]
    );
}
