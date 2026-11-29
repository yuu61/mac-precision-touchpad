//! PnP and power callbacks, the mode-recovery timer and the read-retry timer.

use super::{Escalation, SpiIo, issue_backlog_reads};
use crate::hid::pipeline::{self, Clock as _};
use crate::spi::runtime::{D0_EXIT_DRAIN_STATUS, DeviceRuntime, DeviceStatus, RecoveryAction};
use crate::spi::status::{NtStatus, STATUS_SUCCESS};

/// `D0Entry`: forgets the contacts, marks the device unconfigured and starts the reporting clock.
/// No device I/O.
pub fn d0_entry<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> NtStatus {
    io.with_pipeline(|_, pipeline| pipeline.delivery.contacts.reset());
    let frequency = io.query_performance_frequency();
    runtime.on_d0_entry(frequency)
}

/// What [`self_managed_io_suspend`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suspended {
    /// Lower reads cancelled.
    pub cancelled: usize,
    /// Whether the mode-recovery timer was queued.
    pub timer_was_queued: bool,
}

/// `SelfManagedIoSuspend`, which runs before every `D0Exit`.
///
/// 1. Under the lock: the device is in D3 and a new epoch starts. No lower read is sent from now
///    on, and the completion of every read sent before is stale.
/// 2. Every read that was in flight is cancelled. Their completions are not waited for.
/// 3. Both timers are stopped without waiting. A callback that is already running finds the device
///    suspended and does nothing.
pub fn self_managed_io_suspend<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> Suspended {
    let cancelled = pipeline::cancel_in_flight_reads(io, |pipeline| {
        pipeline.delivery.contacts.reset();
        runtime.suspend(&mut pipeline.reads)
    });
    let _retry_was_queued = io.stop_read_retry_timer();
    let timer_was_queued = io.stop_recovery_timer();
    Suspended {
        cancelled,
        timer_was_queued,
    }
}

/// What [`d0_exit`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D0Exited {
    /// The callback's return value: always `STATUS_SUCCESS`.
    pub status: NtStatus,
    /// Parked upper reads completed with [`D0_EXIT_DRAIN_STATUS`].
    pub drained: usize,
}

/// `D0Exit`: suspends whatever [`self_managed_io_suspend`] left, completes every parked upper read
/// with [`D0_EXIT_DRAIN_STATUS`], and switches the trackpad back to mouse mode. The switch is best
/// effort: on a surprise removal it fails, and its status is ignored.
pub fn d0_exit<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> D0Exited {
    let mut status = STATUS_SUCCESS;
    let _cancelled = pipeline::cancel_in_flight_reads(io, |pipeline| {
        pipeline.delivery.contacts.reset();
        let (d0_exit_status, suspended) = runtime.on_d0_exit(&mut pipeline.reads);
        status = d0_exit_status;
        suspended
    });
    let drained = pipeline::drain_parked_reads(io, D0_EXIT_DRAIN_STATUS);
    let _mode_off_status = io.set_state(false);
    D0Exited { status, drained }
}

/// What [`self_managed_io_init_or_restart`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelfManagedIo {
    /// The callback's return value: always `STATUS_SUCCESS`.
    pub status: NtStatus,
    /// The status of the mode switch.
    pub set_state: NtStatus,
    /// The device is configured, and this many lower reads were issued for upper reads parked
    /// before.
    pub configured: Option<usize>,
    /// The mode switch failed and the mode-recovery timer was started.
    pub recovery_timer_started: bool,
}

/// `SelfManagedIoInit` and `SelfManagedIoRestart`: the mode switch. Success configures the device,
/// starts a new reporting session and issues one lower read for every upper read already parked.
/// Failure starts the mode-recovery timer.
pub fn self_managed_io_init_or_restart<Io: SpiIo>(
    io: &mut Io,
    runtime: &DeviceRuntime,
) -> SelfManagedIo {
    let set_state = io.set_state(true);
    let outcome = io.with_pipeline(|clock, pipeline| {
        runtime.on_self_managed_io_init_or_restart(&mut pipeline.reads, set_state, || {
            clock.query_performance_frequency()
        })
    });
    let configured = outcome.configured.then(|| issue_backlog_reads(io, runtime));
    if let Some(due_time) = outcome.start_recovery_timer {
        io.start_recovery_timer(due_time);
    }
    SelfManagedIo {
        status: outcome.status,
        set_state,
        configured,
        recovery_timer_started: outcome.start_recovery_timer.is_some(),
    }
}

/// What [`recovery_timer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryTimer {
    /// The device is not waiting for the mode switch (it is in D3, or configured): nothing was sent.
    Skipped(DeviceStatus),
    /// The mode switch was sent.
    Ran {
        /// Its status.
        set_state: NtStatus,
        /// What followed from it.
        action: RecoveryAction,
        /// Lower reads issued for parked upper reads, when the device became configured.
        issued: usize,
    },
}

/// The mode-recovery timer, a passive-level callback some time after a failed mode switch.
///
/// It only works on a device that is in D0 and still unconfigured. It sends the mode switch again.
/// Success configures the device and issues the backlog, unless the device was suspended while the
/// switch ran. Failure starts the timer again, until the budget is spent and the device is failed.
pub fn recovery_timer<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> RecoveryTimer {
    let Some(ticket) = io.with_pipeline(|_, pipeline| runtime.begin_recovery(&pipeline.reads))
    else {
        return RecoveryTimer::Skipped(runtime.device_status());
    };
    let set_state = io.set_state(true);
    let action = io.with_pipeline(|clock, pipeline| {
        runtime.finish_recovery(&mut pipeline.reads, ticket, set_state, || {
            clock.query_performance_frequency()
        })
    });
    let mut issued = 0;
    match action {
        RecoveryAction::Configured => issued = issue_backlog_reads(io, runtime),
        RecoveryAction::Retry(due_time) => io.start_recovery_timer(due_time),
        RecoveryAction::FailDevice => io.fail_device(Escalation::ModeRecovery),
        RecoveryAction::Ignored => {}
    }
    RecoveryTimer::Ran {
        set_state,
        action,
        issued,
    }
}

/// The read-retry timer, a passive-level callback after a lower read could not be issued or failed:
/// issues the lower reads that parked upper reads are missing. Returns how many.
pub fn read_retry_timer<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> usize {
    issue_backlog_reads(io, runtime)
}
