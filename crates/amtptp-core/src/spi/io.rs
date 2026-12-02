//! The driver's callbacks without the framework: what each one decides, and the order of its
//! framework calls.
//!
//! The driver crate implements [`SpiIo`] (and the traits of [`crate::io::pipeline`]) with one
//! framework call per method (the registry read of [`SpiIo::query_desired_report_type`] is three)
//! and calls these functions from its callbacks. The host tests implement
//! the same traits with a recording model, so they run what the driver runs.
//!
//! The read path is here; `PrepareHardware`, PnP, power and the timers are in `power`.

mod power;

pub use power::{
    D0Exited, RecoveryTimer, SelfManagedIo, Suspended, d0_entry, d0_exit, prepare_hardware,
    read_retry_timer, recovery_timer, self_managed_io_init_or_restart, self_managed_io_suspend,
};

use crate::hid::status::{NtStatus, nt_success};
use crate::io::pipeline::{
    self, Clock as _, CompletedRead, Delivered, DeliveryStep, Issued, LowerReads, ReadRefused,
    admit_owed, owed_reads,
};
use crate::io::read_tracker::LowerReadOrigin;
use crate::spi::device::{DESIRED_REPORT_TYPE_VALUE_LEN, SpiTrackpadInfo};
use crate::spi::feature;
use crate::spi::runtime::DeviceRuntime;
use crate::spi::session::{ReadFailure, ReplenishAction, SpiSession};
use crate::spi::wire::LOWER_ATTRIBUTES_LEN;

/// Why the driver gives up on the device ([`SpiIo::fail_device`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escalation {
    /// Lower reads kept failing ([`crate::spi::session::MAX_READ_RETRIES`]).
    ReadReplenish,
    /// The mode switch kept failing ([`crate::spi::session::MAX_RECOVERY_RETRIES`]).
    ModeRecovery,
}

/// The framework calls of the SPI driver that the read pipeline does not already name. The lower
/// reads go to the device's local I/O target, so there is nothing to choose
/// ([`LowerReads::Target`] is `()`), and the driver's state under the pipeline lock is a
/// [`SpiSession`].
pub trait SpiIo: LowerReads<Target = (), Session = SpiSession> {
    /// `WdfTimerStart` of the mode-recovery timer.
    fn start_recovery_timer(&mut self, due_time: i64);

    /// `WdfTimerStop(Wait = FALSE)` of the mode-recovery timer. Returns whether it was queued.
    fn stop_recovery_timer(&mut self) -> bool;

    /// `WdfTimerStart` of the read-retry timer.
    fn start_read_retry_timer(&mut self, due_time: i64);

    /// `WdfTimerStop(Wait = FALSE)` of the read-retry timer. Returns whether it was queued.
    fn stop_read_retry_timer(&mut self) -> bool;

    /// The mode switch ([`crate::spi::wire::with_set_state_packet`]), sent synchronously. Only called
    /// from the `PASSIVE_LEVEL` callbacks in `power`.
    fn set_state(&mut self, enabled: bool) -> NtStatus;

    /// `WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`.
    fn fail_device(&mut self, reason: Escalation);

    /// [`crate::spi::wire::LOWER_ATTRIBUTES_IOCTL`] to the local I/O target, sent synchronously with
    /// `attributes` as its output buffer. Only called from [`prepare_hardware`], at `PASSIVE_LEVEL`.
    fn query_lower_attributes(&mut self, attributes: &mut [u8; LOWER_ATTRIBUTES_LEN]) -> NtStatus;

    /// Opens the driver's `Parameters` key ([`crate::spi::device::PARAMETERS_KEY_ACCESS`]), reads
    /// [`crate::spi::device::DESIRED_REPORT_TYPE_VALUE_NAME`] into `value` (a value length of
    /// [`DESIRED_REPORT_TYPE_VALUE_LEN`]) and closes the key. Returns the status of the query, or
    /// `None` when the key does not open. Only called from [`prepare_hardware`], at `PASSIVE_LEVEL`.
    fn query_desired_report_type(
        &mut self,
        value: &mut [u8; DESIRED_REPORT_TYPE_VALUE_LEN],
    ) -> Option<NtStatus>;
}

/// What [`read_report`] did with an upper read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadReport {
    /// The queue refused the read, which was completed with that status.
    NotParked,
    /// The read is parked. The device is not configured, so no lower read was issued; the read gets
    /// one when the device becomes configured ([`issue_backlog_reads`]).
    Parked,
    /// The read is parked and `issue_lower_read` ran.
    Issued(Issued<ReadRefused>),
}

