//! Where the device is in its power cycle and in the data source's open/close cycle, and who is
//! sending the mode switch: one atomic word (HF-X1, not in C).
//!
//! The word holds whether the device is in D0, where the data source is in its open/close cycle
//! ([`SourcePhase`]), whether the device is configured (the mode switch succeeded), the mode-switch
//! claim and the two requests for a switch, the generation of the last opening of the source, and
//! an epoch. Leaving D0 and closing the source both advance the epoch, so a mode switch that began
//! before either cannot mark the device configured after it. Every decision reads the word once,
//! and every transition of the source is one compare-exchange: the glue keeps no state of its own
//! about the source (before, the source's state and its published target were two more atomics in
//! the glue, set apart from the word).
//!
//! Only one caller sends the mode switch at a time. The recovery timer, the recovery work item,
//! `SelfManagedIoInit`/`Restart` and the opening of the source all claim the switch first
//! ([`PowerState::begin_mode_switch`]). A caller that finds the claim taken leaves a request in the
//! word, and the holder queues the recovery work item when it releases the claim
//! ([`PowerState::finish_mode_switch`]); a single `WDFWORKITEM` does not serialize its callbacks
//! (`WdfWorkItemEnqueue`: a second run can start before the first one returns).

use core::sync::atomic::{AtomicU32, Ordering};

use amtptp_core::io::failure_run::FailureRun;

/// The device is between `D0Entry` and `D0Exit`.
pub(super) const IN_D0: u32 = 1 << 0;
/// The [`SourcePhase`], in two bits.
const PHASE_SHIFT: u32 = 1;
const PHASE: u32 = 0b11 << PHASE_SHIFT;
/// `DeviceConfigured`: the mode switch succeeded since the device entered D0 and the source opened.
pub(super) const CONFIGURED: u32 = 1 << 3;
/// A caller holds the mode-switch claim.
const SENDING: u32 = 1 << 4;
/// A report other than the multitouch report arrived while the device is configured: the recovery
/// work item sends the mode switch again. A switch that succeeds answers the reports that arrived
/// while it was sent.
const SWITCH_WANTED: u32 = 1 << 5;
/// A caller that would have configured the device found the claim taken, or the source reopened
/// after a cancelled removal: the recovery work item configures it.
const CONFIGURE_WANTED: u32 = 1 << 6;
/// The generation of the last opening of the source ([`OpenTicket`]), in three bits that wrap. A
/// `D0Exit` does not change it, so it does not end an opening.
const OPEN_GENERATION_STEP: u32 = 1 << 7;
const OPEN_GENERATION: u32 = 0b111 << 7;
/// One step of the epoch, in the bits above the others.
const EPOCH_STEP: u32 = 1 << 10;
/// The bits a ticket compares: everything but the claim and the requests.
const STATE: u32 = !(SENDING | SWITCH_WANTED | CONFIGURE_WANTED);

/// Where the data source (the vendor collection, `Col03`) is in its open/close cycle (not in C).
///
/// Only the source work item opens the target by name, and only from `Closed` (`Opening` keeps two
/// runs of it apart). The removal callbacks of the target own it from a query-remove on: an arrival
/// meanwhile does not open it, a cancelled removal reopens it, and a completed one closes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourcePhase {
    /// The target is closed.
    Closed,
    /// A run of the source work item is opening the target.
    Opening,
    /// The target is open: lower reads and the mode switch go to it.
    Open,
    /// The target is closed for a query-remove, until the removal is cancelled or completes.
    QueryRemoved,
}

impl SourcePhase {
    const fn bits(self) -> u32 {
        (match self {
            Self::Closed => 0,
            Self::Opening => 1,
            Self::Open => 2,
            Self::QueryRemoved => 3,
        }) << PHASE_SHIFT
    }

    const fn of(word: u32) -> Self {
        match (word & PHASE) >> PHASE_SHIFT {
            0 => Self::Closed,
            1 => Self::Opening,
            2 => Self::Open,
            _ => Self::QueryRemoved,
        }
    }
}

