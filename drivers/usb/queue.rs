//! Queues and the internal-IOCTL dispatcher (Queue.c, Hid.c).
//!
//! - Default queue: `WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(Parallel)`, `PowerManaged = WdfUseDefault`,
//!   inheriting execution level so `IOCTL_HID_READ_REPORT` and descriptor/feature-read IOCTLs run
//!   directly at up to `DISPATCH_LEVEL` without hopping to a worker thread.
//! - `PassiveQueue`: non-power-managed parallel queue with `WdfExecutionLevelPassive` for
//!   `IOCTL_HID_GET_STRING` and `IOCTL_HID_SET_FEATURE`, which issue synchronous USB control transfers.
//! - `InputQueue`: `WDF_IO_QUEUE_CONFIG_INIT(Manual)`, `PowerManaged = WdfFalse`, drained on `D0Exit`.

use core::ptr;

use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::io::requests::Answer;
use amtptp_usb_bt::usb::dispatch::{
    Dispatched, PassiveDispatched, dispatch_internal_ioctl, dispatch_passive_ioctl,
};
use amtptp_usb_bt::usb::lifecycle::{IoStopAction, io_stop};
use tracelogging as tlg;
use wdf_support::handle::WdfHandle;
use wdf_support::hid as wdf_hid;
use wdf_support::init::{io_queue_config_init, object_attributes_init};
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_STATE};
use wdf_support::request::Request;
use wdk_sys::{
    _WDF_EXECUTION_LEVEL, _WDF_IO_QUEUE_DISPATCH_TYPE, _WDF_TRI_STATE, NTSTATUS, ULONG,
    WDF_NO_OBJECT_ATTRIBUTES, WDFDEVICE, WDFQUEUE, WDFREQUEST, call_unsafe_wdf_function_binding,
};

use crate::PROVIDER;
use crate::context::DeviceContext;
use crate::interrupt::ReaderCalls;
use crate::requests::trace_answer;
use crate::trace::KW_QUEUE;
use crate::usb::UsbIo;

/// Initializes the dispatch-capable default queue, the manual `InputQueue`, and the passive-level
/// control queue. Returns the first failure. `PASSIVE_LEVEL`, `PAGE`.
///
/// # Safety
/// `device` is the live device that owns `context`; `PASSIVE_LEVEL`.
#[unsafe(link_section = "PAGE")]
pub(crate) unsafe fn queue_initialize(device: WDFDEVICE, context: &DeviceContext) -> NTSTATUS {
    wdk::paged_code!();

    let mut config =
        wdf_hid::default_queue_config(Some(evt_io_internal_device_control), Some(evt_io_stop));
    let mut queue: WDFQUEUE = ptr::null_mut();
    // SAFETY: live device; `config` initialized; `WDF_NO_OBJECT_ATTRIBUTES` inherits execution level.
    let status = unsafe {
        wdf_hid::create_queue(
            device,
            &mut config,
            WDF_NO_OBJECT_ATTRIBUTES,
            &raw mut queue,
        )
    };
    if !NT_SUCCESS(status) {
        tlg::write_event!(
            PROVIDER,
            "WdfIoQueueCreateFailed",
            level(Error),
            keyword(KW_QUEUE),
            win_ntstatus("Status", &status)
        );
        return status;
    }

    let mut config = wdf_hid::read_queue_config();
    let mut input_queue: WDFQUEUE = ptr::null_mut();
    // SAFETY: as above.
    let status = unsafe {
        wdf_hid::create_queue(
            device,
            &mut config,
            WDF_NO_OBJECT_ATTRIBUTES,
            &raw mut input_queue,
        )
    };
    context.set_input_queue(input_queue);
    if !NT_SUCCESS(status) {
        tlg::write_event!(
            PROVIDER,
            "InputQueueCreateFailed",
            level(Error),
            keyword(KW_QUEUE),
            win_ntstatus("Status", &status)
        );
        return status;
    }

    let mut passive_config =
        io_queue_config_init(_WDF_IO_QUEUE_DISPATCH_TYPE::WdfIoQueueDispatchParallel);
    passive_config.PowerManaged = _WDF_TRI_STATE::WdfFalse;
    passive_config.EvtIoInternalDeviceControl = Some(evt_io_passive_device_control);
    let mut passive_attrs = object_attributes_init();
    passive_attrs.ExecutionLevel = _WDF_EXECUTION_LEVEL::WdfExecutionLevelPassive;
    let mut passive_queue: WDFQUEUE = ptr::null_mut();
    // SAFETY: live device at `PASSIVE_LEVEL`; initialized config and passive execution attributes.
    let status = unsafe {
        wdf_hid::create_queue(
            device,
            &mut passive_config,
            &raw mut passive_attrs,
            &raw mut passive_queue,
        )
    };
    context.set_passive_queue(passive_queue);
    if !NT_SUCCESS(status) {
        tlg::write_event!(
            PROVIDER,
            "PassiveQueueCreateFailed",
            level(Error),
            keyword(KW_QUEUE),
            win_ntstatus("Status", &status)
        );
    }
    status
}