/// `IOCTL_HID_READ_REPORT`: parks the read and, while the device is configured, issues one lower
/// read for it.
pub fn read_report<Io: SpiIo>(io: &mut Io, upper: Io::Upper) -> ReadReport {
    if !pipeline::park_upper_read(io, upper) {
        return ReadReport::NotParked;
    }
    if io.with_pipeline(|_, pipeline| pipeline.session.is_configured()) {
        ReadReport::Issued(issue_lower_read(io))
    } else {
        ReadReport::Parked
    }
}

/// Issues one lower read, for a parked upper read that no read in flight serves, while the device is
/// configured ([`admit_owed`]): the dispatch path and the backlog both issue reads, and only the
/// decision under the lock keeps them from issuing two for one upper read (audit R8-6). A framework
/// failure counts against the read-retry budget ([`note_read_failure`]); the upper read stays parked
/// either way.
pub(crate) fn issue_lower_read<Io: SpiIo>(io: &mut Io) -> Issued<ReadRefused> {
    let issued = pipeline::issue_lower_read(io, (), |locked, reads, session, read| {
        admit_owed(locked, reads, session.is_configured(), read)
    });
    if matches!(issued, Issued::Failed(_)) {
        let action = io.with_pipeline(|_, pipeline| {
            pipeline
                .session
                .read_failed(&pipeline.reads, ReadFailure::Issue)
        });
        note_read_failure(io, action);
    }
    issued
}

/// Issues one lower read for every parked upper read that none in flight serves, while the device
/// is configured. Returns how many were sent.
///
/// Stops at the first read that is refused (another path issued the rest, the device was suspended,
/// or every slot is taken), and at a read that could not be issued and failed the device. Another
/// failure arms the read-retry timer, or belongs to the round that armed it, and the loop goes on.
pub fn issue_backlog_reads<Io: SpiIo>(io: &mut Io) -> usize {
    let owed = io.with_pipeline(|locked, pipeline| {
        if pipeline.session.is_configured() {
            owed_reads(locked, &pipeline.reads)
        } else {
            0
        }
    });
    let mut sent = 0_usize;
    for _ in 0..owed {
        match issue_lower_read(io) {
            Issued::Sent => sent += 1,
            Issued::Refused(_) => break,
            Issued::Failed(_) => {
                if !io.with_pipeline(|_, pipeline| pipeline.session.is_configured()) {
                    break;
                }
            }
        }
    }
    sent
}

/// Acts on [`SpiSession::read_failed`]: arms the read-retry timer, or fails the device once the
/// budget is spent.
pub(crate) fn note_read_failure<Io: SpiIo>(io: &mut Io, action: ReplenishAction) {
    match action {
        ReplenishAction::None | ReplenishAction::Scheduled => {}
        ReplenishAction::Retry(due_time) => io.start_read_retry_timer(due_time),
        ReplenishAction::FailDevice => io.fail_device(Escalation::ReadReplenish),
    }
}

/// `IOCTL_HID_SET_FEATURE`: updates the PTP flags ([`feature::set_feature`]). While surface
/// reports are off the host is sent no contacts, so the contacts it last saw are forgotten too.
pub fn set_feature<Io: SpiIo>(
    io: &mut Io,
    runtime: &DeviceRuntime,
    report_id: u8,
    report_buffer_len: u32,
    report: Option<&[u8]>,
) -> NtStatus {
    let status = feature::set_feature(runtime.reporting(), report_id, report_buffer_len, report);
    if !runtime.reporting().effective().surface {
        io.with_pipeline(|_, pipeline| pipeline.delivery.contacts.reset());
    }
    status
}

/// What [`lower_read_completed`] did with a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadCompletion {
    /// The read was sent before the last suspend. Its data is dropped and the queue is left alone.
    Stale,
    /// The lower driver failed the read with this status (`note_read_failure` ran).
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
    LowerFailed(ReplenishAction),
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
        if pipeline.reads.finish(read, ticket) == LowerReadOrigin::Stale {
            return Step::Stale;
        }
        if !nt_success(status) {
            return Step::LowerFailed(
                pipeline
                    .session
                    .read_failed(&pipeline.reads, ReadFailure::Lower(status)),
            );
        }
        pipeline.session.read_succeeded();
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
        Step::LowerFailed(action) => {
            note_read_failure(io, action);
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
