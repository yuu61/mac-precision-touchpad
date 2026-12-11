//! PnP/power sequencing: `AmtPtpDeviceUsbKmEvtDevicePrepareHardware` (Device.c:130-272),
//! `SelectInterruptInterface` (Device.c:418-501), `AmtPtpConfigContReaderForInterruptEndPoint`
//! (Interrupt.c:14-87), `AmtPtpEvtDeviceD0Entry` / `AmtPtpEvtDeviceD0Exit` (Device.c:275-416), the
//! continuous reader's `EvtUsbTargetPipeReadersFailed`, the reader watchdog (not in C) and the
//! queue's `EvtIoStop`, plus the reader configuration the glue passes to WDF.
//!
//! The WDF calls are behind [`UsbHardware`] (`PASSIVE_LEVEL`) and [`ReaderIo`] (the reader's
//! calls, IRQL <= `DISPATCH_LEVEL`); `D0Entry` and `D0Exit` take both. The order of the calls,
//! which failures are returned and which are ignored, and every context update live here.

use amtptp_core::hid::status::{
    NtStatus, STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS, is_device_gone, nt_success,
};

use super::reader::{Escalation, ReaderIo, reader_stopped, reset_contacts};
use super::state::{DeviceState, UsbDeviceIds};
use super::wellspring::{ControlTransfer, ModeRetry, set_wellspring_mode};
use crate::usb::config::{config_index_for_pid, reader_transfer_length};

/// `WDF_USB_PIPE_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum UsbPipeType {
    /// `WdfUsbPipeTypeInvalid` (0).
    Invalid = 0,
    /// `WdfUsbPipeTypeControl` (1).
    Control = 1,
    /// `WdfUsbPipeTypeIsochronous` (2).
    Isochronous = 2,
    /// `WdfUsbPipeTypeBulk` (3).
    Bulk = 3,
    /// `WdfUsbPipeTypeInterrupt` (4).
    Interrupt = 4,
}

/// The fields of `WDF_USB_PIPE_INFORMATION` the pipe selection reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbPipeInfo {
    /// `PipeType`.
    pub pipe_type: UsbPipeType,
    /// `EndpointAddress`: bit 7 set for an IN (device-to-host) endpoint.
    pub endpoint_address: u8,
}

impl UsbPipeInfo {
    /// An interrupt IN pipe, the only kind a continuous reader can read from.
    #[must_use]
    pub(crate) const fn is_interrupt_in(self) -> bool {
        matches!(self.pipe_type, UsbPipeType::Interrupt) && self.endpoint_address & 0x80 != 0
    }
}

/// The fields of `WDF_USB_CONTINUOUS_READER_CONFIG` the C sets (via `WDF_USB_CONTINUOUS_READER_CONFIG_INIT`
/// plus `EvtUsbTargetPipeReadersFailed`). The glue adds the callbacks: `EvtUsbTargetPipeReadComplete`
/// (context = the device), and `EvtUsbTargetPipeReadersFailed` calling [`on_readers_failed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContinuousReaderConfig {
    /// `TransferLength`: 526 for TYPE4 (`HEADER_TYPE4 + FSIZE_TYPE4 * MAX_FINGERS`).
    pub transfer_length: usize,
    /// `HeaderLength`: 0.
    pub header_length: usize,
    /// `TrailerLength`: 0.
    pub trailer_length: usize,
    /// `NumPendingReads`: 0 = framework default.
    pub num_pending_reads: u8,
}

/// The WDF USB operations of the PnP/power callbacks (implemented by the glue). `PASSIVE_LEVEL`.
///
/// Pipes are identified by their index in the selected interface (`WdfUsbInterfaceGetConfiguredPipe`
/// index); the glue keeps the matching `WDFUSBPIPE` handles.
pub trait UsbHardware: ControlTransfer + ModeRetry {
    /// `WdfUsbTargetDeviceCreate(Device, WDF_NO_OBJECT_ATTRIBUTES, &UsbDevice)`. Called only while no USB
    /// target exists (`DeviceState::usb_device_created` is false).
    fn create_usb_device(&mut self) -> NtStatus;

