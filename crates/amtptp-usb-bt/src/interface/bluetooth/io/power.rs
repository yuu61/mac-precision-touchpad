//! PnP and power callbacks, the data source's opening and closing, the mode switch and the recovery
//! timer (Device.c:104-443).

use amtptp_core::hid::pipeline;
use amtptp_core::hid::status::{
    NtStatus, STATUS_CANCELLED, STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS, nt_success,
};

use super::{FilterIo, issue_backlog_reads};
use crate::application::bluetooth::DeviceState;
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
    state.set_device_configured(false);
    state.reset_selective_reporting();
    reset_contacts(io);
    STATUS_SUCCESS
}

/// `PtpFilterDeviceD0Entry` (Device.c:132-147): the device is in D0 (not in C, which did nothing).
/// Only then does the recovery timer work on it.
pub fn d0_entry(state: &DeviceState) -> NtStatus {
    state.enter_d0();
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
/// 1. clear `DeviceConfigured` and leave D0: a recovery timer or work item that runs from now on does
///    nothing, one whose mode switch is running cannot mark the device configured, and the read
///    tracker refuses new reads;
/// 2. stop the recovery timer without waiting, and cancel the lower reads in flight in a new epoch,
///    so their completions are dropped (not in C: P3 fix of HF-B14, which left both alive across the
///    power transition; a read that completed after the resume served an upper read with stale
///    data). The tracked contacts are forgotten under the same hold of the lock;
/// 3. complete every parked upper read with `STATUS_CANCELLED`.
pub fn d0_exit<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> D0Exited {
    state.leave_d0();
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
/// If the source is already open: the mode switch ([`configure_multitouch`]); on failure the 2 s
/// timer is started and `DeviceConfigured` stays FALSE; on success the reporting clock restarts, the
/// device is configured, and every upper read parked meanwhile gets its lower read
/// ([`issue_backlog_reads`]). Always returns `STATUS_SUCCESS`.
pub fn self_managed_io_init<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    state.set_ids(HID_VID_APPLE_BT, HID_PID_MAGIC_TRACKPAD_2, 0);
    if state.source_open() {
        configure_and_start(io, state);
    }
    STATUS_SUCCESS
}

/// `PtpFilterSelfManagedIoRestart` (Device.c:247-284), run on every return to D0 after the first:
/// - source open: the mode switch; on failure the 2 s timer is started and **SUCCESS** returned
///   without touching `DeviceConfigured` (HF-B12); on success the reporting clock restarts, the
///   device is configured and every upper read parked while it was not gets its lower read
///   ([`issue_backlog_reads`], not in C);
/// - source not open: nothing; [`source_opened`] configures the device later. (C, without the
///   detour, marked the device configured and returned `STATUS_INVALID_STATE_TRANSITION`, HF-B11.)
pub fn self_managed_io_restart<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> NtStatus {
    if state.source_open() {
        configure_and_start(io, state);
    }
    STATUS_SUCCESS
}

/// The mode switch, then the reads: the common end of init and restart.
fn configure_and_start<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    if !nt_success(configure_multitouch(io, state)) {
        io.start_recovery_timer(CONFIGURE_RETRY_DUE_TIME);
        return;
    }
    reset_contacts(io);
    let frequency = io.query_performance_frequency();
    state.set_qpc_frequency(frequency);
    state.set_device_configured(true);
    let _tried = issue_backlog_reads(io, state);
}

/// The driver opened the data source (the vendor collection): configures the device if it is in D0,
/// as the recovery timer would ([`recovery_timer`]). Out of D0, `SelfManagedIoRestart` configures it
/// on the way back.
pub fn source_opened<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    state.set_source_open(true);
    recovery_timer(io, state);
}

/// The data source is going away (query-remove or removal of the vendor collection): the device is
/// no longer configured, the recovery timer stops, and the lower reads in flight are cancelled in a
/// new epoch, so their completions are dropped. Parked upper reads stay parked until the source
/// opens again. Call before closing the source. Returns how many reads were cancelled.
pub fn source_closed<Io: FilterIo>(io: &mut Io, state: &DeviceState) -> usize {
    state.set_source_open(false);
    state.set_device_configured(false);
    let _timer_was_queued = io.stop_recovery_timer();
    cancel_reads(io)
}

/// `PtpFilterRecoveryTimerCallback` (Device.c:424-443), started after a failed mode switch (2 s) or a
/// failed lower-read create or send, or a malformed packet (3 s). `PASSIVE_LEVEL`.
///
/// It only works on a device in D0 (P3 fix: the C callback ran in D3 too, and issued a lower read
/// even when its mode switch had failed, HF-B12):
/// - configured: issue the lower reads the parked upper reads are missing ([`issue_backlog_reads`]);
/// - source not open: nothing (the device is configured when the source opens);
/// - otherwise the mode switch. On failure the timer is started again while the device is still in
///   D0. On success the reporting clock restarts and, unless the device left D0 meanwhile, it is
///   marked configured and the backlog is issued.
pub fn recovery_timer<Io: FilterIo>(io: &mut Io, state: &DeviceState) {
    let Some(ticket) = state.begin_recovery() else {
        return;
    };
    if state.device_configured() {
        let _tried = issue_backlog_reads(io, state);
        return;
    }
    if !state.source_open() {
        return;
    }
    if !nt_success(configure_multitouch(io, state)) {
        if state.in_d0() {
            io.start_recovery_timer(CONFIGURE_RETRY_DUE_TIME);
        }
        return;
    }
    let frequency = io.query_performance_frequency();
    state.set_qpc_frequency(frequency);
    if state.finish_recovery(ticket) {
        let _tried = issue_backlog_reads(io, state);
    }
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
