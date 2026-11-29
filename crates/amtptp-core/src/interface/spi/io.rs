//! The driver's callbacks without the framework: what each one decides, and the order of its
//! framework calls.
//!
//! The driver crate implements [`SpiIo`] (and the traits of [`crate::hid::pipeline`]) with one
//! framework call per method and calls these functions from its callbacks. The host tests implement
//! the same traits with a recording model, so they run what the driver runs.
//!
//! The read path is here; PnP, power and the timers are in [`power`].

mod power;

pub use power::{
    D0Exited, RecoveryTimer, SelfManagedIo, Suspended, d0_entry, d0_exit, read_retry_timer,
    recovery_timer, self_managed_io_init_or_restart, self_managed_io_suspend,
};

use crate::hid::pipeline::{
    self, Clock as _, CompletedRead, Delivered, DeliveryStep, Issued, LowerReads,
};
use crate::hid::read_tracker::LowerReadOrigin;
use crate::spi::device::SpiTrackpadInfo;
use crate::spi::runtime::{ClaimRefused, DeviceRuntime, ReplenishAction};
use crate::spi::status::{NtStatus, nt_success};

/// Why the driver gives up on the device ([`SpiIo::fail_device`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escalation {
    /// Lower reads kept failing ([`crate::spi::runtime::MAX_READ_RETRIES`]).
    ReadReplenish,
    /// The mode switch kept failing ([`crate::spi::runtime::MAX_RECOVERY_RETRIES`]).
    ModeRecovery,
}

/// The framework calls of the SPI driver that the read pipeline does not already name. The lower
/// reads go to the device's local I/O target, so there is nothing to choose
/// ([`LowerReads::Target`] is `()`).
pub trait SpiIo: LowerReads<Target = ()> {
    /// `WdfTimerStart` of the mode-recovery timer.
    fn start_recovery_timer(&mut self, due_time: i64);

    /// `WdfTimerStop(Wait = FALSE)` of the mode-recovery timer. Returns whether it was queued.
    fn stop_recovery_timer(&mut self) -> bool;

    /// `WdfTimerStart` of the read-retry timer.
    fn start_read_retry_timer(&mut self, due_time: i64);

    /// `WdfTimerStop(Wait = FALSE)` of the read-retry timer. Returns whether it was queued.
    fn stop_read_retry_timer(&mut self) -> bool;

    /// The mode switch ([`crate::spi::wire::with_set_state_packet`]), sent synchronously. Only called
    /// from the `PASSIVE_LEVEL` callbacks in [`power`].
    fn set_state(&mut self, enabled: bool) -> NtStatus;

    /// `WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`.
    fn fail_device(&mut self, reason: Escalation);
}

/// What [`read_report`] did with an upper read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadReport {
    /// The queue refused the read, which was completed with that status.
    NotParked,
    /// The read is parked. The device is not configured, so no lower read was issued; the read gets
    /// one when the device becomes configured ([`issue_backlog_reads`]).
    Parked,
    /// The read is parked and [`issue_lower_read`] ran.
    Issued(Issued<ClaimRefused>),
}

/// `IOCTL_HID_READ_REPORT`: parks the read and, while the device is configured, issues one lower
/// read for it.
pub fn read_report<Io: SpiIo>(
    io: &mut Io,
    runtime: &DeviceRuntime,
    upper: Io::Upper,
) -> ReadReport {
    if !pipeline::park_upper_read(io, upper) {
        return ReadReport::NotParked;
    }
    if runtime.should_issue_lower_read() {
        ReadReport::Issued(issue_lower_read(io, runtime))
    } else {
        ReadReport::Parked
    }
}

/// Issues one lower read. A framework failure counts against the read-retry budget
/// ([`note_read_failure`]); the upper read stays parked either way.
pub fn issue_lower_read<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> Issued<ClaimRefused> {
    let issued = pipeline::issue_lower_read(io, (), |reads, read| {
        runtime.prepare_lower_read(reads, read)
    });
    if matches!(issued, Issued::Failed(_)) {
        note_read_failure(io, runtime);
    }
    issued
}

/// Issues one lower read for every parked upper read that none in flight serves, while the device
/// is configured. Returns how many it issued.
pub fn issue_backlog_reads<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) -> usize {
    let parked = io.parked_read_count();
    let missing = io.with_pipeline(|_, pipeline| runtime.backlog_reads(&pipeline.reads, parked));
    for _ in 0..missing {
        let _issued = issue_lower_read(io, runtime);
    }
    missing
}

/// A lower read could not be issued, or failed: arms the read-retry timer, or fails the device
/// once the budget is spent.
pub fn note_read_failure<Io: SpiIo>(io: &mut Io, runtime: &DeviceRuntime) {
    match runtime.note_lower_read_failure() {
        ReplenishAction::None => {}
        ReplenishAction::Retry(due_time) => io.start_read_retry_timer(due_time),
        ReplenishAction::FailDevice => io.fail_device(Escalation::ReadReplenish),
    }
}

/// What [`lower_read_completed`] did with a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadCompletion {
    /// The read was sent before the last suspend. Its data is dropped and the queue is left alone.
    Stale,
    /// The lower driver failed the read with this status ([`note_read_failure`] ran).
    LowerFailed(NtStatus),
    /// No upper read was parked (the status of the retrieve). The packet is dropped.
    Dropped(NtStatus),
    /// An upper read was completed: with its report (`None`), or with the status of the step that
    /// failed.
    Delivered(Option<(DeliveryStep, NtStatus)>),
}

/// What the completion found under the lock.
enum Step<U> {
    Stale,
    LowerFailed,
    Delivered(Delivered<U>),
}

/// The completion routine of a lower read.
///
/// Under one hold of the lock: unregisters the read, and for a successful read of the current epoch
/// takes the oldest parked upper read, converts the packet and copies the report
/// ([`pipeline::deliver_to_parked_read`]). Then completes the upper read in report order and deletes
/// the lower read and its memory, in that order, on every path.
pub fn lower_read_completed<Io: SpiIo>(
    io: &mut Io,
    runtime: &DeviceRuntime,
    trackpad: &SpiTrackpadInfo,
    completed: CompletedRead<'_, Io::Read, Io::Memory>,
) -> ReadCompletion {
    let CompletedRead {
        read,
        memory,
        ticket,
        status,
        information,
        packet,
    } = completed;
    let step = io.with_pipeline(|locked, pipeline| {
        if runtime.finish_lower_read(&mut pipeline.reads, read, ticket) == LowerReadOrigin::Stale {
            return Step::Stale;
        }
        if !nt_success(status) {
            return Step::LowerFailed;
        }
        runtime.reset_read_failures();
        Step::Delivered(pipeline::deliver_to_parked_read(
            locked,
            &mut pipeline.delivery,
            |clock, contacts| {
                runtime.complete_lower_read(trackpad, contacts, information as u64, packet, || {
                    clock.query_performance_counter()
                })
            },
        ))
    });
    let completion = match step {
        Step::Stale => ReadCompletion::Stale,
        Step::LowerFailed => {
            note_read_failure(io, runtime);
            ReadCompletion::LowerFailed(status)
        }
        Step::Delivered(Delivered::NoParkedRead(retrieve_status)) => {
            ReadCompletion::Dropped(retrieve_status)
        }
        Step::Delivered(Delivered::Queued {
            completion,
            failure,
        }) => {
            pipeline::drain_completions(io, completion);
            ReadCompletion::Delivered(failure)
        }
    };
    io.delete_read(read);
    io.delete_read_memory(memory);
    completion
}
