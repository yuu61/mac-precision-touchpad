//! Where an SPI trackpad is in its power cycle, and the budgets of its two retry paths: the state the
//! driver keeps under the pipeline lock ([`crate::io::pipeline::ReadPipeline::session`]).
//!
//! The lower reads in flight and the epoch that every suspend advances are the pipeline's
//! [`ReadTracker`]. A decision that depends on both, such as whether a lower read may be registered,
//! takes them from the same hold of the lock.

use crate::hid::status::is_device_gone;
use crate::hid::status::{NtStatus, nt_success};
use crate::io::read_tracker::{ReadTicket, ReadTracker, SuspendedReads};

/// `PTP_AAPL_DEVICE_POWER_STATUS` (Device.h:46-50): the C name of each `Phase`, for the fixtures
/// and the traces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DeviceStatus {
    /// `D3` (0): created, or suspended (`SelfManagedIoSuspend` / `D0Exit`).
    D3 = 0,
    /// `D0ActiveAndConfigured` (1): the multitouch mode switch succeeded; upper reads get lower
    /// reads.
    D0ActiveAndConfigured = 1,
    /// `D0ActiveAndUnconfigured` (2): after `D0Entry`, until the mode switch succeeds.
    D0ActiveAndUnconfigured = 2,
}

/// `WDF_REL_TIMEOUT_IN_SEC(5)`: due time of the mode-recovery timer (100 ns units, relative).
pub const RECOVERY_TIMER_DUE_TIME: i64 = -50_000_000;
/// Timer-driven mode-switch attempts before the device is failed (`WdfDeviceSetFailed`).
pub const MAX_RECOVERY_RETRIES: u32 = 3;
/// Due time of the first read retry (`50 ms` relative, 100 ns units); each further failed round
/// doubles it, up to [`READ_RETRY_MAX_DUE_TIME`].
pub const READ_RETRY_INITIAL_DUE_TIME: i64 = -500_000;
/// The longest read-retry delay (1.6 s), also the delay after a failure that says the device is gone.
pub const READ_RETRY_MAX_DUE_TIME: i64 = READ_RETRY_INITIAL_DUE_TIME * 32;
/// Consecutive failed read-retry rounds before the device is failed.
pub const MAX_READ_RETRIES: u32 = 6;

/// The power state of the device, and the budget that belongs to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Created, or suspended. No lower read is sent.
    D3,
    /// In D0, waiting for the multitouch mode switch. Upper reads are parked without lower reads.
    Unconfigured {
        /// Failed attempts of the mode-recovery timer since `D0Entry`.
        recovery_failures: u32,
    },
    /// In D0 and in multitouch mode: every parked upper read gets a lower read.
    Configured {
        /// Read-retry rounds that failed since the device was configured or a read last succeeded.
        read_failures: u32,
    },
}

/// What a mode switch of `SelfManagedIoInit` / `SelfManagedIoRestart` leads to
/// ([`SpiSession::mode_switched`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeSwitched {
    /// The device is configured: restart the reporting clock and issue the backlog.
    Configured,
    /// The switch failed: start the mode-recovery timer with this due time.
    StartRecoveryTimer(i64),
}

/// The epoch a mode-recovery attempt started in ([`SpiSession::begin_recovery`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryTicket {
    epoch: u32,
}

/// What follows a mode-switch attempt of the mode-recovery timer ([`SpiSession::finish_recovery`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    /// The switch succeeded: restart the reporting clock and issue the backlog.
    Configured,
    /// The switch failed within the budget: start the timer again with this due time.
    Retry(i64),
    /// The switch failed [`MAX_RECOVERY_RETRIES`] times: `WdfDeviceSetFailed(AttemptRestart)`.
    FailDevice,
    /// The device was suspended, or configured otherwise, while the switch ran.
    Ignored,
}

/// How a lower read failed ([`SpiSession::read_failed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    /// The read could not be issued (a framework call failed).
    Issue,
    /// The lower driver completed it with this status.
    Lower(NtStatus),
}

