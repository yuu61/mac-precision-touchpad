//! The read pipeline of a driver that answers `IOCTL_HID_READ_REPORT` itself.
//!
//! HIDCLASS sends *upper reads*, which the driver parks in a manual queue. A driver that has to ask
//! its device for every report issues one *lower read* per parked read; when a report is ready, the
//! oldest parked read takes it. Reports are produced on several processors at once, so one lock
//! guards the lower reads in flight, the contacts the host last saw and the order in which upper
//! reads complete ([`ReadPipeline`]).
//!
//! This module holds the order of the framework calls and every decision that does not depend on the
//! transport. The calls themselves are behind traits:
//! - [`UpperReads`] and [`LowerReads`]: the calls made while the lock is not held;
//! - [`LockedIo`] and [`LockedReads`]: the only calls available while it is held. None of them sends,
//!   cancels or completes a request, so none can run a callback of the driver inside the lock.
//!
//! A driver implements each method with one framework call, and the host tests implement them with a
//! recording model, so both run the sequences below.

use super::delivery::{CompletionQueue, EnqueueOutcome};
use super::read_tracker::{PostSendAction, ReadTicket, ReadTracker, SuspendedReads};
use crate::domain::ContactTracker;
use crate::hid::status::{NtStatus, STATUS_SUCCESS, nt_success};

/// What serving a parked upper read needs under the lock.
#[derive(Debug)]
pub struct Delivery<U> {
    /// The contacts of the last report the host received.
    pub contacts: ContactTracker,
    /// Upper reads waiting for their completion, in the order their reports were made.
    pub completions: CompletionQueue<(U, NtStatus)>,
}

impl<U> Delivery<U> {
    /// No contacts and nothing to complete.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            contacts: ContactTracker::new(),
            completions: CompletionQueue::new(),
        }
    }
}

impl<U> Default for Delivery<U> {
    fn default() -> Self {
        Self::new()
    }
}

/// The state behind the pipeline lock of a driver that issues its own lower reads.
///
/// `S` is what the driver keeps under the same lock (`()` when it keeps nothing there), so that a
/// decision about the driver's state and the registration of a read happen in one hold of the lock.
#[derive(Debug)]
pub struct ReadPipeline<R, U, S = ()> {
    /// The lower reads in flight and the epoch that makes the ones of a suspended device stale.
    pub reads: ReadTracker<R>,
    /// Contacts and completions.
    pub delivery: Delivery<U>,
    /// The driver's own state.
    pub session: S,
}

impl<R: Copy, U, S> ReadPipeline<R, U, S> {
    /// No reads in flight, no contacts, nothing to complete, and the driver's state `session`.
    #[must_use]
    pub const fn with_session(session: S) -> Self {
        Self {
            reads: ReadTracker::new(),
            delivery: Delivery::new(),
            session,
        }
    }
}

impl<R: Copy, U> ReadPipeline<R, U> {
    /// No reads in flight, no contacts, nothing to complete.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_session(())
    }
}

impl<R: Copy, U, S: Default> Default for ReadPipeline<R, U, S> {
    fn default() -> Self {
        Self::with_session(S::default())
    }
}

/// `KeQueryPerformanceCounter`, callable at any IRQL.
pub trait Clock {
    /// The current counter value.
    fn query_performance_counter(&mut self) -> i64;
    /// The counter's frequency in ticks per second.
    fn query_performance_frequency(&mut self) -> i64;
}

/// The framework calls allowed while the pipeline lock is held.
pub trait LockedIo: Clock {
    /// A parked upper read.
    type Upper: Copy;
    /// The output memory of an upper read.
    type Output: Copy;

    /// `WdfIoQueueRetrieveNextRequest` on the manual queue of parked reads. The caller owns the
    /// request it returns and must complete it (outside the lock).
    ///
    /// # Errors
    /// The status of the call when no read is parked.
    fn retrieve_parked_read(&mut self) -> Result<Self::Upper, NtStatus>;

    /// `WdfRequestRetrieveOutputMemory`.
    ///
    /// # Errors
    /// The status of the call.
    fn retrieve_output_memory(&mut self, upper: Self::Upper) -> Result<Self::Output, NtStatus>;

    /// `WdfMemoryCopyFromBuffer(memory, 0, report)`.
    fn copy_to_memory(&mut self, memory: Self::Output, report: &[u8]) -> NtStatus;

    /// `WdfRequestSetInformation`.
    fn set_information(&mut self, upper: Self::Upper, information: usize);
}

/// [`LockedIo`] of a driver that issues lower reads.
pub trait LockedReads: LockedIo {
    /// A lower read.
    type Read: Copy;

