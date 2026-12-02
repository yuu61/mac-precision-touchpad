//! PnP and power callbacks, the mode-recovery timer and the read-retry timer.

use super::{Escalation, SpiIo, issue_backlog_reads};
use crate::hid::status::NtStatus;
use crate::io::pipeline::{self, Clock as _};
use crate::spi::device::{
    DESIRED_REPORT_TYPE_VALUE_LEN, DeviceConfig, SharedDeviceConfig, desired_report_type_value,
};
use crate::spi::runtime::{D0_EXIT_DRAIN_STATUS, DeviceRuntime};
use crate::spi::session::{DeviceStatus, ModeSwitched, RecoveryAction};
use crate::spi::wire::LOWER_ATTRIBUTES_LEN;

/// `AmtPtpEvtDevicePrepareHardware` (Device.c:166-317), at `PASSIVE_LEVEL`. Returns the
/// configuration it stored, or the status the callback returns.
///
/// 1. The lower `IOCTL_HID_GET_DEVICE_ATTRIBUTES` into a zeroed 32-byte buffer
///    ([`SpiIo::query_lower_attributes`]), then the IDs and the model ([`DeviceConfig::identify`]).
///    The IDs are stored even when the lookup fails, as in C. A failed request or lookup returns
///    its status, and the registry is not read.
/// 2. Both selective-reporting switches on (not in C, which never used them). `D0Entry`, which
///    always follows, forgets the contacts.
/// 3. `DesiredReportType` read into a zeroed buffer (SPI-B24, [`SpiIo::query_desired_report_type`])
///    and applied ([`DeviceConfig::apply_desired_report_type`]); the callback returns
///    `STATUS_SUCCESS` whatever the registry step did.
///
/// # Errors
/// The status of the failed lower request, or `STATUS_NOT_FOUND` for a device not in the table.
pub fn prepare_hardware<Io: SpiIo>(
    io: &mut Io,
    shared: &SharedDeviceConfig,
    runtime: &DeviceRuntime,
) -> Result<DeviceConfig, NtStatus> {
    let mut attributes = [0_u8; LOWER_ATTRIBUTES_LEN];
    let status = io.query_lower_attributes(&mut attributes);
    let mut config = shared.load();
    let identified = config.identify(status, &attributes);
    shared.store(&config);
    identified?;
    runtime.reporting().reset();
    let mut value = [0_u8; DESIRED_REPORT_TYPE_VALUE_LEN];
    let desired = io
        .query_desired_report_type(&mut value)
        .and_then(|query_status| desired_report_type_value(query_status, value));
    config.apply_desired_report_type(desired);
    shared.store(&config);
    Ok(config)
}

/// `D0Entry`: forgets the contacts, marks the device unconfigured and starts the reporting clock.
/// No device I/O.
pub fn d0_entry<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) {
    io.with_pipeline(|_, pipeline| {
        pipeline.delivery.contacts.reset();
        pipeline.session.enter_d0();
    });
    let frequency = io.query_performance_frequency();
    runtime.restart_clock(frequency);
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
/// 3. Both timers are stopped without waiting. A callback that runs anyway, now or after the next
///    `D0Entry`, finds that its start belongs to an earlier epoch and does nothing; one that is
///    already past that check has its result ignored by the epoch check that follows. The mode
///    switch of such a mode-recovery callback is still sent, and it can reach the trackpad after
///    the switch back to mouse mode of [`d0_exit`] (SPI-X13).
pub fn self_managed_io_suspend<Io: SpiIo>(io: &mut Io) -> Suspended {
    let cancelled = pipeline::cancel_in_flight_reads(io, |pipeline| {
        pipeline.delivery.contacts.reset();
        pipeline.session.suspend(&mut pipeline.reads)
    });
    let _retry_was_queued = io.stop_read_retry_timer();
    let timer_was_queued = io.stop_recovery_timer();
    Suspended {
        cancelled,
        timer_was_queued,
    }
}

/// What [`d0_exit`] did. The callback returns `STATUS_SUCCESS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D0Exited {
    /// Parked upper reads completed with `D0_EXIT_DRAIN_STATUS`.
    pub drained: usize,
}