/// What follows a lower read that could not be issued or that the lower driver failed
/// ([`SpiSession::read_failed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplenishAction {
    /// The device is not configured: nothing.
    None,
    /// The read-retry timer of this power cycle is started and has not run yet: the failure is part
    /// of its round, and nothing more is needed.
    Scheduled,
    /// Start the read-retry timer with this due time (exponential backoff).
    Retry(i64),
    /// More than [`MAX_READ_RETRIES`] failed rounds in a row: `WdfDeviceSetFailed(AttemptRestart)`.
    FailDevice,
}

/// Why `SpiSession::admit` refused a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRefused {
    /// The device is not configured.
    NotConfigured,
    /// Every parked upper read already has a lower read in flight
    /// ([`crate::io::pipeline::owed_reads`]): another path issued the read this one was for (audit
    /// R8-6).
    NotOwed,
    /// All the tracker's slots are taken.
    TooManyInFlight,
}

/// The SPI driver's state under the pipeline lock.
///
/// Both timers are started once the lock is released and stopped without waiting
/// (`SelfManagedIoSuspend`), so a callback can still run after a suspend: one that was already queued
/// or running, or a timer started just after the suspend stopped it. Each start is therefore
/// recorded here with the epoch it belongs to, and a callback acts only on a start of the current
/// epoch, which it consumes (audit R5).
#[derive(Debug)]
pub struct SpiSession {
    phase: Phase,
    /// The epoch of the last start of the mode-recovery timer that no callback has consumed.
    recovery_timer: Option<u32>,
    /// The epoch of the last start of the read-retry timer that no callback has consumed.
    read_retry_timer: Option<u32>,
}

impl Default for SpiSession {
    fn default() -> Self {
        Self::new()
    }
}

