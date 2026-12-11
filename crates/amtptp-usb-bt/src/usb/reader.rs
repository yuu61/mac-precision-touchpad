//! The continuous reader's completion (`AmtPtpEvtUsbInterruptPipeReadComplete`, Interrupt.c), the
//! timers and work item around it, and what the driver does with the parked `READ_REPORT`s when the
//! reader stops.
//!
//! The driver crate implements [`ReaderIo`] (and the traits of [`amtptp_core::io::pipeline`]) with
//! one framework call per method and calls these functions from its callbacks. The host tests
//! implement the same traits with a recording model, so they run what the driver runs.

use crate::ptp::report::PTP_REPORT_LEN;
use amtptp_core::hid::status::{NtStatus, STATUS_CANCELLED, STATUS_UNSUCCESSFUL};
use amtptp_core::io::pipeline::{
    self, Clock as _, Delivered, DeliveryStep, UpperReads, deliver_to_parked_read,
};

use super::input::{frame_report, is_valid_packet, needs_mode_recovery};
use crate::usb::mode::RecoveryClaim;
use crate::usb::state::DeviceState;
use crate::usb::wellspring::{ControlTransfer, ModeRetry, Recovered, recover_mode};

/// Why the driver fails the device (`WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escalation {
    /// The mode recoveries did not bring raw frames back ([`crate::usb::mode::MAX_MODE_RECOVERIES`]).
    ModeRecovery,
    /// The continuous reader failed more than [`crate::usb::lifecycle::MAX_READER_RESTARTS`] times in
    /// a row; the status of the last failure.
    ReaderRestarts(NtStatus),
    /// The reader watchdog found no valid packet since a reader restart
    /// ([`crate::usb::lifecycle::reader_watchdog`]); the reader failures counted.
    ReaderStall(u32),
}

/// The framework calls of the reader path that the read pipeline does not already name. The
/// methods are callable at IRQL <= `DISPATCH_LEVEL` unless they say otherwise.
pub trait ReaderIo: UpperReads {
    /// `WdfWorkItemEnqueue` of the mode-recovery work item (a no-op while it is queued).
    fn enqueue_mode_recovery(&mut self);

    /// `WdfWorkItemFlush` of the mode-recovery work item. `PASSIVE_LEVEL`.
    fn flush_mode_recovery(&mut self);

    /// `WdfTimerStop(Wait = TRUE)` of the mode-retry timer. `PASSIVE_LEVEL`.
    fn stop_mode_retry_timer(&mut self);

    /// `WdfTimerStart` of the reader watchdog with
    /// [`crate::usb::lifecycle::READER_WATCHDOG_DUE_TIME`] (not in C, KM-X8).
    fn start_reader_watchdog(&mut self);

    /// `WdfTimerStop(Wait = TRUE)` of the reader watchdog. `PASSIVE_LEVEL`, outside the timer's
    /// callback.
    fn stop_reader_watchdog(&mut self);

    /// `WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`, for `reason`.
    fn fail_device(&mut self, reason: Escalation);
}

/// What [`interrupt_packet`] did with a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    /// The packet is not in the raw format the driver asked the device for (a mouse packet): the
    /// mode-recovery work item was queued, and the contacts forgotten.
    RecoveryQueued,
    /// As above, while a recovery is already queued or running: nothing more to do.
    RecoveryPending,
    /// As above, but the recovery budget is spent: the device was failed, and the contacts
    /// forgotten.
    RecoveryExhausted,
    /// The host does not get frames (mouse mode requested, or the trackpad is known to be in mouse
    /// mode): the packet is dropped, and the contacts forgotten.
    ModeOff,
    /// Not a frame of the device's format: dropped.
    Malformed,
    /// No `READ_REPORT` is parked: the frame is dropped. The contacts stay as the host last saw them.
    NoParkedRead,
    /// A parked `READ_REPORT` was completed.
    Delivered {
        /// `ContactCount` of the report.
        contact_count: u8,
        /// `IsButtonClicked` of the report.
        button: u8,
        /// The step that failed and the status the read completed with, or `None` when it got the
        /// report.
        failure: Option<(DeliveryStep, NtStatus)>,
    },
}

/// Forgets the tracked contacts, under the pipeline lock.
pub(crate) fn reset_contacts<Io: ReaderIo>(io: &mut Io) {
    io.with_delivery(|_, delivery| delivery.contacts.reset());
}

/// Claims a mode recovery ([`DeviceState::claim_mode_recovery`]) and acts on the answer: queues
/// the work item, or fails the device once the budget is spent.
fn queue_mode_recovery<Io: ReaderIo>(io: &mut Io, state: &DeviceState) -> RecoveryClaim {
    let claim = state.claim_mode_recovery();
    match claim {
        RecoveryClaim::Queue => io.enqueue_mode_recovery(),
        RecoveryClaim::Exhausted => io.fail_device(Escalation::ModeRecovery),
        RecoveryClaim::Pending => {}
    }
    claim
}

