//! Bookkeeping of the lower reads a driver has in flight, with explicit pre-send/sent ownership
//! and an *epoch* that every suspend advances.
//!
//! Lower-read submission spans three steps across a spinlock boundary:
//! 1. [`ReadTracker::prepare`] (under lock): claims a slot in the `Preparing` state and returns a
//!    unique [`ReadTicket`] written into the request context before `WdfRequestSend`.
//! 2. `WdfRequestSend` (outside lock): may fail synchronously, succeed asynchronously, or invoke
//!    the completion routine synchronously before returning.
//! 3. `ReadTracker::complete_send` (under lock): transitions a `Preparing` slot to `Sent`, drops
//!    an unsent slot (`DeleteUnsent`), does nothing if synchronous completion already unregistered
//!    the slot, or returns `PostSendAction::CancelSent` if [`ReadTracker::suspend`] ran while
//!    `WdfRequestSend` was in progress—guaranteeing `WdfRequestCancelSentRequest` is never called
//!    before `WdfRequestSend` has succeeded.

/// Maximum number of lower reads tracked per device by default.
pub(crate) const MAX_IN_FLIGHT_READS: usize = 32;

/// Epoch and unique sequence number assigned when a lower read is prepared.
///
/// Only [`ReadTracker::prepare`] makes one (its IDs start at 1 and skip 0 on wrap); there is no
/// default ticket, so a completion can only name a read by the ticket it was prepared with, never by
/// its handle alone (a WDF handle can be reused once its request is deleted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadTicket {
    epoch: u32,
    id: u64,
}

/// Whether a completed lower read belongs to the current epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowerReadOrigin {
    /// Claimed since the last suspend: eligible to serve an upper read of the same epoch.
    Current,
    /// Claimed before the device was suspended: drop without touching the upper queue.
    Stale,
}

/// Action the caller must take after `WdfRequestSend` returns and [`ReadTracker::complete_send`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PostSendAction {
    /// Either the read is now `Sent`, or its completion routine already ran and unregistered it.
    None,
    /// `WdfRequestSend` returned `false`: delete the unsent request and its memory.
    DeleteUnsent,
    /// `WdfRequestSend` succeeded after a concurrent [`ReadTracker::suspend`]: cancel it now.
    CancelSent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Preparing,
    CancelWhenSent,
    Sent,
}

#[derive(Clone, Copy, Debug)]
struct Slot<H> {
    read: H,
    ticket: ReadTicket,
    phase: Phase,
}

/// Tracks lower reads across preparation, send, suspension, and completion.
#[derive(Debug)]
pub struct ReadTracker<H, const N: usize = MAX_IN_FLIGHT_READS> {
    epoch: u32,
    next_id: u64,
    slots: [Option<Slot<H>>; N],
}

impl<H: Copy, const N: usize> Default for ReadTracker<H, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H, const N: usize> ReadTracker<H, N> {
    /// Number of reads belonging to the current epoch (`Preparing` or `Sent`).
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.slots
            .iter()
            .flatten()
            .filter(|s| s.ticket.epoch == self.epoch)
            .count()
    }

    /// Current epoch (incremented by every [`Self::suspend`]).
    #[must_use]
    pub(crate) const fn epoch(&self) -> u32 {
        self.epoch
    }
}

impl<H: Copy, const N: usize> ReadTracker<H, N> {
    /// Empty tracker at epoch 0.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            epoch: 0,
            next_id: 1,
            slots: [None; N],
        }
    }

    /// Reserves a slot in the `Preparing` state before `WdfRequestSend`.
    pub fn prepare(&mut self, read: H) -> Option<ReadTicket> {
        let dst = self.slots.iter_mut().find(|slot| slot.is_none())?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let ticket = ReadTicket {
            epoch: self.epoch,
            id,
        };
        *dst = Some(Slot {
            read,
            ticket,
            phase: Phase::Preparing,
        });
        Some(ticket)
    }

    /// Records the result of `WdfRequestSend` for a previously prepared read.
    #[must_use]
    pub(crate) fn complete_send(
        &mut self,
        read: H,
        ticket: ReadTicket,
        sent: bool,
    ) -> PostSendAction
    where
        H: PartialEq,
    {
        if !sent {
            self.release(read, ticket);
            return PostSendAction::DeleteUnsent;
        }
        let Some(slot) = self.find_slot_mut(read, ticket) else {
            // Completion already ran synchronously inside `WdfRequestSend` and unregistered it.
            return PostSendAction::None;
        };
        if slot.phase == Phase::CancelWhenSent {
            self.release(read, ticket);
            return PostSendAction::CancelSent;
        }
        slot.phase = Phase::Sent;
        PostSendAction::None
    }

    /// Unregisters `read` on completion and reports whether its epoch is still current.
    pub fn finish(&mut self, read: H, ticket: ReadTicket) -> LowerReadOrigin
    where
        H: PartialEq,
    {
        self.release(read, ticket);
        if ticket.epoch == self.epoch {
            LowerReadOrigin::Current
        } else {
            LowerReadOrigin::Stale
        }
    }

    /// Advances the epoch, returns already-`Sent` reads to cancel immediately, and marks any
    /// `Preparing` reads to be cancelled as soon as their `WdfRequestSend` succeeds.
    pub fn suspend(&mut self) -> SuspendedReads<H, N> {
        self.epoch = self.epoch.wrapping_add(1);
        let mut reads = [None; N];
        let mut out_idx = 0_usize;
        for slot_opt in &mut self.slots {
            match slot_opt {
                Some(slot) if slot.phase == Phase::Sent => {
                    let handle = slot.read;
                    *slot_opt = None;
                    if let Some(dst) = reads.get_mut(out_idx) {
                        *dst = Some(handle);
                        out_idx += 1;
                    }
                }
                Some(slot) => {
                    slot.phase = Phase::CancelWhenSent;
                }
                None => {}
            }
        }
        SuspendedReads { reads }
    }

    /// The registered slot of `read` with `ticket`.
    fn find_slot_mut(&mut self, read: H, ticket: ReadTicket) -> Option<&mut Slot<H>>
    where
        H: PartialEq,
    {
        self.slots
            .iter_mut()
            .flatten()
            .find(|slot| slot.ticket == ticket && slot.read == read)
    }

    /// Frees the slot of `read` with `ticket`, if it is registered.
    fn release(&mut self, read: H, ticket: ReadTicket)
    where
        H: PartialEq,
    {
        if let Some(entry) = self
            .slots
            .iter_mut()
            .find(|entry| entry.is_some_and(|slot| slot.ticket == ticket && slot.read == read))
        {
            *entry = None;
        }
    }
}

/// Reads that were already `Sent` when [`ReadTracker::suspend`] ran.
#[derive(Debug)]
pub struct SuspendedReads<H, const N: usize = MAX_IN_FLIGHT_READS> {
    reads: [Option<H>; N],
}

impl<H: Copy, const N: usize> SuspendedReads<H, N> {
    /// Iterates over the sent reads that should be cancelled with `WdfRequestCancelSentRequest`.
    pub(crate) fn iter(&self) -> impl Iterator<Item = H> + '_ {
        self.reads.iter().filter_map(|slot| *slot)
    }
}

#[cfg(test)]
mod tests;