    /// `WdfObjectReference`: keeps the handle valid until [`LowerReads::cancel_read`], which runs once
    /// the lock is released and the read's completion may already have deleted it.
    fn reference_read(&mut self, read: Self::Read);

    /// `WdfIoQueueGetState`: the number of parked upper reads. Read under the lock, so that it agrees
    /// with the reads in flight: a completion takes a parked read and unregisters its lower read in
    /// one hold of the lock.
    fn parked_read_count(&mut self) -> usize;
}

/// The framework calls on upper reads, made while the pipeline lock is not held.
pub trait UpperReads: Clock {
    /// A parked upper read.
    type Upper: Copy;
    /// The calls available under the lock.
    type Locked: LockedIo<Upper = Self::Upper>;

    /// `WdfRequestForwardToIoQueue` to the manual queue of parked reads.
    fn park_read(&mut self, upper: Self::Upper) -> NtStatus;

    /// `WdfRequestComplete`.
    fn complete_upper(&mut self, upper: Self::Upper, status: NtStatus);

    /// Runs `f` while holding the pipeline lock.
    fn with_delivery<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut Self::Locked, &mut Delivery<Self::Upper>) -> T;
}

/// The framework calls of a driver that issues its own lower reads, made while the pipeline lock is
/// not held.
pub trait LowerReads: UpperReads {
    /// The I/O target the reads go to.
    type Target: Copy;
    /// A lower read.
    type Read: Copy + PartialEq;
    /// The memory a lower read reads into.
    type Memory: Copy;
    /// The calls available under the lock: [`UpperReads::Locked`] of the same driver.
    type LockedReads: LockedReads<Upper = Self::Upper, Read = Self::Read>;
    /// The driver's own state under the lock ([`ReadPipeline::session`]).
    type Session;

    /// `WdfRequestCreate`, with the device as parent.
    ///
    /// # Errors
    /// The status of the call.
    fn create_read(&mut self, target: Self::Target) -> Result<Self::Read, NtStatus>;

    /// `WdfMemoryCreateFromLookaside`.
    ///
    /// # Errors
    /// The status of the call.
    fn create_read_memory(&mut self, read: Self::Read) -> Result<Self::Memory, NtStatus>;

    /// Formats `read` for `target` with `memory` as its output.
    fn format_read(
        &mut self,
        target: Self::Target,
        read: Self::Read,
        memory: Self::Memory,
    ) -> NtStatus;

    /// `WdfRequestSetCompletionRoutine`. The routine deletes `read` and then `memory`.
    fn set_read_completion(&mut self, read: Self::Read, memory: Self::Memory);

    /// `WdfRequestSend`, asynchronous. On `true` the completion routine owns the read; it may have
    /// run, and deleted the read, before this returns.
    fn send_read(&mut self, target: Self::Target, read: Self::Read, ticket: ReadTicket) -> bool;

    /// `WdfRequestCancelSentRequest`, then drops the reference [`LockedReads::reference_read`] took.
    fn cancel_read(&mut self, read: Self::Read);

    /// `WdfObjectDelete` of a read that is not pending.
    fn delete_read(&mut self, read: Self::Read);

    /// `WdfObjectDelete` of the memory of a read that is not pending.
    fn delete_read_memory(&mut self, memory: Self::Memory);

    /// Runs `f` while holding the pipeline lock: the lock of [`UpperReads::with_delivery`], which
    /// here also guards the lower reads.
    fn with_pipeline<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(
            &mut Self::LockedReads,
            &mut ReadPipeline<Self::Read, Self::Upper, Self::Session>,
        ) -> T;
}

/// A lower read that completed, as its completion routine sees it.
#[derive(Clone, Copy, Debug)]
pub struct CompletedRead<'a, R, M> {
    /// The read. It is no longer pending, and nothing has deleted it yet.
    pub read: R,
    /// Its memory.
    pub memory: M,
    /// The ticket it was sent with.
    pub ticket: ReadTicket,
    /// `WdfRequestGetStatus`.
    pub status: NtStatus,
    /// `WdfRequestGetInformation`.
    pub information: usize,
    /// The whole buffer of `memory`.
    pub packet: &'a [u8],
}

/// The framework call of [`issue_lower_read`] that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueFailure {
    /// `WdfRequestCreate`.
    Create(NtStatus),
    /// `WdfMemoryCreateFromLookaside`.
    Memory(NtStatus),
    /// The format call.
    Format(NtStatus),
    /// `WdfRequestSend` returned `FALSE`.
    Send,
}

/// What [`issue_lower_read`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issued<E> {
    /// The read was sent. A suspend that ran during the send has cancelled it again.
    Sent,
    /// `admit` refused the read. Nothing was sent.
    Refused(E),
    /// A framework call failed. Nothing was sent.
    Failed(IssueFailure),
}

