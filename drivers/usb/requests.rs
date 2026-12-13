//! The framework calls of the internal-IOCTL dispatchers (`amtptp_usb_bt::usb::dispatch`) for
//! [`ReaderCalls`], and the trace of what they did.
//!
//! The calls on the request itself are `wdf_support::requests::Requests`'s; the driver adds the
//! passive-level queue, the USB strings and its trace.

use core::ptr;

use amtptp_core::hid::common::{REPORTID_FUNCSWITCH, REPORTID_REPORTMODE};
use amtptp_core::hid::feature::{
    GetFeaturePacket, INPUT_MODE_OFFSET, SetFeaturePacket, switches_from_report,
};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::io::requests::{Answer, HidRequests, RequestOutput};
use amtptp_usb_bt::usb::dispatch::{USB_STRING_UNITS, UsbRequests};
use amtptp_usb_bt::usb::hid::UsbStringIndexes;
use tracelogging as tlg;
use wdf_support::init::{request_parameters_init, sync_send_options};
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS};
use wdf_support::pipeline::{MemoryHandle, RequestHandle};
use wdf_support::request::Request;
use wdk_sys::{NTSTATUS, USB_DEVICE_DESCRIPTOR, call_unsafe_wdf_function_binding};

use crate::PROVIDER;
use crate::interrupt::ReaderCalls;
use crate::trace::KW_QUEUE;

impl RequestOutput for ReaderCalls<'_> {
    type Request = RequestHandle;
    type Memory = MemoryHandle;

    fn retrieve_output_memory(&mut self, request: RequestHandle) -> Result<MemoryHandle, NTSTATUS> {
        self.requests.retrieve_output_memory(request)
    }

    fn copy_to_memory(&mut self, memory: MemoryHandle, bytes: &[u8]) -> NTSTATUS {
        self.requests.copy_to_memory(memory, bytes)
    }

    fn set_information(&mut self, request: RequestHandle, information: usize) {
        self.requests.set_information(request, information);
    }
}

impl HidRequests for ReaderCalls<'_> {
    fn retrieve_output_buffer(
        &mut self,
        request: RequestHandle,
        minimum_length: usize,
    ) -> Result<&mut [u8], NTSTATUS> {
        self.requests
            .retrieve_output_buffer(request, minimum_length)
    }

    fn get_feature_packet(&mut self, request: RequestHandle) -> Option<GetFeaturePacket> {
        let packet = self.requests.get_feature_packet(request)?;
        let length = packet.report_buffer_len as usize;
        tlg::write_event!(
            PROVIDER,
            "GetFeature",
            level(Verbose),
            keyword(KW_QUEUE),
            u8_hex("ReportId", &packet.report_id),
            usize("ReportBufferLen", &length)
        );
        Some(packet)
    }

    fn write_feature_report(&mut self, request: RequestHandle, report: &[u8]) -> bool {
        self.requests.write_feature_report(request, report)
    }

    fn set_feature_packet(&mut self, request: RequestHandle) -> Option<SetFeaturePacket> {
        let packet = self.requests.set_feature_packet(request)?;
        trace_set_feature(packet);
        Some(packet)
    }
}

