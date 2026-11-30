//! Where the device is in its power cycle and in the data source's open/close cycle, and who is
//! sending the mode switch: one atomic word (audit R7, not in C).
//!
//! The word holds whether the device is in D0, whether its data source is open, whether it is
//! configured (the mode switch succeeded), the mode-switch claim and the two requests for a switch,
//! and an epoch. Leaving D0 and closing the source both advance the epoch, so a mode switch that
//! began before either cannot mark the device configured after it. Every decision reads the word
//! once.
//!
//! Only one caller sends the mode switch at a time. The recovery timer, the recovery work item,
//! `SelfManagedIoInit`/`Restart` and the opening of the source all claim the switch first
//! ([`PowerState::begin_mode_switch`]). A caller that finds the claim taken leaves a request in the
//! word, and the holder queues the recovery work item when it releases the claim
//! ([`PowerState::finish_mode_switch`]); a single `WDFWORKITEM` does not serialize its callbacks
//! (`WdfWorkItemEnqueue`: a second run can start before the first one returns).

use core::sync::atomic::{AtomicU32, Ordering};

/// The device is between `D0Entry` and `D0Exit`.
pub(super) const IN_D0: u32 = 1 << 0;
/// The data source (the vendor collection) is open.
pub(super) const SOURCE_OPEN: u32 = 1 << 1;
/// `DeviceConfigured`: the mode switch succeeded since the device entered D0 and the source opened.
pub(super) const CONFIGURED: u32 = 1 << 2;
/// A caller holds the mode-switch claim.
const SENDING: u32 = 1 << 3;
/// A report other than the multitouch report arrived while the device is configured: the recovery
/// work item sends the mode switch again.
const SWITCH_WANTED: u32 = 1 << 4;
/// A caller that would have configured the device found the claim taken: the recovery work item
/// configures it.
const CONFIGURE_WANTED: u32 = 1 << 5;
/// One step of the epoch, in the bits above the flags.
const EPOCH_STEP: u32 = 1 << 6;
/// The bits a ticket compares: the epoch and the three states, not the claim or the requests.
const STATE: u32 = !(SENDING | SWITCH_WANTED | CONFIGURE_WANTED);

/// The power word as one caller read it ([`PowerState::power`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Power(u32);

impl Power {
    /// The device is in D0.
    #[must_use]
    pub const fn in_d0(self) -> bool {
        self.0 & IN_D0 != 0
    }

    /// The data source is open.
    #[must_use]
    pub const fn source_open(self) -> bool {
        self.0 & SOURCE_OPEN != 0
    }

    /// The device is configured.
    #[must_use]
    pub const fn configured(self) -> bool {
        self.0 & CONFIGURED != 0
    }
}

/// Who asks for the mode switch ([`PowerState::begin_mode_switch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchCaller {
    /// `SelfManagedIoInit`/`Restart`, the opening of the source and the recovery timer: configure
    /// the device if it is not configured.
    Configure,
    /// The recovery work item: send the switch again if a report asked for it, or configure the
    /// device if a caller found the claim taken.
    WorkItem,
}

/// What a caller of [`PowerState::begin_mode_switch`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchStart {
    /// Nothing: the device is out of D0, its source is closed, or nothing asked for a switch.
    Idle,
    /// The device is configured and no switch is needed: issue the backlog of reads.
    Configured,
    /// A switch is needed but another caller is sending one. The request stays in the word, and
    /// that caller queues the recovery work item when it is done.
    Busy,
    /// Send the mode switch, then [`PowerState::finish_mode_switch`].
    Send(SwitchTicket),
}

/// The claim on the mode switch, with the state it was taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchTicket {
    state: u32,
    configure: bool,
}

impl SwitchTicket {
    /// Whether the switch configures the device (otherwise it is sent again to a configured
    /// device).
    #[must_use]
    pub const fn configures(self) -> bool {
        self.configure
    }
}

/// What follows a mode switch ([`PowerState::finish_mode_switch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchFinished {
    /// The device is now configured: issue the backlog of reads.
    pub configured: bool,
    /// The switch failed while nothing changed: start the recovery timer (2 s).
    pub retry: bool,
    /// Another caller asked for a switch meanwhile: queue the recovery work item.
    pub rerun: bool,
}

/// The power word, and the run of failed lower reads that belongs to its epoch (not in C).
#[derive(Debug)]
pub struct PowerState {
    word: AtomicU32,
    /// Lower reads of the current epoch that failed in a row: any other completion, a new epoch and
    /// a successful configuration reset it.
    read_failures: AtomicU32,
}

impl PowerState {
    /// Out of D0, `configured` and with the source open or not as given (only a fixture starts
    /// configured).
    #[must_use]
    pub const fn new(configured: bool, source_open: bool) -> Self {
        let configured = if configured { CONFIGURED } else { 0 };
        let source_open = if source_open { SOURCE_OPEN } else { 0 };
        Self {
            word: AtomicU32::new(configured | source_open),
            read_failures: AtomicU32::new(0),
        }
    }

    /// The power word, in one load.
    pub fn load(&self) -> Power {
        Power(self.word.load(Ordering::SeqCst))
    }

    /// Whether the device has stayed as `seen` found it: same epoch, still in D0 or not, the source
    /// still open or not, still configured or not.
    pub fn unchanged_since(&self, seen: Power) -> bool {
        (self.word.load(Ordering::SeqCst) & STATE) == (seen.0 & STATE)
    }