/// `word` in `phase`.
const fn with_phase(word: u32, phase: SourcePhase) -> u32 {
    (word & !PHASE) | phase.bits()
}

/// The claim of one run of the source work item on the opening of the target
/// (`PowerState::begin_source_open`): the generation it opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenTicket(u32);

impl OpenTicket {
    /// Whether `word` is still the opening this ticket began.
    const fn holds(self, word: u32) -> bool {
        matches!(SourcePhase::of(word), SourcePhase::Opening) && word & OPEN_GENERATION == self.0
    }
}

/// The power word as one caller read it (`PowerState::power`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Power(u32);

impl Power {
    /// The device is in D0.
    #[must_use]
    pub(crate) const fn in_d0(self) -> bool {
        self.0 & IN_D0 != 0
    }

    /// The data source is open.
    #[must_use]
    pub(crate) const fn source_open(self) -> bool {
        matches!(self.phase(), SourcePhase::Open)
    }

    /// Where the data source is in its open/close cycle.
    #[must_use]
    pub(crate) const fn phase(self) -> SourcePhase {
        SourcePhase::of(self.0)
    }

    /// The device is configured.
    #[must_use]
    pub(crate) const fn configured(self) -> bool {
        self.0 & CONFIGURED != 0
    }
}

/// Who asks for the mode switch (`PowerState::begin_mode_switch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchCaller {
    /// `SelfManagedIoInit`/`Restart`, the opening of the source and the recovery timer: configure
    /// the device if it is not configured.
    Configure,
    /// The recovery work item: send the switch again if a report asked for it, or configure the
    /// device if a caller found the claim taken.
    WorkItem,
}

/// What a caller of `PowerState::begin_mode_switch` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchStart {
    /// Nothing: the device is out of D0, its source is not open, or nothing asked for a switch.
    Idle,
    /// The device is configured and no switch is needed: issue the backlog of reads.
    Configured,
    /// A switch is needed but another caller is sending one. The request stays in the word, and
    /// that caller queues the recovery work item when it is done.
    Busy,
    /// Send the mode switch, then `PowerState::finish_mode_switch`.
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
    pub(crate) const fn configures(self) -> bool {
        self.configure
    }
}

/// What follows a mode switch (`PowerState::finish_mode_switch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchFinished {
    /// The device is now configured: issue the backlog of reads.
    pub(crate) configured: bool,
    /// The switch failed while nothing changed: start the recovery timer (2 s, or 300 ms from a
    /// timeout on: `PowerState::note_switch_failure`).
    pub(crate) retry: bool,
    /// Another caller asked for a switch meanwhile: queue the recovery work item.
    pub(crate) rerun: bool,
}

/// The power word, and the run of failed lower reads that belongs to its epoch (not in C).
#[derive(Debug)]
pub struct PowerState {
    word: AtomicU32,
    /// Lower reads of the current epoch that failed in a row: any other completion, a new epoch and
    /// a successful configuration reset it.
    read_failures: FailureRun,
    /// Configuring mode switches of the current epoch that failed since one timed out (not in C):
    /// a new epoch and a successful configuration end the run.
    timed_out_run: FailureRun,
}

impl PowerState {
    /// Out of D0, `configured` and with the source open or closed as given (only a fixture starts
    /// configured).
    #[must_use]
    pub(crate) const fn new(configured: bool, source_open: bool) -> Self {
        let configured = if configured { CONFIGURED } else { 0 };
        let phase = if source_open {
            SourcePhase::Open
        } else {
            SourcePhase::Closed
        };
        Self {
            word: AtomicU32::new(configured | phase.bits()),
            read_failures: FailureRun::new(),
            timed_out_run: FailureRun::new(),
        }
    }

    /// The power word, in one load.
    pub(crate) fn load(&self) -> Power {
        Power(self.word.load(Ordering::SeqCst))
    }

