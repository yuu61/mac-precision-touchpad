//! Finding and opening the data source: which vendor-collection link the driver tries next, and when
//! it tries again (HF-X3, not in C).
//!
//! The driver learns the links of HID collections from device-interface arrival notifications and
//! opens them from a work item ([`open_source`]). The notifications can come faster than the work
//! item runs, and a link can belong to another Magic Trackpad 2 or fail to open, so the links wait
//! in a small queue ([`SourceLinks`]) instead of one slot, and a link that failed to open is tried
//! again after `SOURCE_RETRY_DUE_TIME`, up to `MAX_SOURCE_RETRIES` times. The link of the source
//! that is open is kept, so that a reopening that fails after a cancelled removal is retried the
//! same way.
//!
//! The target is one object, shared by the runs of the work item (a `WDFWORKITEM` can run its
//! callback twice at once) and the removal callbacks. Who may open or close it is decided by the
//! source's phase in the power word ([`crate::bluetooth::SourcePhase`]): a run opens it only after
//! claiming `Closed` -> `Opening`, publishes it with `Opening` -> `Open`, and closes a collection of
//! another device only while its claim still holds. A run whose claim a removal ended leaves the
//! target to the removal callbacks.

use super::FilterIo;
use super::power::switch_mode;
use crate::bluetooth::config::rel_timeout_in_sec;
use crate::bluetooth::state::{DeviceState, PowerState, SwitchCaller};
use amtptp_core::hid::status::NtStatus;

/// Longest device-interface symbolic link kept, in UTF-16 units.
pub const MAX_LINK_UNITS: usize = 260;
/// Links kept waiting for the work item.
pub(crate) const MAX_PENDING_LINKS: usize = 4;
/// Delay before a link that failed to open is tried again: 1 s.
pub(crate) const SOURCE_RETRY_DUE_TIME: i64 = rel_timeout_in_sec(1);
/// Times a link that failed to open is tried again before the driver waits for the next arrival.
pub(crate) const MAX_SOURCE_RETRIES: u32 = 5;

/// A device-interface symbolic link (UTF-16, without a NUL).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Link {
    units: [u16; MAX_LINK_UNITS],
    len: usize,
}

impl core::fmt::Debug for Link {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Link")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl Link {
    const EMPTY: Self = Self {
        units: [0; MAX_LINK_UNITS],
        len: 0,
    };

    /// `units`, or `None` when it is empty or longer than [`MAX_LINK_UNITS`].
    #[must_use]
    pub(crate) fn new(units: &[u16]) -> Option<Self> {
        if units.is_empty() {
            return None;
        }
        let mut link = Self::EMPTY;
        link.units.get_mut(..units.len())?.copy_from_slice(units);
        link.len = units.len();
        Some(link)
    }

    /// The link's UTF-16 units.
    #[must_use]
    pub fn as_units(&self) -> &[u16] {
        self.units.get(..self.len).unwrap_or(&[])
    }
}

/// The links waiting to be opened, the link of the open source and the retry of a link that failed
/// to open. The driver keeps it under a spin lock; every method is short and calls nothing.
#[derive(Clone, Debug)]
pub struct SourceLinks {
    pending: [Link; MAX_PENDING_LINKS],
    count: usize,
    /// The link of the source that was opened last.
    opened: Option<Link>,
    /// The links that failed to open, waiting for the retry timer, and the retries each has had.
    retries: [(Link, u32); MAX_PENDING_LINKS],
    retry_count: usize,
    /// The device is being removed: nothing is queued or retried any more.
    stopped: bool,
}

impl Default for SourceLinks {
    fn default() -> Self {
        Self::new()
    }
}

