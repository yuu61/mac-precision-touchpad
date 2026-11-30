//! The filter's callbacks without the framework: what each one decides, and the order of its
//! framework calls.
//!
//! The driver crate implements [`FilterIo`], [`UpperRequests`] and [`DeviceAdd`] (and the traits of
//! [`amtptp_core::hid::pipeline`]) with one framework call per method and calls these functions from
//! its callbacks. The host tests implement the same traits with a recording model, so they run what
//! the driver runs.
//!
//! The read path (`Input.c`) is here; the dispatcher (`Queue.c`, `Hid.c`) is in [`dispatch`], PnP,
//! power, the data source's opening and closing and the recovery timer (`Device.c`) in [`power`],
//! the search for the data source in [`source`], and `AddDevice` in [`add`].
//!
//! Lower reads are triggered by an upper `READ_REPORT` while the device is configured, and by
//! [`issue_backlog_reads`] after the device became configured, from the recovery timer, and from the
//! recovery work item after an empty, failed or other report. A delivered report does not issue
//! another read: the pipeline is 1:1 with upper reads.
//!
//! Every lower read is registered in the pipeline's read tracker before it is sent and unregistered
//! when it completes (not in C). The registration is refused once the device is not configured;
//! `D0Exit` and the closing of the data source cancel the reads in flight and start a new epoch, and
//! a read sent before that is dropped when it completes ([`ReadCompletion::Stale`]), so it never
//! serves an upper read parked after the resume (P3 fix of HF-B14).

mod add;
mod dispatch;
mod power;
pub mod source;

pub use add::{DeviceAdd, add_device};
pub use dispatch::{UpperRequests, dispatch_internal_ioctl};
pub use power::{
    D0Exited, configure_multitouch, d0_entry, d0_exit, prepare_hardware, recovery_timer,
    self_managed_io_init, self_managed_io_restart, source_closed, source_opened, source_reopened,
};

use amtptp_core::hid::input::PTP_REPORT_LEN;
use amtptp_core::hid::pipeline::{
    self, Clock as _, CompletedRead, Delivered, DeliveryStep, IssueFailure, Issued, LowerReads,
    deliver_to_parked_read, owed_reads,
};
use amtptp_core::hid::read_tracker::LowerReadOrigin;
use amtptp_core::hid::status::{NtStatus, nt_success};

use super::config::TRANSPORT_RETRY_DUE_TIME;
use super::input::{classify_lower_read, finish_tracked_report};
use crate::application::bluetooth::{DeviceState, LowerReadClass, ReadAction, SwitchCaller};
use crate::infrastructure::bth::{PADDED_REPORT_LEN, PaddedReport, unpad_report};
use crate::infrastructure::magic_trackpad::{ModeSwitch, decode_raw_packet};

/// `WDF_DEVICE_FAILED_ACTION` of [`FilterIo::fail_device`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailedAction {
    /// `WdfDeviceFailedAttemptRestart`: a lower read could not be built.
    AttemptRestart,
    /// `WdfDeviceFailedNoRestart`: the lower device is not an Apple trackpad.
    NoRestart,
}

/// The framework calls of the filter that the read pipeline does not already name. The lower reads
/// and the mode switch go to the data source, the vendor collection that `AmtPtpBthFilter` declares
/// ([`LowerReads::Target`]).
pub trait FilterIo: LowerReads {
    /// The data source's target, or `None` while it is not published. The callbacks only ask while
    /// the source is open, so `None` is a race with its closing.
    fn source_target(&mut self) -> Option<Self::Target>;

    /// `WdfTimerStart` of the recovery timer.
    fn start_recovery_timer(&mut self, due_time: i64);

    /// `WdfTimerStop(Wait = FALSE)` of the recovery timer. Returns whether it was queued.
    fn stop_recovery_timer(&mut self) -> bool;

    /// `WdfWorkItemEnqueue` of the recovery work item (a no-op while it is queued).
    fn enqueue_recovery_work_item(&mut self);

    /// The mode switch: the class `IOCTL_HID_SET_FEATURE` with `report` as input, sent
    /// synchronously. Only called at `PASSIVE_LEVEL`.
    fn send_mode_switch(&mut self, target: Self::Target, report: ModeSwitch) -> NtStatus;

    /// `WdfDeviceSetFailed`.
    fn fail_device(&mut self, action: FailedAction);
}

