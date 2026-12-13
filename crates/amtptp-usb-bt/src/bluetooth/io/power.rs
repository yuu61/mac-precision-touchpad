//! PnP and power callbacks, the data source's opening and closing, the mode switch and the recovery
//! timer (Device.c:104-443).

use amtptp_core::hid::status::{
    NtStatus, STATUS_CANCELLED, STATUS_IO_TIMEOUT, STATUS_SUCCESS, nt_success,
};
use amtptp_core::io::pipeline;

use super::source::{SourceIo, SourceLinks};
use super::{FilterIo, issue_backlog_reads};
use crate::bluetooth::config::{
    CONFIGURE_RETRY_DUE_TIME, TIMED_OUT_RETRY_DUE_TIME, TIMED_OUT_RETRY_LIMIT,
};
use crate::bluetooth::magic_trackpad::MODE_SWITCH;
use crate::bluetooth::state::{DeviceState, SwitchCaller, SwitchStart, SwitchTicket};

/// Forgets the tracked contacts, under the pipeline lock.
fn reset_contacts<Io: FilterIo>(io: &mut Io) {
    io.with_delivery(|_, delivery| delivery.contacts.reset());
}

/// `PtpFilterPrepareHardware` (Device.c:104-130): clears `DeviceConfigured`, turns both
/// selective-reporting switches on (not in C: the state is not kept across a power reset) and
/// forgets the tracked contacts. Returns `STATUS_SUCCESS`. The reporting clock is kept.
///
/// C also zeroed VID, PID and version here, which only `SelfManagedIoInit` set, so after a PnP stop
/// and restart (resource rebalance) the mode switch failed with `STATUS_NOT_SUPPORTED` forever while
/// the restart reported success (HF-B30). The port's identity is a constant.
pub fn prepare_hardware<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    state.power().forget_configuration();
    state.reporting().reset();
    reset_contacts(io);
    STATUS_SUCCESS
}

/// `PtpFilterDeviceD0Entry` (Device.c:132-147): the device is in D0 (not in C, which did nothing).
/// Only then does the recovery timer work on it.
pub fn d0_entry(state: &DeviceState) -> NtStatus {
    state.power().enter_d0();
    STATUS_SUCCESS
}

/// What [`d0_exit`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D0Exited {
    /// The callback's return value: always `STATUS_SUCCESS`.
    pub status: NtStatus,
    /// Whether the recovery timer was queued.
    pub timer_was_queued: bool,
    /// Lower reads cancelled.
    pub cancelled: usize,
    /// Parked upper reads completed with `STATUS_CANCELLED`.
    pub drained: usize,
}

/// `PtpFilterDeviceD0Exit` (Device.c:149-182):
/// 1. clear `DeviceConfigured` and leave D0 in a new epoch: a recovery timer or work item that runs
///    from now on does nothing, a mode switch that is running cannot mark the device configured,
///    and the read tracker refuses new reads;
/// 2. stop the recovery timer without waiting, and cancel the lower reads in flight in a new epoch,
///    so their completions are dropped (not in C: P3 fix of HF-B14, which left both alive across the
///    power transition; a read that completed after the resume served an upper read with stale
///    data). The tracked contacts are forgotten under the same hold of the lock;
/// 3. complete every parked upper read with `STATUS_CANCELLED`.
pub fn d0_exit<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> D0Exited {
    state.power().leave_d0();
    let timer_was_queued = io.stop_recovery_timer();
    let cancelled = cancel_reads(io);
    let drained = pipeline::drain_parked_reads(io, STATUS_CANCELLED);
    D0Exited {
        status: STATUS_SUCCESS,
        timer_was_queued,
        cancelled,
        drained,
    }
}

/// Forgets the contacts, starts a new epoch and cancels every lower read in flight.
fn cancel_reads<Io: FilterIo>(io: &mut Io) -> usize {
    pipeline::cancel_in_flight_reads(io, |pipeline| {
        pipeline.delivery.contacts.reset();
        pipeline.reads.suspend()
    })
}

/// `PtpFilterSelfManagedIoInit` (Device.c:184-245), run once at the first start.
///
/// The C driver applied the HIDCLASS detour here and read VID, PID and version from the PDO through
/// it. The detour is gone ([`crate::bluetooth::bth`]), and the device's identity is a constant: the
/// Bluetooth Magic Trackpad 2, the only node the INF installs the filter on. The data source (the
/// vendor collection) opens asynchronously, in [`super::source::open_source`], which configures
/// the device.
///
/// If the source is already open, the device is configured as by [`recovery_timer`]. Always returns
/// `STATUS_SUCCESS`.
pub fn self_managed_io_init<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
    STATUS_SUCCESS
}