    /// A lower read failed: returns how many reads have now failed in a row (saturating).
    pub fn note_read_failure(&self) -> u32 {
        let mut current = self.read_failures.load(Ordering::Relaxed);
        loop {
            let next = current.saturating_add(1);
            match self.read_failures.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                Err(actual) => current = actual,
            }
        }
    }

    /// A lower read completed without failing: the run of failures ends.
    pub fn note_read_completion(&self) {
        self.read_failures.store(0, Ordering::Relaxed);
    }

    /// Applies `f` to the word until it holds; returns the word it replaced.
    fn update(&self, mut f: impl FnMut(u32) -> u32) -> u32 {
        let mut current = self.word.load(Ordering::SeqCst);
        loop {
            match self.word.compare_exchange_weak(
                current,
                f(current),
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(previous) => return previous,
                Err(actual) => current = actual,
            }
        }
    }

    /// The device stops being configured and a new epoch starts; the requests and the count of
    /// failed reads belong to the old one.
    fn leave(&self, cleared: u32) {
        let _previous = self.update(|w| {
            (w & !(cleared | CONFIGURED | SWITCH_WANTED | CONFIGURE_WANTED))
                .wrapping_add(EPOCH_STEP)
        });
        self.note_read_completion();
    }

    /// `D0Entry`: the device is in D0.
    pub fn enter_d0(&self) {
        let _previous = self.update(|w| w | IN_D0);
    }

    /// `D0Exit`: not in D0, not configured, next epoch.
    pub fn leave_d0(&self) {
        self.leave(IN_D0);
    }

    /// The data source opened.
    pub fn open_source(&self) {
        let _previous = self.update(|w| w | SOURCE_OPEN);
    }

    /// The data source is closing: not open, not configured, next epoch.
    pub fn close_source(&self) {
        self.leave(SOURCE_OPEN);
    }

    /// `PrepareHardware`, out of D0: not configured, and nothing asked for a switch.
    pub fn forget_configuration(&self) {
        let _previous = self.update(|w| w & !(CONFIGURED | SWITCH_WANTED | CONFIGURE_WANTED));
    }

    /// A lower read could not be created or sent: the device is no longer configured, if it is still
    /// as `seen` found it. Returns whether this call unconfigured it (then the caller starts the
    /// recovery timer).
    pub fn unconfigure(&self, seen: Power) -> bool {
        let previous = self.update(|w| {
            if (w & STATE) == (seen.0 & STATE) && w & CONFIGURED != 0 {
                w & !CONFIGURED
            } else {
                w
            }
        });
        (previous & STATE) == (seen.0 & STATE) && previous & CONFIGURED != 0
    }

    /// A report other than the multitouch report asked for the mode switch again.
    pub fn request_mode_switch(&self) {
        let _previous = self.update(|w| w | SWITCH_WANTED);
    }

    /// Asks the recovery work item to configure the device: the caller may not send the mode switch
    /// itself.
    pub fn request_configuration(&self) {
        let _previous = self.update(|w| w | CONFIGURE_WANTED);
    }

    /// Decides whether `caller` sends the mode switch, and claims it if so.
    ///
    /// Out of D0 or with the source closed, nothing is sent. A device that is not configured is
    /// configured by [`SwitchCaller::Configure`], and by the work item only when a caller found the
    /// claim taken. A configured device gets the switch again only from the work item, and only when
    /// a report asked for it. Claiming the switch clears the requests it answers.
    pub fn begin_mode_switch(&self, caller: SwitchCaller) -> SwitchStart {
        let mut start = SwitchStart::Idle;
        let _previous = self.update(|w| {
            if w & (IN_D0 | SOURCE_OPEN) != IN_D0 | SOURCE_OPEN {
                start = SwitchStart::Idle;
                return w;
            }
            let configured = w & CONFIGURED != 0;
            let configure =
                !configured && (caller == SwitchCaller::Configure || w & CONFIGURE_WANTED != 0);
            let again = configured && caller == SwitchCaller::WorkItem && w & SWITCH_WANTED != 0;
            if !configure && !again {
                start = if configured {
                    SwitchStart::Configured
                } else {
                    SwitchStart::Idle
                };
                return w;
            }
            if w & SENDING != 0 {
                start = SwitchStart::Busy;
                return if configure { w | CONFIGURE_WANTED } else { w };
            }
            start = SwitchStart::Send(SwitchTicket {
                state: w & STATE,
                configure,
            });
            (w | SENDING) & !(SWITCH_WANTED | CONFIGURE_WANTED)
        });
        start
    }

    /// Releases the claim after the mode switch of `ticket` (`succeeded`: its status).
    ///
    /// A configuring switch that succeeded marks the device configured, if nothing changed since the
    /// claim (no `D0Exit`, the source not closed). One that failed while nothing changed asks for
    /// the recovery timer, which answers a request of a caller that found the claim taken as well.
    /// A request left in the word asks for the recovery work item.
    pub fn finish_mode_switch(&self, ticket: SwitchTicket, succeeded: bool) -> SwitchFinished {
        let current = |w: u32| (w & STATE) == ticket.state;
        let configured = |w: u32| ticket.configure && succeeded && current(w);
        let retry = |w: u32| ticket.configure && !succeeded && current(w);
        let next = |w: u32| {
            let mut next = w & !SENDING;
            if configured(w) {
                next |= CONFIGURED;
            }
            if configured(w) || retry(w) {
                next &= !CONFIGURE_WANTED;
            }
            next
        };
        let previous = self.update(next);
        if configured(previous) {
            self.note_read_completion();
        }
        SwitchFinished {
            configured: configured(previous),
            retry: retry(previous),
            rerun: next(previous) & (SWITCH_WANTED | CONFIGURE_WANTED) != 0,
        }
    }
}

#[cfg(test)]
mod tests;