/// Parks an upper read. A read the queue refuses is completed with that status. Returns whether the
/// read is parked.
pub fn park_upper_read<Io: UpperReads>(io: &mut Io, upper: Io::Upper) -> bool {
    let status = io.park_read(upper);
    if nt_success(status) {
        true
    } else {
        io.complete_upper(upper, status);
        false
    }
}

/// Creates, formats, registers and sends one lower read.
///
/// `admit` runs under the lock, before the send, with the calls allowed there and the driver's state
/// of the same hold ([`ReadPipeline::session`]). It registers the read ([`ReadTracker::prepare`])
/// unless the device may not read now, or no parked read is owed one ([`admit_owed`]). The result of
/// the send is recorded under the lock again (`ReadTracker::complete_send`). So a suspend that runs
/// during the send cancels the read only once the send has succeeded.
///
/// Whatever was created is deleted on every path that does not send it: the memory first, then the
/// read.
pub fn issue_lower_read<Io, E, A>(io: &mut Io, target: Io::Target, admit: A) -> Issued<E>
where
    Io: LowerReads,
    A: FnOnce(
        &mut Io::LockedReads,
        &mut ReadTracker<Io::Read>,
        &mut Io::Session,
        Io::Read,
    ) -> Result<ReadTicket, E>,
{
    let read = match io.create_read(target) {
        Ok(read) => read,
        Err(status) => return Issued::Failed(IssueFailure::Create(status)),
    };
    let memory = match io.create_read_memory(read) {
        Ok(memory) => memory,
        Err(status) => {
            io.delete_read(read);
            return Issued::Failed(IssueFailure::Memory(status));
        }
    };
    let status = io.format_read(target, read, memory);
    if !nt_success(status) {
        io.delete_read_memory(memory);
        io.delete_read(read);
        return Issued::Failed(IssueFailure::Format(status));
    }
    io.set_read_completion(read, memory);
    let ticket = match io.with_pipeline(|locked, pipeline| {
        admit(locked, &mut pipeline.reads, &mut pipeline.session, read)
    }) {
        Ok(ticket) => ticket,
        Err(refused) => {
            io.delete_read_memory(memory);
            io.delete_read(read);
            return Issued::Refused(refused);
        }
    };
    let sent = io.send_read(target, read, ticket);
    // From here on the completion routine may have deleted `read` and `memory`. Only the tracker
    // still names the read, by its ticket.
    let action = io.with_pipeline(|locked, pipeline| {
        let action = pipeline.reads.complete_send(read, ticket, sent);
        if action == PostSendAction::CancelSent {
            // Still registered, so its completion has not deleted it yet.
            locked.reference_read(read);
        }
        action
    });
    match action {
        PostSendAction::None => Issued::Sent,
        PostSendAction::CancelSent => {
            io.cancel_read(read);
            Issued::Sent
        }
        PostSendAction::DeleteUnsent => {
            io.delete_read_memory(memory);
            io.delete_read(read);
            Issued::Failed(IssueFailure::Send)
        }
    }
}

/// The number of parked upper reads that no lower read in flight serves, under the lock.
///
/// Both counts come from the same hold of the lock. Counted apart, a read parked by the dispatch
/// path, or served by a completion, between the two counts is owed a lower read twice; the extra
/// read later finds no parked read and its report is dropped (SPI-X15, HF-X2).
pub fn owed_reads<L: LockedReads, const N: usize>(
    locked: &mut L,
    reads: &ReadTracker<L::Read, N>,
) -> usize {
    locked.parked_read_count().saturating_sub(reads.in_flight())
}

/// Why [`admit_owed`] refused a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadRefused {
    /// The device does not read now: it is not configured, or it was failed.
    NotConfigured,
    /// Every parked upper read already has a lower read in flight ([`owed_reads`]): another path
    /// issued the read this one was for (SPI-X15, HF-X2).
    NotOwed,
    /// All the tracker's slots are taken.
    TooManyInFlight,
}

/// The admission of every driver that issues one lower read per parked upper read, for the `admit`
/// of [`issue_lower_read`]: registers `read` if the device reads now (`configured`, which the driver
/// judges in the same hold of the lock), a parked upper read is owed a lower read ([`owed_reads`]),
/// and a slot is free.
///
/// # Errors
/// [`ReadRefused`] for the first of those that fails, in that order.
pub fn admit_owed<L: LockedReads, const N: usize>(
    locked: &mut L,
    reads: &mut ReadTracker<L::Read, N>,
    configured: bool,
    read: L::Read,
) -> Result<ReadTicket, ReadRefused> {
    if !configured {
        return Err(ReadRefused::NotConfigured);
    }
    if owed_reads(locked, reads) == 0 {
        return Err(ReadRefused::NotOwed);
    }
    reads.prepare(read).ok_or(ReadRefused::TooManyInFlight)
}