/// `AmtPtpDeviceUsbKmEvtIoDeviceControl` (Queue.c:105-182), registered as the default queue's
/// `EvtIoInternalDeviceControl`: [`dispatch_internal_ioctl`]. Any IRQL <= `DISPATCH_LEVEL`
/// (`READ_REPORT` can arrive at `DISPATCH_LEVEL`); non-paged.
unsafe extern "C" fn evt_io_internal_device_control(
    queue: WDFQUEUE,
    request: WDFREQUEST,
    output_buffer_length: usize,
    _input_buffer_length: usize,
    io_control_code: ULONG,
) {
    // SAFETY: `queue` is the live default queue of this callback.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfIoQueueGetDevice, queue) };
    // SAFETY: the queue's device is this driver's live device.
    let Some(context) = (unsafe { DeviceContext::of(device) }) else {
        // SAFETY: the framework presented `request` to this callback; the driver owns it.
        unsafe { Request::from_raw(request, STATUS_INVALID_DEVICE_STATE) }
            .complete(STATUS_INVALID_DEVICE_STATE);
        return;
    };
    // SAFETY: `context` belongs to the request's live device; IRQL <= DISPATCH_LEVEL; the request
    // is this callback's, which the dispatcher completes or hands on exactly once.
    let mut io = unsafe { ReaderCalls::new(context) };
    let dispatched = dispatch_internal_ioctl(
        &mut io,
        &context.state,
        WdfHandle::new(request),
        output_buffer_length,
        io_control_code,
    );
    match dispatched {
        Dispatched::Answered(answer) => {
            trace_answer(InternalIoctl::from_code(io_control_code), answer);
        }
        Dispatched::NotSupported => {
            tlg::write_event!(
                PROVIDER,
                "UnsupportedInternalIoctl",
                level(Verbose),
                keyword(KW_QUEUE),
                u32_hex("IoControlCode", &io_control_code)
            );
        }
        Dispatched::Passive(_) | Dispatched::Read(_) => {}
    }
}

/// The passive-level queue's `EvtIoInternalDeviceControl`, for `IOCTL_HID_GET_STRING` and
/// `IOCTL_HID_SET_FEATURE`, which perform synchronous USB control transfers:
/// [`dispatch_passive_ioctl`].
unsafe extern "C" fn evt_io_passive_device_control(
    queue: WDFQUEUE,
    request: WDFREQUEST,
    _output_buffer_length: usize,
    input_buffer_length: usize,
    io_control_code: ULONG,
) {
    // SAFETY: `queue` is the live `PassiveQueue` of this callback.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfIoQueueGetDevice, queue) };
    // SAFETY: `device` is this driver's live device.
    let Some(context) = (unsafe { DeviceContext::of(device) }) else {
        // SAFETY: the framework presented `request` to this callback; the driver owns it.
        unsafe { Request::from_raw(request, STATUS_INVALID_DEVICE_STATE) }
            .complete(STATUS_INVALID_DEVICE_STATE);
        return;
    };
    // SAFETY: as in `evt_io_internal_device_control`.
    let mut io = unsafe { ReaderCalls::new(context) };
    // SAFETY: `device` owns `context`; `PassiveQueue` guarantees `PASSIVE_LEVEL`.
    let mut usb = unsafe { UsbIo::new(device, context) };
    let dispatched = dispatch_passive_ioctl(
        &mut io,
        &mut usb,
        &context.state,
        WdfHandle::new(request),
        input_buffer_length,
        io_control_code,
    );
    if let PassiveDispatched::SetFeature(answer) = dispatched {
        trace_answer(InternalIoctl::SetFeature, Answer::SetFeature(answer));
    }
}

/// `AmtPtpDeviceUsbKmEvtIoStop` (Queue.c:221-280): trace only. No `WdfRequestStopAcknowledge`, no
/// completion: every request of the default queue is completed or forwarded by the dispatcher before it
/// returns (a `SET_FEATURE` in a synchronous transfer completes when the transfer does).
unsafe extern "C" fn evt_io_stop(queue: WDFQUEUE, request: WDFREQUEST, action_flags: ULONG) {
    let IoStopAction::None = io_stop(action_flags);
    let queue = queue as usize;
    let request = request as usize;
    tlg::write_event!(
        PROVIDER,
        "EvtIoStop",
        level(Informational),
        keyword(KW_QUEUE),
        pointer("Queue", &queue),
        pointer("Request", &request),
        u32_hex("ActionFlags", &action_flags)
    );
}