    /// Whether the device has stayed as `seen` found it: same epoch, still in D0 or not, the source
    /// in the same phase, still configured or not.
    pub(crate) fn unchanged_since(&self, seen: Power) -> bool {
        (self.word.load(Ordering::SeqCst) & STATE) == (seen.0 & STATE)
    }

    /// A lower read failed: returns how many reads have now failed in a row (saturating).
    pub(crate) fn note_read_failure(&self) -> u32 {
        self.read_failures.note_failure()
    }

    /// A lower read completed without failing: the run of failures ends.
    pub(crate) fn note_read_completion(&self) {
        self.read_failures.reset();
    }

    /// A configuring mode switch failed and asked for the timer. A switch that `timed_out` starts a
    /// run of failures, or goes on with the one running, and so does any failure while one runs:
    /// returns the length of the run with this failure (saturating), or `None` when no run is
    /// running and the switch failed otherwise.
    ///
    /// The caller has just released the mode-switch claim (`finish_mode_switch`), so this races
    /// with the next epoch and the next switch. A timeout counted after a `leave` starts a run of
    /// one in the new epoch, whose failures then get the short retry up to the limit; another
    /// switch that fails meanwhile can be counted first. Either only changes the due time of a
    /// retry.
    pub(crate) fn note_switch_failure(&self, timed_out: bool) -> Option<u32> {
        (timed_out || self.timed_out_run.count() > 0).then(|| self.timed_out_run.note_failure())
    }

