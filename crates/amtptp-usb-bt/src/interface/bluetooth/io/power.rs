//! PnP and power callbacks, the data source's opening and closing, the mode switch and the recovery
//! timer (Device.c:104-443).

use amtptp_core::hid::pipeline;
use amtptp_core::hid::status::{
    NtStatus, STATUS_CANCELLED, STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS, nt_success,
};

use super::{FilterIo, issue_backlog_reads};
use crate::application::bluetooth::{DeviceState, SwitchCaller, SwitchStart, SwitchTicket};
use crate::bluetooth::config::CONFIGURE_RETRY_DUE_TIME;
use crate::infrastructure::magic_trackpad::{HID_PID_MAGIC_TRACKPAD_2, HID_VID_APPLE_BT};

/// Forgets the tracked contacts, under the pipeline lock.
fn reset_contacts<Io: FilterIo>(io: &mut Io) {
    io.with_delivery(|_, delivery| delivery.contacts.reset());
}

/// `PtpFilterPrepareHardware` (Device.c:104-130): clears `DeviceConfigured`, turns both
/// selective-reporting switches on (not in C: the state is not kept across a power reset) and
/// forgets the tracked contacts. Returns `STATUS_SUCCESS`.
///
/// VID, PID and version are kept (P3 fix of HF-B30). They identify the lower device, which a PnP stop
/// and restart (resource rebalance: `D0Exit`, `PrepareHardware`, `D0Entry`, `SelfManagedIoRestart`)
/// does not change, and only `SelfManagedIoInit` sets them. The C driver zeroed them here, so after a
/// rebalance the mode switch failed with `STATUS_NOT_SUPPORTED` forever while the restart reported
/// success. Transport parameters and the reporting clock are kept too.
pub fn prepare_hardware<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    state.power().forget_configuration();
    state.reset_selective_reporting();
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
/// it. The detour is gone ([`crate::bluetooth::bth`]): the device's identity is static, the
/// Bluetooth Magic Trackpad 2 (the only node the INF installs the filter on), and is set before the
/// upper HIDCLASS asks for the descriptors. The data source (the vendor collection) opens
/// asynchronously; the driver reports it with [`source_opened`], which configures the device.
///
/// If the source is already open, the device is configured as by [`recovery_timer`]. Always returns
/// `STATUS_SUCCESS`.
pub fn self_managed_io_init<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    state.set_ids(HID_VID_APPLE_BT, HID_PID_MAGIC_TRACKPAD_2, 0);
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
    STATUS_SUCCESS
}

/// `PtpFilterSelfManagedIoRestart` (Device.c:247-284), run on every return to D0 after the first:
/// - source open: the mode switch ([`recovery_timer`]); on failure the 2 s timer is started and
///   **SUCCESS** returned (HF-B12); on success the reporting clock restarts, the device is
///   configured and every upper read parked while it was not gets its lower read
///   ([`issue_backlog_reads`], not in C). If a mode switch that began before the last `D0Exit` is
///   still running, its sender has the recovery work item configure the device when it is done;
/// - source not open: nothing; [`source_opened`] configures the device later. (C, without the
///   detour, marked the device configured and returned `STATUS_INVALID_STATE_TRANSITION`, HF-B11.)
pub fn self_managed_io_restart<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
    STATUS_SUCCESS
}

/// The driver opened the data source (the vendor collection), from the source's work item:
/// configures the device if it is in D0, as the recovery timer would ([`recovery_timer`]). Out of
/// D0, `SelfManagedIoRestart` configures it on the way back.
pub fn source_opened<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    state.power().open_source();
    let _switched = switch_mode(io, state, SwitchCaller::Configure);
}

/// The data source opened again after a cancelled removal, in the removal callback of the source's
/// target: records it and leaves the mode switch to the recovery work item, because the callback
/// must not wait for a request to the target (audit R7).
pub fn source_reopened<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    state.power().open_source();
    state.power().request_configuration();
    io.enqueue_recovery_work_item();
}

/// The data source is going away (query-remove or removal of the vendor collection): the device is
/// no longer configured and a new epoch starts, so a mode switch that is running cannot mark it
/// configured; the recovery timer stops, and the lower reads in flight are cancelled in a new epoch
/// of the read tracker, so their completions are dropped. Parked upper reads stay parked until the
/// source opens again. Call before closing the source. Returns how many reads were cancelled.
pub fn source_closed<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> usize {
    state.power().close_source();
    let _timer_was_queued = io.stop_recovery_timer();
    cancel_reads(io)
}

/// `PtpFilterRecoveryTimerCallback` (Device.c:424-443), started after a failed mode switch (2 s) or a
/// failed lower-read create or send, or a malformed packet (3 s). `PASSIVE_LEVEL`.
///
/// It only works on a device in D0 whose source is open (P3 fix: the C callback ran in D3 too, and
/// issued a lower read even when its mode switch had failed, HF-B12):
/// - configured: issue the lower reads the parked upper reads are missing ([`issue_backlog_reads`]);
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
/// on starts the 2 s timer, and a request another caller left meanwhile queues the work item.
fn send_claimed_switch<Io: FilterIo>(
    io: &mut Io,
    state: &DeviceState,
    ticket: SwitchTicket,
) -> NtStatus {
    let status = configure_multitouch(io, state);
    let succeeded = nt_success(status);
    if ticket.configures() && succeeded {
        let frequency = io.query_performance_frequency();
        state.set_qpc_frequency(frequency);
    }
    let finished = state.power().finish_mode_switch(ticket, succeeded);
    if finished.retry {
        io.start_recovery_timer(CONFIGURE_RETRY_DUE_TIME);
    }
    if finished.rerun {
        io.enqueue_recovery_work_item();
    }
    status
}

/// `PtpFilterConfigureMultiTouch` (Device.c:286-422): the "wellspring" mode switch.
///
/// Selects the report for the device's transport, applies its input layout and sends the report to
/// the data source as one synchronous `IOCTL_HID_SET_FEATURE` (C built a request with a 32-byte
/// `HID_XFER_PACKET` for the PDO in five framework calls). Returns the status of that request
/// (HF-B13: C took a `TRUE` send for success), the status of the transport selection for a device
/// it does not support, or `STATUS_INVALID_DEVICE_STATE` while the source's target is not
/// published.
pub fn configure_multitouch<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    let report = match state.mode_switch_report() {
        Ok(report) => report,
        Err(status) => return status,
    };
    match io.source_target() {
        Some(target) => io.send_mode_switch(target, report),
        None => STATUS_INVALID_DEVICE_STATE,
    }
}