impl SpiSession {
    /// A device just created: in D3.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::D3,
            recovery_timer: None,
            read_retry_timer: None,
        }
    }

    /// The current phase.
    #[must_use]
    #[cfg(test)]
    pub(crate) const fn phase(&self) -> Phase {
        self.phase
    }

    /// The phase by its C name.
    #[must_use]
    pub const fn status(&self) -> DeviceStatus {
        match self.phase {
            Phase::D3 => DeviceStatus::D3,
            Phase::Unconfigured { .. } => DeviceStatus::D0ActiveAndUnconfigured,
            Phase::Configured { .. } => DeviceStatus::D0ActiveAndConfigured,
        }
    }

    /// Whether upper reads get lower reads.
    #[must_use]
    pub const fn is_configured(&self) -> bool {
        matches!(self.phase, Phase::Configured { .. })
    }

    /// `D0Entry`: the device is unconfigured, with a full recovery budget.
    pub const fn enter_d0(&mut self) {
        self.phase = Phase::Unconfigured {
            recovery_failures: 0,
        };
    }

    /// The mode switch of `SelfManagedIoInit` / `SelfManagedIoRestart` returned `status`.
    pub const fn mode_switched<R, const N: usize>(
        &mut self,
        reads: &ReadTracker<R, N>,
        status: NtStatus,
    ) -> ModeSwitched {
        if nt_success(status) {
            self.configure();
            ModeSwitched::Configured
        } else {
            self.enter_d0();
            self.recovery_timer = Some(reads.epoch());
            ModeSwitched::StartRecoveryTimer(RECOVERY_TIMER_DUE_TIME)
        }
    }

    const fn configure(&mut self) {
        self.phase = Phase::Configured { read_failures: 0 };
    }

    /// The mode-recovery timer fired: the epoch to check the attempt against, if the timer was
    /// started in the current epoch and the device is still waiting for the mode switch.
    #[must_use]
    pub fn begin_recovery<R, const N: usize>(
        &mut self,
        reads: &ReadTracker<R, N>,
    ) -> Option<RecoveryTicket> {
        let started_now = self.recovery_timer.take() == Some(reads.epoch());
        let waiting = matches!(self.phase, Phase::Unconfigured { .. });
        (started_now && waiting).then_some(RecoveryTicket {
            epoch: reads.epoch(),
        })
    }

    /// The timer's mode switch returned `status`. Applies only while the device has stayed in the
    /// epoch of `ticket` and is still unconfigured.
    pub const fn finish_recovery<R, const N: usize>(
        &mut self,
        reads: &ReadTracker<R, N>,
        ticket: RecoveryTicket,
        status: NtStatus,
    ) -> RecoveryAction {
        let Phase::Unconfigured { recovery_failures } = self.phase else {
            return RecoveryAction::Ignored;
        };
        if ticket.epoch != reads.epoch() {
            return RecoveryAction::Ignored;
        }
        if nt_success(status) {
            self.configure();
            return RecoveryAction::Configured;
        }
        let failures = recovery_failures.saturating_add(1);
        self.phase = Phase::Unconfigured {
            recovery_failures: failures,
        };
        if failures < MAX_RECOVERY_RETRIES {
            self.recovery_timer = Some(reads.epoch());
            RecoveryAction::Retry(RECOVERY_TIMER_DUE_TIME)
        } else {
            RecoveryAction::FailDevice
        }
    }

    /// The lower reads needed for `parked` upper reads: those no read in flight serves, while the
    /// device is configured.
    #[must_use]
    pub fn backlog_reads<R: Copy, const N: usize>(
        &self,
        reads: &ReadTracker<R, N>,
        parked: usize,
    ) -> usize {
        if self.is_configured() {
            parked.saturating_sub(reads.in_flight())
        } else {
            0
        }
    }

    /// Registers a lower read about to be sent, while the device is configured.
    ///
    /// # Errors
    /// [`ClaimRefused`] when the device is not configured or every slot is taken.
    pub(crate) fn admit<R: Copy, const N: usize>(
        &self,
        reads: &mut ReadTracker<R, N>,
        read: R,
    ) -> Result<ReadTicket, ClaimRefused> {
        if !self.is_configured() {
            return Err(ClaimRefused::NotConfigured);
        }
        reads.prepare(read).ok_or(ClaimRefused::TooManyInFlight)
    }

    /// A lower read succeeded: the read-retry budget is full again.
    pub(crate) const fn read_succeeded(&mut self) {
        if let Phase::Configured { read_failures } = &mut self.phase {
            *read_failures = 0;
        }
    }

    /// A lower read could not be issued, or the lower driver failed it.
    ///
    /// The budget counts rounds, not reads (audit R8-7): the first failure starts the read-retry
    /// timer and spends one unit, and the failures that follow before the timer runs belong to the
    /// same round. With several reads in flight, one fault of the lower driver fails all of them at
    /// once.
    ///
    /// A failure that says the device is gone ([`is_device_gone`]) spends nothing. The reads are
    /// still retried, at the longest delay, because nothing else would give the parked upper reads
    /// new lower reads if the device stayed; a removal stops the timer.
    pub(crate) fn read_failed<R, const N: usize>(
        &mut self,
        reads: &ReadTracker<R, N>,
        failure: ReadFailure,
    ) -> ReplenishAction {
        let Phase::Configured { read_failures } = &mut self.phase else {
            return ReplenishAction::None;
        };
        if self.read_retry_timer == Some(reads.epoch()) {
            return ReplenishAction::Scheduled;
        }
        let due_time = match failure {
            ReadFailure::Lower(status) if is_device_gone(status) => READ_RETRY_MAX_DUE_TIME,
            ReadFailure::Issue | ReadFailure::Lower(_) => {
                *read_failures = read_failures.saturating_add(1);
                if *read_failures > MAX_READ_RETRIES {
                    return ReplenishAction::FailDevice;
                }
                let shift = read_failures.saturating_sub(1).min(5);
                READ_RETRY_INITIAL_DUE_TIME.saturating_mul(1_i64 << shift)
            }
        };
        self.read_retry_timer = Some(reads.epoch());
        ReplenishAction::Retry(due_time)
    }

    /// The read-retry timer fired: whether it was started in the current epoch, while the device
    /// is configured.
    #[must_use]
    pub(crate) fn read_retry_due<R, const N: usize>(&mut self, reads: &ReadTracker<R, N>) -> bool {
        self.read_retry_timer.take() == Some(reads.epoch()) && self.is_configured()
    }

    /// `SelfManagedIoSuspend` / `D0Exit`: the device is in D3 and a new epoch starts. Returns the
    /// sent reads to cancel.
    pub(crate) fn suspend<R: Copy, const N: usize>(
        &mut self,
        reads: &mut ReadTracker<R, N>,
    ) -> SuspendedReads<R, N> {
        self.phase = Phase::D3;
        reads.suspend()
    }
}

#[cfg(test)]
mod tests;