    /// The runs of failed reads and failed switches end: a new epoch, or the device configured.
    fn end_runs(&self) {
        self.note_read_completion();
        self.timed_out_run.reset();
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

    /// `w` with the device no longer configured, in a new epoch: the requests and the runs of
    /// failed reads and failed switches belong to the old one (the caller ends them).
    const fn left(w: u32) -> u32 {
        (w & !(CONFIGURED | SWITCH_WANTED | CONFIGURE_WANTED)).wrapping_add(EPOCH_STEP)
    }

    /// [`Self::left`], with `change` applied, in one step.
    fn leave(&self, change: impl Fn(u32) -> u32) {
        let _previous = self.update(|w| Self::left(change(w)));
        self.end_runs();
    }

    /// `D0Entry`: the device is in D0.
    pub(crate) fn enter_d0(&self) {
        let _previous = self.update(|w| w | IN_D0);
    }

    /// `D0Exit`: not in D0, not configured, next epoch.
    pub(crate) fn leave_d0(&self) {
        self.leave(|w| w & !IN_D0);
    }

    /// The source work item: `Closed` -> `Opening`, in a new generation. `None` in any other phase
    /// (the source is open, another run is opening it, or a query-remove owns it).
    pub(crate) fn begin_source_open(&self) -> Option<OpenTicket> {
        let mut ticket = None;
        let _previous = self.update(|w| {
            if !matches!(SourcePhase::of(w), SourcePhase::Closed) {
                ticket = None;
                return w;
            }
            let generation = w.wrapping_add(OPEN_GENERATION_STEP) & OPEN_GENERATION;
            ticket = Some(OpenTicket(generation));
            with_phase((w & !OPEN_GENERATION) | generation, SourcePhase::Opening)
        });
        ticket
    }

    /// The opening of `ticket` ends in `phase`, if it is still that opening. Returns whether it
    /// was: a query-remove, a removal, or a removal and the next run's opening, ended it otherwise.
    fn end_source_open(&self, ticket: OpenTicket, phase: SourcePhase) -> bool {
        let previous = self.update(|w| {
            if ticket.holds(w) {
                with_phase(w, phase)
            } else {
                w
            }
        });
        ticket.holds(previous)
    }

    /// The target of `ticket` opened and is this trackpad's collection: `Opening` -> `Open`, which
    /// publishes it. Returns false, and changes nothing, if the opening was ended meanwhile.
    pub(crate) fn finish_source_open(&self, ticket: OpenTicket) -> bool {
        self.end_source_open(ticket, SourcePhase::Open)
    }

    /// The target of `ticket` did not open, or belongs to another device: `Opening` -> `Closed`.
    /// Returns false, and changes nothing, if the opening was ended meanwhile (then the removal
    /// callbacks own the target).
    pub(crate) fn abort_source_open(&self, ticket: OpenTicket) -> bool {
        self.end_source_open(ticket, SourcePhase::Closed)
    }

    /// A query-remove of the target, or its removal, from any phase: `QueryRemoved`, not
    /// configured, next epoch. An opening in progress ends with it. The removal callbacks hold the
    /// source in this phase until they closed or reopened the target ([`Self::end_query_remove`]).
    pub(crate) fn query_remove_source(&self) {
        self.leave(|w| with_phase(w, SourcePhase::QueryRemoved));
    }

    /// The removal was cancelled and the target `reopened`: `QueryRemoved` -> `Open` with a request
    /// to configure the device (the recovery work item answers it: the removal callback must not
    /// wait for the mode switch). Otherwise (the reopening failed, or the removal completed and the
    /// target is closed): -> `Closed`. Returns false, and changes nothing, in any other phase.
    pub(crate) fn end_query_remove(&self, reopened: bool) -> bool {
        let previous = self.update(|w| match SourcePhase::of(w) {
            SourcePhase::QueryRemoved if reopened => {
                with_phase(w, SourcePhase::Open) | CONFIGURE_WANTED
            }
            SourcePhase::QueryRemoved => with_phase(w, SourcePhase::Closed),
            SourcePhase::Closed | SourcePhase::Opening | SourcePhase::Open => w,
        });
        matches!(SourcePhase::of(previous), SourcePhase::QueryRemoved)
    }

    /// The device is being removed: `Open` -> `Closed`, not configured, next epoch. Returns false,
    /// and changes nothing, in any other phase.
    pub(crate) fn close_open_source(&self) -> bool {
        let previous = self.update(|w| {
            if matches!(SourcePhase::of(w), SourcePhase::Open) {
                Self::left(with_phase(w, SourcePhase::Closed))
            } else {
                w
            }
        });
        let closed = matches!(SourcePhase::of(previous), SourcePhase::Open);
        if closed {
            self.end_runs();
        }
        closed
    }

    /// `PrepareHardware`, out of D0: not configured, and nothing asked for a switch.
    pub(crate) fn forget_configuration(&self) {
        let _previous = self.update(|w| w & !(CONFIGURED | SWITCH_WANTED | CONFIGURE_WANTED));
    }

    /// A lower read could not be created or sent: the device is no longer configured, if it is still
    /// as `seen` found it. Returns whether this call unconfigured it (then the caller starts the
    /// recovery timer).
    pub(crate) fn unconfigure(&self, seen: Power) -> bool {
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

    /// Decides whether `caller` sends the mode switch, and claims it if so.
    ///
    /// Out of D0 or with the source not open, nothing is sent. A device that is not configured is
    /// configured by [`SwitchCaller::Configure`], and by the work item only when a caller found the
    /// claim taken. A configured device gets the switch again only from the work item, and only when
    /// a report asked for it. Claiming the switch clears the requests it answers.
    pub(crate) fn begin_mode_switch(&self, caller: SwitchCaller) -> SwitchStart {
        let mut start = SwitchStart::Idle;
        let _previous = self.update(|w| {
            if w & IN_D0 == 0 || !matches!(SourcePhase::of(w), SourcePhase::Open) {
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
    /// A switch of either kind that succeeded while nothing changed also answers the reports that
    /// asked for a switch while it was sent: they were mostly sent before the trackpad took the
    /// switch, and one that is still in mouse mode asks again with its next report. A request left
    /// in the word asks for the recovery work item.
    pub(crate) fn finish_mode_switch(
        &self,
        ticket: SwitchTicket,
        succeeded: bool,
    ) -> SwitchFinished {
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
            if succeeded && current(w) {
                next &= !SWITCH_WANTED;
            }
            next
        };
        let previous = self.update(next);
        if configured(previous) {
            self.end_runs();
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