impl SourceLinks {
    /// Nothing known yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: [Link::EMPTY; MAX_PENDING_LINKS],
            count: 0,
            opened: None,
            retries: [(Link::EMPTY, 0); MAX_PENDING_LINKS],
            retry_count: 0,
            stopped: false,
        }
    }

    /// An arrival notification named `link` (a vendor collection of a Magic Trackpad 2). Queued
    /// unless it is already; with the queue full, the oldest link is dropped. Returns whether the
    /// work item should run.
    pub fn arrived(&mut self, link: &[u16]) -> bool {
        if self.stopped {
            return false;
        }
        let Some(link) = Link::new(link) else {
            return false;
        };
        if self.queued().contains(&link) {
            return true;
        }
        if self.count == MAX_PENDING_LINKS {
            self.pending.copy_within(1.., 0);
            self.count -= 1;
        }
        if let Some(slot) = self.pending.get_mut(self.count) {
            *slot = link;
            self.count += 1;
        }
        true
    }

    fn queued(&self) -> &[Link] {
        self.pending.get(..self.count).unwrap_or(&[])
    }

    /// The oldest link waiting, taken out of the queue.
    pub(crate) fn take(&mut self) -> Option<Link> {
        if self.stopped || self.count == 0 {
            return None;
        }
        let link = self.pending[0];
        self.pending.copy_within(1.., 0);
        self.count -= 1;
        Some(link)
    }

    /// Whether a link is waiting.
    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool {
        self.stopped || self.count == 0
    }

    /// `link` was opened and is the source: the other links and the retries are dropped.
    pub(crate) const fn opened(&mut self, link: &Link) {
        self.count = 0;
        self.retry_count = 0;
        self.opened = Some(*link);
    }

    /// `link` failed to open. Returns the due time of the retry timer, unless the link has had its
    /// retries (or the device is being removed). Each link that fails keeps its own count; with
    /// [`MAX_PENDING_LINKS`] links waiting already, the oldest is dropped.
    pub(crate) fn failed(&mut self, link: &Link) -> Option<i64> {
        if self.stopped {
            return None;
        }
        let waiting = self.retries.get(..self.retry_count).unwrap_or(&[]);
        let found = waiting.iter().position(|(pending, _)| pending == link);
        let retries = found
            .and_then(|at| waiting.get(at))
            .map_or(0, |(_, retries)| *retries);
        if let Some(at) = found {
            self.retries.copy_within(at + 1.., at);
            self.retry_count -= 1;
        }
        if retries >= MAX_SOURCE_RETRIES {
            return None;
        }
        if self.retry_count == MAX_PENDING_LINKS {
            self.retries.copy_within(1.., 0);
            self.retry_count -= 1;
        }
        if let Some(slot) = self.retries.get_mut(self.retry_count) {
            *slot = (*link, retries + 1);
            self.retry_count += 1;
        }
        Some(SOURCE_RETRY_DUE_TIME)
    }

    /// The open source could not be reopened after a cancelled removal: its link is retried like a
    /// link that failed to open. Returns the due time of the retry timer, if any.
    pub fn reopen_failed(&mut self) -> Option<i64> {
        let link = self.opened.take()?;
        self.failed(&link)
    }

    /// The retry timer fired: the links waiting for it go back to the queue (their counts are kept
    /// until one opens). Returns whether the work item should run.
    pub fn retry_due(&mut self) -> bool {
        if self.stopped || self.retry_count == 0 {
            return false;
        }
        let retries = self.retries;
        for (link, _) in retries.get(..self.retry_count).unwrap_or(&[]) {
            let _queued = self.arrived(link.as_units());
        }
        true
    }

    /// The device is being removed: drops every link and refuses new ones.
    pub const fn stop(&mut self) {
        self.stopped = true;
        self.count = 0;
        self.retry_count = 0;
    }
}

/// How opening one link ended ([`SourceIo::open`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOutcome {
    /// The target is open and is this trackpad's collection.
    Opened,
    /// The target is open, but the collection belongs to another device node. Not retried.
    OtherDevice,
    /// The open failed with this status (the target stays closed).
    Failed(NtStatus),
}

/// The framework calls on the source's target and links. The source's phase is in the power word,
/// and the functions of this module and of `power` decide which call is made when.
pub trait SourceIo {
    /// Runs `f` on the links, under their lock.
    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T;

    /// `WdfIoTargetOpen` of the target by `link`, then the check that it is this trackpad's
    /// collection, and the reading of its strings. Only called by a run that holds the target
    /// `Opening`.
    fn open(&mut self, link: &Link) -> OpenOutcome;

    /// The target is open and published (`Open`), before the mode switch is sent: traces it.
    fn published(&mut self);

    /// `WdfIoTargetOpen(Reopen)`, after a cancelled removal.
    fn reopen(&mut self) -> NtStatus;

    /// `WdfIoTargetCloseForQueryRemove`.
    fn close_for_query_remove(&mut self);

    /// `WdfIoTargetClose`.
    fn close(&mut self);

    /// `WdfTimerStart` of the source's retry timer.
    fn start_retry_timer(&mut self, due_time: i64);
}

/// The source's work item: opens the waiting links in order until one is this trackpad's
/// collection, publishes it and configures the device (a mode switch, then the backlog of reads, as
/// the recovery timer would). A link of another device is closed again and dropped; one that fails
/// to open is retried later.
///
/// Nothing is opened unless the source is `Closed`: it is open, another run is opening it, or a
/// query-remove owns it. A removal that ends the opening while the target is checked leaves the
/// target to the removal callbacks: it is not published, and not closed by the run. Returns how
/// many links it tried.
pub fn open_source<Io: SourceIo + FilterIo>(io: &mut Io, state: &DeviceState) -> usize {
    let (tried, published) = open_links(io, state.power());
    if published {
        let _switched = switch_mode(io, state, SwitchCaller::Configure);
    }
    tried
}

/// The loop of [`open_source`]: returns how many links it tried, and whether it published one.
///
/// After it ends an opening it looks at the links once more: an arrival whose work item ran while
/// this one held the target `Opening` found nothing to do.
pub(crate) fn open_links<S: SourceIo>(s: &mut S, power: &PowerState) -> (usize, bool) {
    let mut tried = 0_usize;
    while let Some(ticket) = power.begin_source_open() {
        let Some(link) = s.with_links(SourceLinks::take) else {
            let _ended = power.abort_source_open(ticket);
            if s.with_links(|links| links.is_empty()) {
                break;
            }
            continue;
        };
        tried += 1;
        match s.open(&link) {
            OpenOutcome::Opened => {
                s.with_links(|links| links.opened(&link));
                let published = power.finish_source_open(ticket);
                if published {
                    s.published();
                }
                return (tried, published);
            }
            OpenOutcome::OtherDevice => {
                if power.abort_source_open(ticket) {
                    s.close();
                }
            }
            OpenOutcome::Failed(_) => {
                let _ended = power.abort_source_open(ticket);
                if let Some(due_time) = s.with_links(|links| links.failed(&link)) {
                    s.start_retry_timer(due_time);
                }
            }
        }
    }
    (tried, false)
}

#[cfg(test)]
mod tests;