/// `EvtUsbTargetPipeReadComplete` for the `packet` the reader received (IRQL <= `DISPATCH_LEVEL`).
///
/// 1. A packet in another format while raw mode is requested queues the mode recovery, once at a
///    time, and fails the device once the recoveries are spent.
/// 2. While the host gets no frames (`crate::usb::mode::ModeState::delivers_frames`), and for a
///    packet that is not a frame, nothing is delivered.
/// 3. Otherwise the reader failures and the recovery budget are reset, a mode that was unknown is
///    raw (`DeviceState::note_raw_frame`), and under the pipeline lock
///    the mode is checked again; only then is the oldest parked `READ_REPORT` taken and given the
///    report ([`deliver_to_parked_read`]). A mode switch that got in between drops the frame and
///    leaves the read parked.
/// 4. The read is completed once the lock is released, in report order.
pub fn interrupt_packet<Io: ReaderIo>(io: &mut Io, state: &DeviceState, packet: &[u8]) -> Packet {
    if needs_mode_recovery(state, packet) {
        let claim = state.claim_mode_recovery();
        if claim == RecoveryClaim::Pending {
            return Packet::RecoveryPending;
        }
        reset_contacts(io);
        return if claim == RecoveryClaim::Queue {
            io.enqueue_mode_recovery();
            Packet::RecoveryQueued
        } else {
            io.fail_device(Escalation::ModeRecovery);
            Packet::RecoveryExhausted
        };
    }
    if !state.mode().delivers_frames() {
        reset_contacts(io);
        return Packet::ModeOff;
    }
    if !is_valid_packet(state, packet) {
        return Packet::Malformed;
    }
    state.reset_reader_failures();
    state.reset_mode_recoveries();
    state.note_raw_frame();

    let mut summary = (0, 0);
    let delivered = io.with_delivery(|locked, delivery| {
        if !state.mode().delivers_frames() {
            delivery.contacts.reset();
            return None;
        }
        Some(deliver_to_parked_read(
            locked,
            delivery,
            |clock, contacts| -> Result<[u8; PTP_REPORT_LEN], NtStatus> {
                // The packet was validated above, and the format only changes while the reader is
                // stopped, so a report is always made.
                let report = frame_report(state, contacts, packet, || {
                    state.scan_clock.sample(clock.query_performance_counter())
                })
                .ok_or(STATUS_UNSUCCESSFUL)?;
                summary = (report.contact_count, report.is_button_clicked);
                Ok(report.to_bytes())
            },
        ))
    });
    match delivered {
        None => Packet::ModeOff,
        Some(Delivered::NoParkedRead(_)) => Packet::NoParkedRead,
        Some(Delivered::Queued {
            completion,
            failure,
        }) => {
            pipeline::drain_completions(io, completion);
            let (contact_count, button) = summary;
            Packet::Delivered {
                contact_count,
                button,
                failure,
            }
        }
    }
}

/// What [`mode_recovery_work_item`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeRecovery {
    /// What the mode switch did.
    pub recovered: Recovered,
    /// The switch to raw frames failed and is still owed, so the mode-retry timer was started.
    pub retry_started: bool,
}

/// The mode-recovery work item (`PASSIVE_LEVEL`): switches the device back to raw packets
/// ([`recover_mode`]), after which the next packet in another format may queue it again. If the
/// switch failed, the mode-retry timer tries again later ([`mode_retry_timer`]): a trackpad that
/// sends nothing would never queue it.
pub fn mode_recovery_work_item<T: ControlTransfer + ModeRetry>(
    io: &mut T,
    state: &DeviceState,
) -> ModeRecovery {
    let recovered = recover_mode(state, io);
    state.end_mode_recovery();
    let retry_started = matches!(recovered, Recovered::Failed(_)) && state.mode().owes_raw_switch();
    if retry_started {
        io.start_mode_retry_timer();
    }
    ModeRecovery {
        recovered,
        retry_started,
    }
}

/// What [`mode_retry_timer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeRetried {
    /// The switch to raw frames is no longer owed (it succeeded, the host asked for mouse mode, or
    /// the device left D0): nothing.
    NotOwed,
    /// What the claim of a mode recovery led to.
    Claimed(RecoveryClaim),
}

/// The mode-retry timer (not in C), [`crate::usb::mode::MODE_RETRY_DUE_TIME`] after a switch to raw
/// frames failed (`D0Entry` or a recovery). While the switch is still owed, it queues a mode recovery
/// like a mouse packet does, from the same budget.
pub fn mode_retry_timer<Io: ReaderIo>(io: &mut Io, state: &DeviceState) -> ModeRetried {
    if !state.mode().owes_raw_switch() {
        return ModeRetried::NotOwed;
    }
    ModeRetried::Claimed(queue_mode_recovery(io, state))
}

/// The end of `D0Exit` ([`crate::usb::lifecycle::d0_exit`]), once the reader is stopped and the
/// device has left D0: waits for a running mode recovery, stops the mode-retry timer (which that
/// recovery may have started), forgets the contacts and completes every parked `READ_REPORT` with
/// `STATUS_CANCELLED`. Returns how many there were.
pub(crate) fn reader_stopped<Io: ReaderIo>(io: &mut Io) -> usize {
    io.flush_mode_recovery();
    io.stop_mode_retry_timer();
    reset_contacts(io);
    pipeline::drain_parked_reads(io, STATUS_CANCELLED)
}