    /// `WdfUsbTargetDeviceGetDeviceDescriptor` (cannot fail).
    fn device_descriptor(&mut self) -> UsbDeviceIds;

    /// `WdfUsbTargetDeviceRetrieveInformation`: `Ok(Traits)` or the failure status (which the caller
    /// ignores; the C stores traits 0 and goes on).
    ///
    /// # Errors
    /// Returns the WDF failure status if the USB traits cannot be retrieved.
    fn retrieve_device_traits(&mut self) -> Result<u32, NtStatus>;

    /// `WdfUsbTargetDeviceSelectConfig` with `WDF_USB_DEVICE_SELECT_CONFIG_PARAMS_INIT_SINGLE_INTERFACE`.
    /// Stores `ConfiguredUsbInterface` and returns `NumberConfiguredPipes`, or the failure status.
    ///
    /// # Errors
    /// Returns the WDF failure status if the interface cannot be selected.
    fn select_single_interface(&mut self) -> Result<u8, NtStatus>;

    /// `WdfUsbInterfaceGetConfiguredPipe(UsbInterface, index, &PipeInfo)`: the pipe's `PipeType` and
    /// `EndpointAddress`.
    fn configured_pipe(&mut self, index: u8) -> UsbPipeInfo;

    /// `WdfUsbTargetPipeSetNoMaximumPacketSizeCheck` on pipe `index`.
    fn set_no_maximum_packet_size_check(&mut self, index: u8);

    /// The C assignment `InterruptPipe = pipe` (`Some(index)`, made right after
    /// [`UsbHardware::configured_pipe`] and [`UsbHardware::set_no_maximum_packet_size_check`] of that
    /// pipe), or the reset of `InterruptPipe` to NULL at the start of a selection (`None`, the B20 P2 fix).
    /// The glue keeps its `WDFUSBPIPE` handle in sync with [`DeviceState::interrupt_pipe`] here: the handle
    /// is the one `WdfUsbInterfaceGetConfiguredPipe` returned for `index`. Default: nothing.
    fn interrupt_pipe_selected(&mut self, _index: Option<u8>) {}

    /// `WdfUsbTargetPipeConfigContinuousReader` on pipe `index`. A failure fails `PrepareHardware`.
    fn configure_continuous_reader(
        &mut self,
        index: u8,
        config: &ContinuousReaderConfig,
    ) -> NtStatus;

    /// `WdfIoTargetStart(WdfUsbTargetPipeGetIoTarget(pipe))`.
    fn start_pipe(&mut self, index: u8) -> NtStatus;

    /// `WdfIoTargetStop(WdfUsbTargetPipeGetIoTarget(pipe), WdfIoTargetCancelSentIo)`.
    fn stop_pipe(&mut self, index: u8);

    /// QPC frequency in ticks per second.
    fn query_performance_frequency(&mut self) -> i64;
}

/// `ContinuousReaderConfig` for the device's config row, or `None` for an unknown trackpad type.
/// Uses `num_pending_reads = 1` so interrupt packets arrive in hardware order.
pub(crate) fn continuous_reader_config(state: &DeviceState) -> Option<ContinuousReaderConfig> {
    let transfer_length = reader_transfer_length(state.config().profile.tp_type);
    if transfer_length == 0 {
        return None;
    }
    Some(ContinuousReaderConfig {
        transfer_length,
        header_length: 0,
        trailer_length: 0,
        num_pending_reads: 1,
    })
}