/// Why a lower read was not registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The device is not configured (stopped, or its data source closed, since the read was
    /// created).
    NotConfigured,
    /// Every parked upper read already has a lower read in flight ([`owed_reads`]): another path
    /// issued the read this one was for (audit R8-6).
    NotOwed,
    /// The read tracker is full.
    TooManyInFlight,
}

/// What [`issue_lower_read`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowerRead {
    /// The data source is closed: nothing was created.
    SourceClosed,
    /// The data source's target is not published (the source is closing): nothing was created.
    NoTarget,
    /// The read went through the pipeline.
    Issued(Issued<Refused>),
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
    Issued(LowerRead),
}

/// `PtpFilterInputProcessRequest` (Input.c:6-28): parks the upper read in `HidReadQueue` (a read
/// the queue refuses is completed with that status) and, while the device is configured, issues one
/// lower read for it.
pub fn read_report<Io: FilterIo>(io: &mut Io, state: &DeviceState, upper: Io::Upper) -> ReadReport {
    if !pipeline::park_upper_read(io, upper) {
        return ReadReport::NotParked;
    }
    if state.device_configured() {
        ReadReport::Issued(issue_lower_read(io, state))
    } else {
        ReadReport::Parked
    }
}

/// `PtpFilterInputIssueTransportRequest` (Input.c:39-117): creates, formats, registers and sends
/// one lower read ([`pipeline::issue_lower_read`]), for a parked upper read that no read in flight
/// serves. C issued it unconditionally; the dispatch path and the backlog both issue reads, and only
/// the decision under the lock keeps them from issuing two for one upper read (audit R8-6).
///
/// The power word and the source's target are read once. The source can close in between (a
/// query-remove of `Col03`); the target then stays valid but closed, and the format or the send
/// fails.
///
/// What a failure leads to:
/// - the create or the send: the device is no longer configured and the recovery timer is started
///   (3 s), as in C ("this can fail for Bluetooth devices"), unless the device left D0, its source
///   closed or another failed read unconfigured it meanwhile;
/// - the memory: `WdfDeviceSetFailed(AttemptRestart)`, as in C;
/// - the format: the same, unless the power word changed meanwhile (the device left D0, its source
///   closed, or another failed read unconfigured it); then the read is dropped quietly, like a
///   refused registration, instead of restarting the device (not in C).
pub fn issue_lower_read<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> LowerRead {
    let seen = state.power().load();
    if !seen.source_open() {
        return LowerRead::SourceClosed;
    }
    let Some(target) = io.source_target() else {
        return LowerRead::NoTarget;
    };
    let issued = pipeline::issue_lower_read(io, target, |locked, reads, _, read| {
        if !state.device_configured() {
            Err(Refused::NotConfigured)
        } else if owed_reads(locked, reads) == 0 {
            Err(Refused::NotOwed)
        } else {
            reads.prepare(read).ok_or(Refused::TooManyInFlight)
        }
    });
    match issued {
        Issued::Failed(IssueFailure::Create(_) | IssueFailure::Send) => {
            if state.power().unconfigure(seen) {
                io.start_recovery_timer(TRANSPORT_RETRY_DUE_TIME);
            }
        }
        Issued::Failed(IssueFailure::Memory(_)) => io.fail_device(FailedAction::AttemptRestart),
        Issued::Failed(IssueFailure::Format(_)) => {
            if state.power().unchanged_since(seen) {
                io.fail_device(FailedAction::AttemptRestart);
            }
        }
        Issued::Sent | Issued::Refused(_) => {}
    }
    LowerRead::Issued(issued)
}

/// While the device is configured, issues one lower read for every parked upper read that no read
/// in flight serves ([`pipeline::unserved_parked_reads`]). Stops when a read unconfigures the
/// device, or when another path has issued the rest. Returns how many reads it tried to issue.
pub fn issue_backlog_reads<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> usize {
    if !state.device_configured() {
        return 0;
    }
    let missing = pipeline::unserved_parked_reads(io);
    let mut tried = 0_usize;
    for _ in 0..missing {
        let issued = issue_lower_read(io, state);
        tried += 1;
        if issued == LowerRead::Issued(Issued::Refused(Refused::NotOwed))
            || !state.device_configured()
        {
            break;
        }
    }
    tried
}

