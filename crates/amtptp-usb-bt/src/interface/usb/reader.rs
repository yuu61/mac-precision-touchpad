//! The continuous reader's completion (`AmtPtpEvtUsbInterruptPipeReadComplete`, Interrupt.c), and what
//! the driver does with the parked `READ_REPORT`s around the reader's start and stop.
//!
//! The driver crate implements [`ReaderIo`] (and the traits of [`amtptp_core::hid::pipeline`]) with
//! one framework call per method and calls these functions from its callbacks. The host tests
//! implement the same traits with a recording model, so they run what the driver runs.

use amtptp_core::hid::input::PTP_REPORT_LEN;
use amtptp_core::hid::pipeline::{
    self, Clock as _, Delivered, DeliveryStep, UpperReads, deliver_to_parked_read,
};
use amtptp_core::hid::status::{NtStatus, STATUS_CANCELLED, STATUS_UNSUCCESSFUL};

use super::input::{frame_report, is_valid_packet, needs_mode_recovery};
use crate::usb::state::DeviceState;
use crate::usb::wellspring::{ControlTransfer, recover_mode};

/// The framework calls of the reader path that the read pipeline does not already name.
pub trait ReaderIo: UpperReads {
    /// `WdfWorkItemEnqueue` of the mode-recovery work item (a no-op while it is queued).
    fn enqueue_mode_recovery(&mut self);

    /// `WdfWorkItemFlush` of the mode-recovery work item. `PASSIVE_LEVEL`.
    fn flush_mode_recovery(&mut self);
}

/// What [`interrupt_packet`] did with a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    /// The packet is not in the raw format the driver asked the device for (a mouse packet): the
    /// mode-recovery work item was queued, and the contacts forgotten.
    RecoveryQueued,
    /// As above, while a recovery is already queued or running: nothing more to do.
    RecoveryPending,
    /// Wellspring mode is off: the packet is dropped, and the contacts forgotten.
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
pub fn reset_contacts<Io: ReaderIo>(io: &mut Io) {
    io.with_delivery(|_, delivery| delivery.contacts.reset());
}

/// `EvtUsbTargetPipeReadComplete` for the `packet` the reader received (IRQL <= `DISPATCH_LEVEL`).
///
/// 1. A packet in another format while raw mode is requested queues the mode recovery, once.
/// 2. Without wellspring mode, and for a packet that is not a frame, nothing is delivered.
/// 3. Otherwise, under the pipeline lock: the mode is checked again, and only then is the oldest
///    parked `READ_REPORT` taken and given the report ([`deliver_to_parked_read`]). A mode switch
///    that got in between drops the frame and leaves the read parked.
/// 4. The read is completed once the lock is released, in report order.
pub fn interrupt_packet<Io: ReaderIo>(io: &mut Io, state: &DeviceState, packet: &[u8]) -> Packet {
    if needs_mode_recovery(state, packet) {
        if !state.begin_mode_recovery() {
            return Packet::RecoveryPending;
        }
        reset_contacts(io);
        io.enqueue_mode_recovery();
        return Packet::RecoveryQueued;
    }
    if !state.wellspring_mode_on() {
        reset_contacts(io);
        return Packet::ModeOff;
    }
    if !is_valid_packet(state, packet) {
        return Packet::Malformed;
    }
    state.reset_reader_failures();

    let mut summary = (0, 0);
    let delivered = io.with_delivery(|locked, delivery| {
        if !state.wellspring_mode_on() {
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

/// The mode-recovery work item (`PASSIVE_LEVEL`): switches the device back to raw packets
/// ([`recover_mode`]), after which the next packet in another format may queue it again.
pub fn mode_recovery_work_item<T: ControlTransfer>(io: &mut T, state: &DeviceState) {
    recover_mode(state, io);
    state.end_mode_recovery();
}

/// `D0Exit`, once the reader is stopped: waits for a running mode recovery, forgets the contacts
/// and completes every parked `READ_REPORT` with `STATUS_CANCELLED`. Returns how many there were.
pub fn reader_stopped<Io: ReaderIo>(io: &mut Io) -> usize {
    io.flush_mode_recovery();
    reset_contacts(io);
    pipeline::drain_parked_reads(io, STATUS_CANCELLED)
}