/// `SelectInterruptInterface`: selects the single interface, then walks the configured pipes in order,
/// calling `SetNoMaximumPacketSizeCheck` on **every visited pipe** (it must precede the reader
/// configuration: 526 is not a multiple of any realistic `MaxPacketSize`, spec B28), and takes the first
/// interrupt **IN** pipe (P3 fix: C took the first interrupt pipe whatever its direction, and a continuous
/// reader on an OUT pipe cannot work).
///
/// Returns the select-config failure, `STATUS_INVALID_DEVICE_STATE` if there is no interrupt IN pipe, or
/// success.
///
/// P2 (spec B20): `InterruptPipe` is reset before the selection. The C keeps the previous handle, which
/// the reselection has deleted, so a restart that finds no interrupt pipe would use a freed pipe; here it
/// fails with `STATUS_INVALID_DEVICE_STATE`.
pub(crate) fn select_interrupt_interface<H: UsbHardware + ?Sized>(
    state: &DeviceState,
    hw: &mut H,
) -> NtStatus {
    state.set_interrupt_pipe(None);
    hw.interrupt_pipe_selected(None);
    let pipes = match hw.select_single_interface() {
        Ok(pipes) => pipes,
        Err(status) => return status,
    };
    for index in 0..pipes {
        let pipe = hw.configured_pipe(index);
        hw.set_no_maximum_packet_size_check(index);
        if pipe.is_interrupt_in() {
            state.set_interrupt_pipe(Some(index));
            hw.interrupt_pipe_selected(Some(index));
            break;
        }
    }
    if state.interrupt_pipe().is_none() {
        return STATUS_INVALID_DEVICE_STATE;
    }
    STATUS_SUCCESS
}

/// `AmtPtpConfigContReaderForInterruptEndPoint`: configures the continuous reader on the interrupt pipe
/// and returns its status (P3 fix of spec B9: C always returned `STATUS_SUCCESS`, so a failed
/// configuration left a started device without input). Without a reader configuration or an interrupt
/// pipe (unreachable after [`select_interrupt_interface`] succeeded) it returns
/// `STATUS_INVALID_DEVICE_STATE`.
pub(crate) fn configure_continuous_reader<H: UsbHardware + ?Sized>(
    state: &DeviceState,
    hw: &mut H,
) -> NtStatus {
    match (continuous_reader_config(state), state.interrupt_pipe()) {
        (Some(config), Some(pipe)) => hw.configure_continuous_reader(pipe, &config),
        _ => STATUS_INVALID_DEVICE_STATE,
    }
}

/// `AmtPtpDeviceUsbKmEvtDevicePrepareHardware`.
///
/// 1. create the USB target once (a restart reuses it); failure → return it;
/// 2. read the device descriptor and select the config row by `idProduct` (unknown → fallback row);
/// 3. retrieve the USB traits (failure ignored, traits = 0);
/// 4. `select_interrupt_interface`; failure → return it;
/// 5. `configure_continuous_reader`; failure → return it;
/// 6. `PtpReportButton = PtpReportTouch = TRUE`.
pub fn prepare_hardware<H: UsbHardware + ?Sized>(state: &DeviceState, hw: &mut H) -> NtStatus {
    if !state.usb_device_created() {
        let status = hw.create_usb_device();
        if !nt_success(status) {
            return status;
        }
        state.set_usb_device_created();
    }

    let ids = hw.device_descriptor();
    state.set_usb_device_ids(ids);
    // `DeviceInfo == NULL` → STATUS_INVALID_DEVICE_STATE is unreachable: the lookup never fails.
    state.set_config_index(config_index_for_pid(ids.product_id));

    let traits = hw.retrieve_device_traits().unwrap_or(0);
    state.set_usb_device_traits(traits);

    let status = select_interrupt_interface(state, hw);
    if !nt_success(status) {
        return status;
    }

    let status = configure_continuous_reader(state, hw);
    if !nt_success(status) {
        return status;
    }

    state.reset_reporting();
    status
}