/// `D0Exit`: suspends whatever [`self_managed_io_suspend`] left, completes every parked upper read
/// with `D0_EXIT_DRAIN_STATUS`, and switches the trackpad back to mouse mode. The switch is best
/// effort: on a surprise removal it fails, and its status is ignored.
pub fn d0_exit<Io: SpiIo>(io: &mut Io) -> D0Exited {
    let _cancelled = pipeline::cancel_in_flight_reads(io, |pipeline| {
        pipeline.delivery.contacts.reset();
        pipeline.session.suspend(&mut pipeline.reads)
    });
    let drained = pipeline::drain_parked_reads(io, D0_EXIT_DRAIN_STATUS);
    let _mode_off_status = io.set_state(false);
    D0Exited { drained }
}

/// What [`self_managed_io_init_or_restart`] did. The callback returns `STATUS_SUCCESS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelfManagedIo {
    /// The status of the mode switch.
    pub set_state: NtStatus,
    /// The device is configured, and this many lower reads were sent for upper reads parked before
    /// ([`issue_backlog_reads`]).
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
    let switched = io.with_pipeline(|clock, pipeline| {
        let switched = pipeline.session.mode_switched(&pipeline.reads, set_state);
        if switched == ModeSwitched::Configured {
            runtime.restart_clock(clock.query_performance_frequency());
        }
        switched
    });
    match switched {
        ModeSwitched::Configured => SelfManagedIo {
            set_state,
            configured: Some(issue_backlog_reads(io)),
            recovery_timer_started: false,
        },
        ModeSwitched::StartRecoveryTimer(due_time) => {
            io.start_recovery_timer(due_time);
            SelfManagedIo {
                set_state,
                configured: None,
                recovery_timer_started: true,
            }
        }
    }
}

/// What [`recovery_timer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryTimer {
    /// The timer was started before the last suspend, or the device is not waiting for the mode
    /// switch (it is in D3, or configured): nothing was sent.
    Skipped(DeviceStatus),
    /// The mode switch was sent.
    Ran {
        /// Its status.
        set_state: NtStatus,
        /// What followed from it.
        action: RecoveryAction,
        /// Lower reads sent for parked upper reads, when the device became configured.
        issued: usize,
    },
}

/// The mode-recovery timer, a passive-level callback some time after a failed mode switch.
///
/// It only works on a device that is in D0 and still unconfigured, and only for a start of the
/// current power cycle (an earlier one is stale, audit R5). It sends the mode switch again.
/// Success configures the device and issues the backlog, unless the device was suspended while the
/// switch ran. Failure starts the timer again, until the budget is spent and the device is failed.
pub fn recovery_timer<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> RecoveryTimer {
    let begun = io.with_pipeline(|_, pipeline| {
        pipeline
            .session
            .begin_recovery(&pipeline.reads)
            .ok_or_else(|| pipeline.session.status())
    });
    let ticket = match begun {
        Ok(ticket) => ticket,
        Err(status) => return RecoveryTimer::Skipped(status),
    };
    let set_state = io.set_state(true);
    let action = io.with_pipeline(|clock, pipeline| {
        let action = pipeline
            .session
            .finish_recovery(&pipeline.reads, ticket, set_state);
        if action == RecoveryAction::Configured {
            runtime.restart_clock(clock.query_performance_frequency());
        }
        action
    });
    let mut issued = 0;
    match action {
        RecoveryAction::Configured => issued = issue_backlog_reads(io),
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
/// issues the lower reads that parked upper reads are missing, and returns how many were sent
/// ([`issue_backlog_reads`]). A timer started before the last suspend, or one that finds the device
/// unconfigured (or failed), issues nothing (`None`): the configuration of the new power cycle
/// issues its own backlog (audit R5).
pub fn read_retry_timer<Io: SpiIo>(io: &mut Io) -> Option<usize> {
    let due = io.with_pipeline(|_, pipeline| pipeline.session.read_retry_due(&pipeline.reads));
    due.then(|| issue_backlog_reads(io))
}