/// `PtpFilterWorkItemCallback` (Input.c:30-37), queued after an empty, failed or other report, and
/// by a mode-switch sender for the requests other callers left meanwhile (`PASSIVE_LEVEL`):
///
/// 1. the mode switch, unless another caller is sending one ([`crate::bluetooth::SwitchStart`]):
///    - to a configured device, if a report other than the multitouch report asked for it. Not in
///      C: when the trackpad restarts (its power switch) while the HID device stays, it comes back
///      in mouse mode, and nothing else would switch it back. A failure is not retried here; the
///      next such report asks again;
///    - to a device that is not configured, if a caller found the claim taken or could not send
///      the switch itself (the source reopened after a cancelled removal). It configures the device
///      as the recovery timer would ([`recovery_timer`]);
/// 2. [`issue_backlog_reads`]. C issued one lower read without checking `DeviceConfigured`, so the
///    work item also sent reads to a stopped or unconfigured device (P3 fix).
///
/// Returns the status of the mode switch, if one was sent.
pub fn recovery_work_item<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> Option<NtStatus> {
    power::switch_mode(io, state, SwitchCaller::WorkItem)
}

/// What became of the report of a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportDelivery {
    /// No upper read was parked (the status of the retrieve). The report is dropped.
    NoParkedRead(NtStatus),
    /// An upper read was completed: with its report (`None`), or with the status of the step that
    /// failed.
    Completed(Option<(DeliveryStep, NtStatus)>),
}

/// What [`lower_read_completed`] did with a lower read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadCompletion {
    /// The read was sent before the last `D0Exit` or before the source closed (usually cancelled by
    /// it): its data is dropped and nothing else happens.
    Stale,
    /// The read belongs to the current epoch and was handled according to its class.
    Handled {
        /// What the read brought.
        class: LowerReadClass,
        /// Its length once the padding of `AmtPtpBthFilter` is undone.
        length: usize,
        /// For a report: what became of it.
        delivery: Option<ReportDelivery>,
    },
}

/// The length and the first byte of what a lower read brought, with the padding of
/// `AmtPtpBthFilter` undone ([`crate::bluetooth::bth`]).
///
/// A successful read of exactly one padded report is decoded: a multitouch report keeps its bytes
/// and gets its real length; a mode-lost marker counts as a one-byte report of the original ID,
/// which the classification treats as another report (the work item sends the mode switch again).
/// Anything else is left as it is (a padded-length packet that does not parse is then malformed).
fn unpadded(status: NtStatus, information: usize, packet: &[u8]) -> (usize, Option<u8>) {
    let first_byte = packet.first().copied();
    if !nt_success(status) || information != PADDED_REPORT_LEN {
        return (information, first_byte);
    }
    match packet.get(..PADDED_REPORT_LEN).and_then(unpad_report) {
        Some(PaddedReport::Multitouch(raw)) => (raw.len(), first_byte),
        Some(PaddedReport::ModeLost(report_id)) => (1, Some(report_id)),
        None => (information, first_byte),
    }
}