/// `AmtPtpEvtDeviceD0Entry`.
///
/// 1. Forget the tracked contacts, and reset the reader failures and the mode-recovery budget. The
///    device is in D0, and raw frames are requested.
/// 2. Switch the trackpad to raw frames. A failure does not fail `D0Entry` (KM-B11, as in C): the
///    mode is then unknown, and step 4 retries the switch.
/// 3. Cache the QPC frequency (restarting the reporting clock), and start the interrupt pipe's I/O
///    target, which starts the continuous reader. Its failure fails `D0Entry`; no `D0Exit` follows,
///    so the device leaves D0 here.
/// 4. If the switch failed, start the mode-retry timer (KM-X9, not in C). A trackpad that sends
///    nothing would otherwise stay in mouse mode, since only a mouse packet starts a recovery.
pub fn d0_entry<H: UsbHardware + ?Sized, R: ReaderIo>(
    state: &DeviceState,
    hw: &mut H,
    reader: &mut R,
) -> NtStatus {
    reset_contacts(reader);
    state.reset_reader_failures();
    state.reset_mode_recovery();
    let mode_status = hw.serialized(|hw| {
        state.update_mode(|mode| {
            mode.in_d0 = true;
            mode.raw_requested = true;
        });
        set_wellspring_mode(state, hw, true)
    });
    state.set_qpc_frequency(hw.query_performance_frequency());
    let status = match state.interrupt_pipe() {
        Some(pipe) => hw.start_pipe(pipe),
        None => STATUS_INVALID_DEVICE_STATE,
    };
    if !nt_success(status) {
        hw.serialized(|_| state.update_mode(|mode| mode.in_d0 = false));
        return status;
    }
    if !nt_success(mode_status) {
        hw.start_mode_retry_timer();
    }
    status
}

/// What `AmtPtpEvtDeviceD0Exit` did. The callback itself always returns `STATUS_SUCCESS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D0ExitOutcome {
    /// Status of the wellspring-OFF transfer (C returned it from the callback), for the trace.
    pub mode_switch_status: NtStatus,
    /// Parked `READ_REPORT`s completed with `STATUS_CANCELLED`.
    pub drained: usize,
}

/// `AmtPtpEvtDeviceD0Exit`:
/// 1. Stop the interrupt pipe. This cancels the reader's reads and waits for a running
///    `EvtUsbTargetPipeReadersFailed`, and no reader failure starts the watchdog after it.
/// 2. Stop the reader watchdog, and wait for a running callback (not in C, KM-X8). The OFF transfer
///    of step 3 can take up to the synchronous I/O timeout on a trackpad that stopped answering,
///    the very state the watchdog acts on; stopped only after it, the watchdog could fail the
///    device in the middle of its power-down.
/// 3. Leave D0, then switch wellspring mode off, best effort. A failed switch leaves the mode
///    unknown.
/// 4. Wait for a running mode recovery, stop the mode-retry timer, forget the contacts and complete
///    the parked `READ_REPORT`s with `STATUS_CANCELLED` (`reader::reader_stopped`).
///
/// P3 fix of B10: C returned the mode-switch status, so a failed OFF transfer failed the power-down. On
/// a surprise removal (`D3Final`) the trackpad is already gone and the transfer always fails, and a failed
/// `D0Exit` makes the framework treat the power-down as a device failure. The switch is still attempted
/// on every target state (an orderly removal or sleep leaves the trackpad in mouse mode); its status is
/// only reported in [`D0ExitOutcome::mode_switch_status`].
pub fn d0_exit<H: UsbHardware + ?Sized, R: ReaderIo>(
    state: &DeviceState,
    hw: &mut H,
    reader: &mut R,
) -> D0ExitOutcome {
    if let Some(pipe) = state.interrupt_pipe() {
        hw.stop_pipe(pipe);
    }
    reader.stop_reader_watchdog();
    let mode_switch_status = hw.serialized(|hw| {
        state.update_mode(|mode| {
            mode.in_d0 = false;
            mode.raw_requested = false;
        });
        set_wellspring_mode(state, hw, false)
    });
    let drained = reader_stopped(reader);
    D0ExitOutcome {
        mode_switch_status,
        drained,
    }
}

/// Maximum consecutive continuous-reader pipe restarts before escalating to `WdfDeviceSetFailed`.
pub const MAX_READER_RESTARTS: u32 = 3;

/// What [`on_readers_failed`] did; the glue returns `TRUE` from `EvtUsbTargetPipeReadersFailed` for
/// [`ReaderFailureAction::Restart`] only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderFailureAction {
    /// WDF is to reset the pipe and restart the continuous reader; the reader watchdog was started
    /// ([`READER_WATCHDOG_DUE_TIME`], [`reader_watchdog`]).
    Restart,
    /// Nothing more (e.g. cancelled during power-down or device removed).
    Stop,
    /// The device was failed (`WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`,
    /// [`Escalation::ReaderRestarts`]).
    FailDevice,
}