impl UsbRequests for ReaderCalls<'_> {
    fn forward_to_passive_queue(&mut self, request: RequestHandle) -> NTSTATUS {
        let queue = self.context.passive_queue();
        if queue.is_null() {
            // Unreachable: a device without its passive-level queue fails `AddDevice`.
            return STATUS_INVALID_DEVICE_STATE;
        }
        // SAFETY: the dispatcher hands over the request of its callback, which the driver owns;
        // the guard is given up below whatever the outcome, so the dispatcher keeps it on failure.
        let request = unsafe { Request::from_raw(request.get(), STATUS_INVALID_DEVICE_STATE) };
        // SAFETY: the passive-level queue belongs to the request's device.
        match unsafe { request.forward_to_io_queue(queue) } {
            Ok(()) => STATUS_SUCCESS,
            Err(rejected) => {
                tlg::write_event!(
                    PROVIDER,
                    "WdfRequestForwardToIoQueueFailed",
                    level(Error),
                    keyword(KW_QUEUE),
                    win_ntstatus("Status", &rejected.status)
                );
                let _owned = rejected.request.into_raw();
                rejected.status
            }
        }
    }

    fn string_request(&mut self, request: RequestHandle) -> usize {
        let mut params = request_parameters_init();
        // SAFETY: live owned request; initialized parameters structure.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestGetParameters,
                request.get(),
                &raw mut params
            );
        }
        // SAFETY: an internal device-control request: KMDF fills `DeviceIoControl`, whose
        // Type3InputBuffer carries the string ID and the language ID (HIDCLASS encodes them).
        unsafe { params.Parameters.DeviceIoControl.Type3InputBuffer }.addr()
    }

    fn string_indexes(&mut self) -> Option<UsbStringIndexes> {
        let device = self.context.usb_device();
        if device.is_null() {
            return None;
        }
        let mut descriptor = USB_DEVICE_DESCRIPTOR::default();
        // SAFETY: `device` is the live USB target and `descriptor` is writable.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfUsbTargetDeviceGetDeviceDescriptor,
                device,
                &raw mut descriptor
            );
        }
        Some(UsbStringIndexes {
            manufacturer: descriptor.iManufacturer,
            product: descriptor.iProduct,
            serial_number: descriptor.iSerialNumber,
        })
    }

    fn query_string(
        &mut self,
        index: u8,
        language: u16,
        units: &mut [u16; USB_STRING_UNITS],
    ) -> Result<u16, NTSTATUS> {
        // The units it may write, the last left for a NUL.
        let mut length = (USB_STRING_UNITS - 1) as u16;
        let mut options = sync_send_options(0);
        // SAFETY: the passive-level queue's callback, after `string_indexes` found the live USB
        // target; the buffers are borrowed for the synchronous call.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfUsbTargetDeviceQueryString,
                self.context.usb_device(),
                ptr::null_mut(),
                &raw mut options,
                units.as_mut_ptr(),
                &raw mut length,
                index,
                language
            )
        };
        if NT_SUCCESS(status) {
            Ok(length)
        } else {
            Err(status)
        }
    }
}

/// The `SET_FEATURE` packet the shared handler read: its report, and what it asks for.
fn trace_set_feature(packet: SetFeaturePacket) {
    let length = packet.report_buffer_len as usize;
    tlg::write_event!(
        PROVIDER,
        "SetFeature",
        level(Informational),
        keyword(KW_QUEUE),
        u8_hex("ReportId", &packet.report_id),
        usize("ReportBufferLen", &length)
    );
    if packet.report_id == REPORTID_REPORTMODE {
        // The raw byte, 0 when the report is too short (the core then fails the request).
        let mode = packet.bytes().get(INPUT_MODE_OFFSET).copied().unwrap_or(0);
        tlg::write_event!(
            PROVIDER,
            "SetInputMode",
            level(Informational),
            keyword(KW_QUEUE),
            u8("InputMode", &mode)
        );
    }
    if packet.report_id == REPORTID_FUNCSWITCH
        && let Some(switches) = switches_from_report(packet.bytes())
    {
        // The core applies these switches to the input gates.
        tlg::write_event!(
            PROVIDER,
            "SelectiveReporting",
            level(Informational),
            keyword(KW_QUEUE),
            bool8("ButtonReport", &switches.button),
            bool8("SurfaceReport", &switches.surface)
        );
    }
}

/// Traces a request a shared handler failed, as the C-era dispatcher did: `InternalIoctlFailed`
/// with the handler's name.
pub(crate) fn trace_answer(ioctl: InternalIoctl, answer: Answer) {
    let handler: &str = match ioctl {
        InternalIoctl::GetDeviceDescriptor => "GetHidDescriptor",
        InternalIoctl::GetDeviceAttributes => "GetDeviceAttributes",
        InternalIoctl::GetReportDescriptor => "GetReportDescriptor",
        InternalIoctl::GetFeature => "GetFeature",
        InternalIoctl::SetFeature => "SetFeature",
        InternalIoctl::GetString | InternalIoctl::ReadReport | InternalIoctl::NotSupported => {
            return;
        }
    };
    trace_failure(handler, answer.status());
}

/// Traces a failed synchronous IOCTL completion.
pub(crate) fn trace_failure(handler: &str, status: NTSTATUS) {
    if !NT_SUCCESS(status) {
        tlg::write_event!(
            PROVIDER,
            "InternalIoctlFailed",
            level(Warning),
            keyword(KW_QUEUE),
            str8("Handler", handler),
            win_ntstatus("Status", &status)
        );
    }
}