/// [`owed_reads`], taking the lock.
pub fn unserved_parked_reads<Io: LowerReads>(io: &mut Io) -> usize {
    io.with_pipeline(|locked, pipeline| owed_reads(locked, &pipeline.reads))
}

/// Suspends the pipeline with `suspend` (under the lock), then cancels every sent read it handed
/// out. Returns how many were cancelled.
///
/// Each read is referenced under the lock, where its completion cannot have deleted it yet, and
/// cancelled once the lock is released, because the cancel can run the completion routine.
pub fn cancel_in_flight_reads<Io, S>(io: &mut Io, suspend: S) -> usize
where
    Io: LowerReads,
    S: FnOnce(&mut ReadPipeline<Io::Read, Io::Upper, Io::Session>) -> SuspendedReads<Io::Read>,
{
    let suspended = io.with_pipeline(|locked, pipeline| {
        let suspended = suspend(pipeline);
        for read in suspended.iter() {
            locked.reference_read(read);
        }
        suspended
    });
    let mut cancelled = 0_usize;
    for read in suspended.iter() {
        io.cancel_read(read);
        cancelled += 1;
    }
    cancelled
}

/// Completes every parked upper read with `status`. Returns how many there were.
pub fn drain_parked_reads<Io: UpperReads>(io: &mut Io, status: NtStatus) -> usize {
    let mut drained = 0_usize;
    while let Ok(upper) = io.with_delivery(|locked, _| locked.retrieve_parked_read()) {
        io.complete_upper(upper, status);
        drained += 1;
    }
    drained
}

/// The step of [`deliver_to_parked_read`] that failed for an upper read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryStep {
    /// `build` made no report.
    Report,
    /// `WdfRequestRetrieveOutputMemory`.
    OutputMemory,
    /// `WdfMemoryCopyFromBuffer`.
    Copy,
}

/// What [`deliver_to_parked_read`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivered<U> {
    /// No upper read was parked (the status of the retrieve). The report is dropped and the
    /// contacts stay as the host last saw them.
    NoParkedRead(NtStatus),
    /// An upper read was taken from the queue.
    Queued {
        /// Its completion, for [`drain_completions`] once the lock is released.
        completion: EnqueueOutcome<(U, NtStatus)>,
        /// The step that failed and the status the read completes with, or `None` when the read got
        /// its report.
        failure: Option<(DeliveryStep, NtStatus)>,
    },
}

/// Serves the oldest parked upper read, under the lock.
///
/// `build` makes the report from a copy of the contacts. The copy replaces the contacts only when
/// the report reached the read's buffer, so a report that is dropped or fails to copy never makes
/// the host miss a liftoff. On success `Information` is the report length.
pub fn deliver_to_parked_read<L, B, const N: usize>(
    locked: &mut L,
    delivery: &mut Delivery<L::Upper>,
    build: B,
) -> Delivered<L::Upper>
where
    L: LockedIo,
    B: FnOnce(&mut L, &mut ContactTracker) -> Result<[u8; N], NtStatus>,
{
    let upper = match locked.retrieve_parked_read() {
        Ok(upper) => upper,
        Err(status) => return Delivered::NoParkedRead(status),
    };
    let mut staged = delivery.contacts;
    let failure = match build(locked, &mut staged) {
        Err(status) => Some((DeliveryStep::Report, status)),
        Ok(report) => match locked.retrieve_output_memory(upper) {
            Err(status) => Some((DeliveryStep::OutputMemory, status)),
            Ok(memory) => {
                let status = locked.copy_to_memory(memory, &report);
                if nt_success(status) {
                    delivery.contacts = staged;
                    locked.set_information(upper, N);
                    None
                } else {
                    Some((DeliveryStep::Copy, status))
                }
            }
        },
    };
    let status = failure.map_or(STATUS_SUCCESS, |(_, failed)| failed);
    Delivered::Queued {
        completion: delivery.completions.enqueue((upper, status)),
        failure,
    }
}

/// Completes the upper reads of `completion` in the order their reports were made. Call it once
/// the lock is released.
pub fn drain_completions<Io: UpperReads>(
    io: &mut Io,
    completion: EnqueueOutcome<(Io::Upper, NtStatus)>,
) {
    match completion {
        EnqueueOutcome::Queued => {}
        EnqueueOutcome::Overflow((upper, status)) => io.complete_upper(upper, status),
        EnqueueOutcome::StartDrain((upper, status)) => {
            io.complete_upper(upper, status);
            while let Some((next, next_status)) =
                io.with_delivery(|_, delivery| delivery.completions.next_to_complete())
            {
                io.complete_upper(next, next_status);
            }
        }
    }
}