/// Evaluates a continuous-reader failure against the statuses of a device that is gone or going
/// ([`is_device_gone`], the list the SPI read retries use) and the consecutive-restart budget
/// ([`MAX_READER_RESTARTS`]).
pub(crate) fn reader_failure_action(state: &DeviceState, status: NtStatus) -> ReaderFailureAction {
    if is_device_gone(status) {
        return ReaderFailureAction::Stop;
    }
    if state.note_reader_failure() <= MAX_READER_RESTARTS {
        ReaderFailureAction::Restart
    } else {
        ReaderFailureAction::FailDevice
    }
}

/// `EvtUsbTargetPipeReadersFailed` (C restarted the reader whatever the status). A device that is
/// gone or going ([`is_device_gone`], the list the SPI read retries use) is left alone. Otherwise
/// the reader is restarted and the reader watchdog started, until the restarts in a row pass
/// [`MAX_READER_RESTARTS`]; then the device is failed.
pub fn on_readers_failed<R: ReaderIo>(
    reader: &mut R,
    state: &DeviceState,
    status: NtStatus,
    _usbd_status: i32,
) -> ReaderFailureAction {
    let action = reader_failure_action(state, status);
    match action {
        ReaderFailureAction::Restart => reader.start_reader_watchdog(),
        ReaderFailureAction::Stop => {}
        ReaderFailureAction::FailDevice => reader.fail_device(Escalation::ReaderRestarts(status)),
    }
    action
}

/// Due time of the reader watchdog, started with every [`ReaderFailureAction::Restart`]: 2 s,
/// relative, in 100 ns units (not in C).
///
/// A reader failure is also how an unplugged cable first shows itself: on hardware (2026-11-30) the
/// failure came up to 0.56 s before `D0Exit`, with the same statuses (`STATUS_UNSUCCESSFUL`,
/// `USBD_STATUS_XACT_ERROR`). [`d0_exit`] stops the watchdog right after the pipe, before the
/// switch to mouse mode, so it only acts on a device that stayed in D0.
pub const READER_WATCHDOG_DUE_TIME: i64 = -2 * 10_000_000;

/// The reader watchdog, [`READER_WATCHDOG_DUE_TIME`] after a reader restart: whether the device is
/// restarted (`WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`). Not in C.
///
/// It is due while no valid packet has arrived since the failure. On hardware a Magic Trackpad 2
/// whose read failed while it switched from Bluetooth to the cable stayed present, but sent nothing
/// after the pipe reset and the reader restart, until its device node was restarted (KM-X8). An
/// idle trackpad sends nothing either; it is then restarted needlessly, which costs a few
/// milliseconds after a failure that is rare.
#[must_use]
pub fn reader_watchdog_due(state: &DeviceState) -> bool {
    state.reader_failures() > 0
}

/// The reader watchdog's callback, at `DISPATCH_LEVEL`: fails the device
/// ([`Escalation::ReaderStall`]) when [`reader_watchdog_due`]. Returns whether it did.
pub fn reader_watchdog<R: ReaderIo>(reader: &mut R, state: &DeviceState) -> bool {
    if !reader_watchdog_due(state) {
        return false;
    }
    reader.fail_device(Escalation::ReaderStall(state.reader_failures()));
    true
}

/// What `AmtPtpDeviceUsbKmEvtIoStop` does with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoStopAction {
    /// Nothing: no `WdfRequestStopAcknowledge`, no completion (the C only traces). Requests of the
    /// default queue are never driver-owned after the dispatch callback returns, so there is nothing to
    /// stop.
    None,
}

/// `AmtPtpDeviceUsbKmEvtIoStop(Queue, Request, ActionFlags)`: trace only.
#[must_use]
pub const fn io_stop(_action_flags: u32) -> IoStopAction {
    IoStopAction::None
}

#[cfg(test)]
mod tests;