/// `PtpFilterInputRequestCompletionCallback` (Input.c:119-253): the completion routine of a lower
/// read.
///
/// The packet is classified and decoded before the lock is taken. Under one hold of the lock the
/// read is unregistered and, for a report of the current epoch, the oldest parked upper read takes
/// it ([`deliver_to_parked_read`]): the contacts are committed only when the report reached the
/// read's buffer, so a per-request buffer failure completes only that request (HF-B9) and never
/// makes the host miss a liftoff. Then, outside the lock: what the class asks for (the work item,
/// the 3 s timer, or failing the device), the upper completion in report order, and the deletion of
/// the lower read and then its memory, on every path (HF-B10).
pub fn lower_read_completed<Io: FilterIo>(
    io: &mut Io,
    state: &DeviceState,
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
    let layout = state.input_layout();
    let (length, first_byte) = unpadded(status, information, packet);
    let class = classify_lower_read(state.vendor_id(), &layout, status, length, first_byte);
    let frame = if let LowerReadClass::Report {
        length: report_length,
    } = class
    {
        Some(decode_raw_packet(&layout, report_length, packet))
    } else {
        None
    };

    let handled = io.with_pipeline(|locked, pipeline| {
        if pipeline.reads.finish(read, ticket) == LowerReadOrigin::Stale {
            return None;
        }
        let action = state.on_read(class);
        let delivered = if let (ReadAction::Deliver(_), Some((fingers, count, button_pressed))) =
            (action, frame.as_ref())
        {
            Some(deliver_to_parked_read(
                locked,
                &mut pipeline.delivery,
                |clock, contacts| -> Result<[u8; PTP_REPORT_LEN], NtStatus> {
                    let scan_time = state.sample_scan_time(clock.query_performance_counter());
                    Ok(finish_tracked_report(
                        fingers.get(..*count).unwrap_or_default(),
                        *button_pressed,
                        scan_time,
                        state.effective_reporting(),
                        contacts,
                    ))
                },
            ))
        } else {
            None
        };
        Some((action, delivered))
    });

    let completion = match handled {
        None => ReadCompletion::Stale,
        Some((action, delivered)) => {
            match action {
                ReadAction::FailDevice => io.fail_device(FailedAction::NoRestart),
                ReadAction::Retry => io.enqueue_recovery_work_item(),
                ReadAction::ArmTimer => io.start_recovery_timer(TRANSPORT_RETRY_DUE_TIME),
                ReadAction::Drop | ReadAction::Deliver(_) => {}
            }
            let delivery = delivered.map(|outcome| match outcome {
                Delivered::NoParkedRead(retrieve_status) => {
                    ReportDelivery::NoParkedRead(retrieve_status)
                }
                Delivered::Queued {
                    completion,
                    failure,
                } => {
                    pipeline::drain_completions(io, completion);
                    ReportDelivery::Completed(failure)
                }
            });
            ReadCompletion::Handled {
                class,
                length,
                delivery,
            }
        }
    };
    io.delete_read(read);
    io.delete_read_memory(memory);
    completion
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::bth::{MOUSE_REPORT_ID, MULTITOUCH_REPORT_ID};

    const OK: NtStatus = 0;
    const CANCELLED: NtStatus = 0xC000_0120_u32 as NtStatus;

    /// A padded report: `raw`, zeros, and the length byte.
    fn padded(raw: &[u8], length: u8) -> [u8; PADDED_REPORT_LEN] {
        let mut report = [0_u8; PADDED_REPORT_LEN];
        report[..raw.len()].copy_from_slice(raw);
        report[PADDED_REPORT_LEN - 1] = length;
        report
    }

    #[test]
    fn a_padded_multitouch_report_gets_its_real_length() {
        let raw = [MULTITOUCH_REPORT_ID, 1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let report = padded(&raw, 13);
        assert_eq!(
            unpadded(OK, PADDED_REPORT_LEN, &report),
            (13, Some(MULTITOUCH_REPORT_ID))
        );
        // The read buffer is longer than the report it was formatted for.
        let mut buffer = [0xEE_u8; 1024];
        buffer[..PADDED_REPORT_LEN].copy_from_slice(&report);
        assert_eq!(
            unpadded(OK, PADDED_REPORT_LEN, &buffer),
            (13, Some(MULTITOUCH_REPORT_ID))
        );
    }

    #[test]
    fn a_mode_lost_marker_is_a_one_byte_report_of_the_original_id() {
        let report = padded(&[MULTITOUCH_REPORT_ID, MOUSE_REPORT_ID], 0);
        assert_eq!(
            unpadded(OK, PADDED_REPORT_LEN, &report),
            (1, Some(MOUSE_REPORT_ID))
        );
    }

    #[test]
    fn anything_else_is_left_as_it_is() {
        let report = padded(&[MULTITOUCH_REPORT_ID, 1, 0, 0], 4);
        // A failed read, and a read of another length.
        assert_eq!(
            unpadded(CANCELLED, PADDED_REPORT_LEN, &report),
            (PADDED_REPORT_LEN, Some(MULTITOUCH_REPORT_ID))
        );
        assert_eq!(unpadded(OK, 4, &report), (4, Some(MULTITOUCH_REPORT_ID)));
        // A length byte past the largest raw report, and a buffer shorter than a padded report.
        let bad_length = padded(&[MULTITOUCH_REPORT_ID], 0xFF);
        assert_eq!(
            unpadded(OK, PADDED_REPORT_LEN, &bad_length),
            (PADDED_REPORT_LEN, Some(MULTITOUCH_REPORT_ID))
        );
        assert_eq!(
            unpadded(OK, PADDED_REPORT_LEN, &report[..8]),
            (PADDED_REPORT_LEN, Some(MULTITOUCH_REPORT_ID))
        );
        assert_eq!(unpadded(OK, 0, &[]), (0, None));
    }
}