/// `PtpFilterSelfManagedIoRestart` (Device.c:247-284), run on every return to D0 after the first:
/// - source open: the mode switch ([`recovery_timer`]); on failure the timer is started (2 s, or
///   300 ms from a timeout on) and **SUCCESS** returned (HF-B12); on success the reporting clock restarts, the device is
///   configured and every upper read parked while it was not gets its lower read
///   (`issue_backlog_reads`, not in C). If a mode switch that began before the last `D0Exit` is
///   still running, its sender has the recovery work item configure the device when it is done;
/// - source not open: nothing; [`super::source::open_source`] configures the device later. (C, without the
///   detour, marked the device configured and returned `STATUS_INVALID_STATE_TRANSITION`, HF-B11.)
pub fn self_managed_io_restart<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
    STATUS_SUCCESS
}

/// What follows the end of the source's `Open` phase, once the power word left it: the device is
/// no longer configured and a new epoch has started, so a mode switch that is running cannot mark
/// it configured; the recovery timer stops, and the lower reads in flight are cancelled in a new
/// epoch of the read tracker, so their completions are dropped. Parked upper reads stay parked until
/// the source opens again. Returns how many reads were cancelled.
fn source_left<Io: FilterIo>(io: &mut Io) -> usize {
    let _timer_was_queued = io.stop_recovery_timer();
    cancel_reads(io)
}

/// `EvtIoTargetQueryRemove` of the source's target (the vendor collection is about to be removed,
/// e.g. the Bluetooth device is disabled or updated): the source goes `QueryRemoved` in a new epoch,
/// from any phase, which also ends an opening in progress; then `source_left`, and the target is
/// closed for the query-remove, so the removal can proceed. Returns how many reads were cancelled.
pub fn source_query_remove<Io: FilterIo + SourceIo>(io: &mut Io, state: &DeviceState) -> usize {
    state.power().query_remove_source();
    let cancelled = source_left(io);
    io.close_for_query_remove();
    cancelled
}

/// `EvtIoTargetRemoveCanceled` of the source's target: the target is reopened, and the source goes
/// from `QueryRemoved` to `Open` with a request to configure the device, which the recovery work
/// item answers (the callback must not wait for a request to the target, HF-X1). A reopening that
/// fails leaves the source `Closed`, and its link is opened by name after 1 s. Returns whether the
/// source is open again.
///
/// The removal callbacks of one target do not overlap, and nothing else moves the source out of
/// `QueryRemoved`.
pub fn source_remove_canceled<Io: FilterIo + SourceIo>(io: &mut Io, state: &DeviceState) -> bool {
    let reopened = nt_success(io.reopen());
    if !state.power().end_query_remove(reopened) {
        return false;
    }
    if reopened {
        io.enqueue_recovery_work_item();
        return true;
    }
    if let Some(due_time) = io.with_links(SourceLinks::reopen_failed) {
        io.start_retry_timer(due_time);
    }
    false
}

/// `EvtIoTargetRemoveComplete` of the source's target (after a query-remove or a surprise removal):
/// the source goes `QueryRemoved` in a new epoch, from any phase, which also ends an opening in
/// progress; then `source_left`, the target is closed (the object stays for the next arrival), and
/// only then the source goes `Closed`. Returns how many reads were cancelled.
///
/// The source stays `QueryRemoved` across the close so that no run of the work item opens the
/// target meanwhile: after a query-remove, WDF would let it open (the target's open state is
/// already closed), and the close would then close the target under the run, which would publish
/// it.
pub fn source_remove_complete<Io: FilterIo + SourceIo>(io: &mut Io, state: &DeviceState) -> usize {
    state.power().query_remove_source();
    let cancelled = source_left(io);
    io.close();
    let _closed = state.power().end_query_remove(false);
    cancelled
}

/// `SelfManagedIoCleanup`, after the source's work item and retry timer were stopped: an open source
/// goes `Closed` in a new epoch, then `source_left`, and the target is closed. A source in any other
/// phase is left as it is (closed, or closed for a query-remove whose callbacks are pending). Returns
/// whether the source was open.
pub fn close_source<Io: FilterIo + SourceIo>(io: &mut Io, state: &DeviceState) -> bool {
    if !state.power().close_open_source() {
        return false;
    }
    let _cancelled = source_left(io);
    io.close();
    true
}

/// `PtpFilterRecoveryTimerCallback` (Device.c:424-443), started after a failed mode switch (2 s, or
/// 300 ms from a timeout on: `retry_due_time`) or a failed lower-read create or send, or a malformed
/// packet (3 s). `PASSIVE_LEVEL`.
///
/// It only works on a device in D0 whose source is open (P3 fix: the C callback ran in D3 too, and
/// issued a lower read even when its mode switch had failed, HF-B12):
/// - configured: issue the lower reads the parked upper reads are missing (`issue_backlog_reads`);
/// - otherwise the mode switch, unless another caller is sending one. On failure the timer is
///   started again, unless the device left D0 or the source closed meanwhile. On success the
///   reporting clock restarts and, unless either happened, the device is marked configured and the
///   backlog is issued.
pub fn recovery_timer<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
}

/// Sends the mode switch if `caller` is to ([`crate::bluetooth::PowerState::begin_mode_switch`]), then issues the
/// lower reads the parked upper reads are missing, if the device is configured. Returns the status
/// of the mode switch, if one was sent.
pub(super) fn switch_mode<Io: FilterIo>(
    io: &mut Io,
    state: &DeviceState,
    caller: SwitchCaller,
) -> Option<NtStatus> {
    let status = match state.power().begin_mode_switch(caller) {
        SwitchStart::Send(ticket) => Some(send_claimed_switch(io, state, ticket)),
        SwitchStart::Idle | SwitchStart::Configured | SwitchStart::Busy => None,
    };
    let _tried = issue_backlog_reads(io, state);
    status
}

/// The mode switch of the caller that holds the claim, and what its result asks for: the reporting
/// clock restarts after a configuring switch that succeeded, a failure the device is still waiting
/// on starts the timer ([`retry_due_time`]), and a request another caller left meanwhile queues the
/// work item.
///
/// A configuring switch that succeeded flushes the source's queue before the word says configured
/// (not in C, which did not read the source). No lower read is pending while the device is not
/// configured, so HIDCLASS queued what the trackpad sent meanwhile: up to 32 reports, stale
/// multitouch frames, or mode-lost markers if the trackpad came back in mouse mode. The first reads
/// would return them at once: the frames as old touches, and each marker asking for another
/// switch. A switch to a configured device needs no flush: its reads are pending, and HIDCLASS
/// completes them instead of queueing.
fn send_claimed_switch<Io: FilterIo>(
    io: &mut Io,
    state: &DeviceState,
    ticket: SwitchTicket,
) -> NtStatus {
    let status = configure_multitouch(io);
    let succeeded = nt_success(status);
    if ticket.configures() && succeeded {
        let frequency = io.query_performance_frequency();
        state.set_qpc_frequency(frequency);
        let target = io.source_target();
        let _flushed = io.flush_source_queue(target);
    }
    let finished = state.power().finish_mode_switch(ticket, succeeded);
    if finished.retry {
        let run = state
            .power()
            .note_switch_failure(status == STATUS_IO_TIMEOUT);
        io.start_recovery_timer(retry_due_time(run));
    }
    if finished.rerun {
        io.enqueue_recovery_work_item();
    }
    status
}

/// `PtpFilterConfigureMultiTouch` (Device.c:286-422): the "wellspring" mode switch.
///
/// Sends [`MODE_SWITCH`] to the data source as one synchronous `IOCTL_HID_SET_FEATURE` (C chose the
/// report and the input layout by vendor ID, and built a request with a 32-byte `HID_XFER_PACKET`
/// for the PDO in five framework calls). Returns the status of that request (HF-B13: C took a
/// `TRUE` send for success). The caller holds the mode-switch claim, which is only taken while the
/// source is open; a source that closes meanwhile fails the request.
pub fn configure_multitouch<Io: FilterIo>(io: &mut Io) -> NtStatus {
    let target = io.source_target();
    io.send_mode_switch(target, MODE_SWITCH)
}

/// Due time of the recovery timer after a configuring mode switch that failed while nothing
/// changed, `run` being the length of the run of failures since one timed out, if one is running
/// (not in C, which always waited 2 s).
///
/// From a timeout on, the first [`TIMED_OUT_RETRY_LIMIT`] failures get
/// [`TIMED_OUT_RETRY_DUE_TIME`]. The trackpad left the switch unanswered, and refuses the ones that
/// follow at once (`STATUS_DEVICE_NOT_READY`) until it answers it late; the first switch after
/// that succeeds. A failure without a timeout before it, and the failures past the limit, get
/// [`CONFIGURE_RETRY_DUE_TIME`]: the class driver had another request with the trackpad
/// (`STATUS_DEVICE_BUSY`), the send failed, or the trackpad is switched off.
#[must_use]
pub(crate) const fn retry_due_time(run: Option<u32>) -> i64 {
    match run {
        Some(failures) if failures <= TIMED_OUT_RETRY_LIMIT => TIMED_OUT_RETRY_DUE_TIME,
        Some(_) | None => CONFIGURE_RETRY_DUE_TIME,
    }
}
