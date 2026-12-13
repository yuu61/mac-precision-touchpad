//! The HID IOCTL handlers (C: Hid.c). All of them run at IRQL <= `DISPATCH_LEVEL` from the internal-IOCTL
//! dispatcher, so none is pageable (the C `PAGED_CODE()` and `_IRQL_requires_(PASSIVE_LEVEL)` annotations
//! were wrong: SPI-B22, SPI-B25).
//!
//! The handlers that return a status leave the completion to the dispatcher, as in C; the Information
//! value they set (or not) is what the request completes with.

use core::ptr::copy_nonoverlapping;

use amtptp_core::hid::hidport::HID_DEVICE_ATTRIBUTES_LEN;
use amtptp_core::spi::descriptors::{
    DEVICE_ATTRIBUTES_INFORMATION, device_attributes, hid_descriptor_for, report_descriptor_for,
};
use amtptp_core::spi::feature::get_feature;
use amtptp_core::spi::io::set_feature;
use tracelogging as tlg;
use wdf_support::hid::{self as wdf_hid, XferPacket};
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS};
use wdf_support::request::Request;
use wdk_sys::{NTSTATUS, ULONG_PTR};

use crate::device::DeviceContext;
use crate::io::Io;
use crate::{PROVIDER, keyword};

/// Copies a descriptor to offset 0 of the request's output memory, like the C handlers:
/// `WdfRequestRetrieveOutputMemory` first (failure returns its status, before the descriptor is even
/// chosen), then the descriptor choice, then `WdfMemoryCopyFromBuffer` (a short buffer gives the
/// framework's `STATUS_BUFFER_TOO_SMALL`), then Information = the descriptor length.
fn copy_descriptor(
    request: &Request,
    choose: impl FnOnce() -> Result<&'static [u8], NTSTATUS>,
    what: &[u8],
) -> NTSTATUS {
    // SAFETY: the dispatcher owns the live request for the duration of this handler.
    let memory = match unsafe { wdf_hid::retrieve_output_memory(request.as_raw()) } {
        Ok(memory) => memory,
        Err(status) => {
            trace_hid_failure(b"WdfRequestRetrieveOutputMemory", what, status);
            return status;
        }
    };

    let descriptor = match choose() {
        Ok(descriptor) => descriptor,
        Err(status) => {
            trace_hid_failure(b"DescriptorNotFound", what, status);
            return status;
        }
    };
    // SAFETY: WDF returned the pending request's writable output memory. It cannot overlap the descriptor.
    let status = unsafe { wdf_hid::copy_to_output_memory(memory, descriptor) };
    if !NT_SUCCESS(status) {
        trace_hid_failure(b"WdfMemoryCopyFromBuffer", what, status);
        return status;
    }
    // Lossless: usize and ULONG_PTR are both 64-bit here.
    request.set_information(descriptor.len() as ULONG_PTR);
    STATUS_SUCCESS
}

/// Error trace for the HID handlers.
fn trace_hid_failure(step: &[u8], what: &[u8], status: NTSTATUS) {
    tlg::write_event!(
        PROVIDER,
        "HidRequestFailed",
        level(Error),
        keyword(keyword::DRIVER),
        str8("Request", what),
        str8("Step", step),
        win_ntstatus("Status", &status)
    );
}

/// `AmtPtpGetHidDescriptor` (Hid.c:107-304), `IOCTL_HID_GET_DEVICE_DESCRIPTOR`: the 9-byte HID
/// descriptor `09 21 00 01 00 01 22 f0 01` (C: `f5 01`), Information 9; a PID outside the family
/// switch gives `STATUS_NOT_FOUND` (unreachable after a successful `PrepareHardware`).
pub(crate) fn get_hid_descriptor(context: &DeviceContext, request: &Request) -> NTSTATUS {
    copy_descriptor(
        request,
        || hid_descriptor_for(&context.config.load()),
        b"GetHidDescriptor",
    )
}

/// `AmtPtpGetReportDescriptor` (Hid.c:364-531), `IOCTL_HID_GET_REPORT_DESCRIPTOR`: the family's Touch
/// Pad or Touch Screen report descriptor (by `ReportType`), Information `REPORT_DESCRIPTOR_LEN` (496;
/// C: 501); an unknown PID or report type gives `STATUS_NOT_FOUND`.
pub(crate) fn get_report_descriptor(context: &DeviceContext, request: &Request) -> NTSTATUS {
    copy_descriptor(
        request,
        || report_descriptor_for(&context.config.load()),
        b"GetReportDescriptor",
    )
}

/// `AmtPtpGetDeviceAttribs` (Hid.c:306-362), `IOCTL_HID_GET_DEVICE_ATTRIBUTES`.
///
/// Writes the full 32-byte structure and sets Information to 32.
pub(crate) fn get_device_attribs(context: &DeviceContext, request: &Request) -> NTSTATUS {
    // SAFETY: the dispatcher owns this request until the handler returns.
    let (buffer, _) = match unsafe {
        wdf_hid::retrieve_output_buffer(request.as_raw(), HID_DEVICE_ATTRIBUTES_LEN)
    } {
        Ok(output) => output,
        Err(status) => {
            trace_hid_failure(
                b"WdfRequestRetrieveOutputBuffer",
                b"GetDeviceAttribs",
                status,
            );
            return status;
        }
    };
    if buffer.is_null() {
        // Unreachable: a successful retrieval returns a buffer of at least 32 bytes.
        return STATUS_INVALID_DEVICE_REQUEST;
    }

    let attributes = device_attributes(&context.config.load()).to_bytes();
    // SAFETY: WDF returned at least 32 writable bytes, disjoint from this local array.
    unsafe { copy_nonoverlapping(attributes.as_ptr(), buffer, attributes.len()) };
    // Lossless: 32.
    request.set_information(DEVICE_ATTRIBUTES_INFORMATION as ULONG_PTR);
    STATUS_SUCCESS
}

/// `AmtPtpGetStrings` (Hid.c:533-579), `IOCTL_HID_GET_STRING`: passed down unchanged
/// (`WdfRequestFormatRequestUsingCurrentType` + send-and-forget to the local I/O target), so the strings
/// are Apple's. If the send fails, the request is completed with `WdfRequestGetStatus`.
pub(crate) fn get_strings(context: &DeviceContext, request: Request) {
    // SAFETY: `spi_trackpad_io_target` is the device's local I/O target, valid
    // for the device's lifetime.
    if let Err(rejected) = unsafe { request.send_and_forget(context.spi_trackpad_io_target.get()) }
    {
        tlg::write_event!(
            PROVIDER,
            "GetStringForwardFailed",
            level(Error),
            keyword(keyword::QUEUE),
            win_ntstatus("Status", &rejected.status)
        );
        rejected.complete();
    }
}

/// Reads the request's `HID_XFER_PACKET` after the C checks (Hid.c:604-618, 749-763): the IOCTL buffer
/// length (`OutputBufferLength` for GET, `InputBufferLength` for SET) must be at least 16, then
/// `Irp->UserBuffer` must not be NULL ([`XferPacket::read`]).
///
/// hidclass puts the address of a kernel `HID_XFER_PACKET` in `Irp->UserBuffer` (HID minidriver
/// contract); that address is trusted exactly as the C driver trusts it.
fn read_xfer_packet(request: &Request) -> Result<XferPacket<'_>, NTSTATUS> {
    // SAFETY: the dispatcher owns this HIDCLASS feature request and completes it after the packet's
    // last use (the packet borrows `request`).
    unsafe { XferPacket::read(request.as_raw()) }
}

/// `AmtPtpReportFeatures` (Hid.c:581-725), `IOCTL_HID_GET_FEATURE`.
///
/// Report 7 (device caps) writes `07 05 00`. Report 8 (HQA) writes its ID and 256-byte blob. The
/// respective minimum buffer lengths are 3 and 257, with `STATUS_INVALID_BUFFER_SIZE` for short buffers.
/// Any other report ID: `STATUS_NOT_SUPPORTED`. Information is the bytes written (3 or 257) on
/// success and stays 0 otherwise (SPI-B4: C never set it).
pub(crate) fn report_features(request: &Request) -> NTSTATUS {
    let mut packet = match read_xfer_packet(request) {
        Ok(packet) => packet,
        Err(status) => return status,
    };
    let mut reply = get_feature(packet.get_packet());
    if NT_SUCCESS(reply.status) {
        if packet.write_report(reply.write) {
            request.set_information(reply.write.len() as ULONG_PTR);
        } else {
            // Not reachable: the rule replies only for a report buffer that is there and holds the
            // report.
            reply.status = STATUS_INVALID_DEVICE_REQUEST;
        }
    }
    if !NT_SUCCESS(reply.status) {
        tlg::write_event!(
            PROVIDER,
            "GetFeatureFailed",
            level(Warning),
            keyword(keyword::DRIVER),
            u8("ReportId", &packet.report_id()),
            u32("ReportBufferLen", &packet.report_buffer_len()),
            win_ntstatus("Status", &reply.status)
        );
    }
    reply.status
}

/// `AmtPtpSetFeatures` (Hid.c:727-861), `IOCTL_HID_SET_FEATURE`.
///
/// Report 4 (input mode) and 6 (function switch) are accepted and update the PTP flags; the input report
/// honours the selective-reporting switches of report 6 (byte 1: Surface bit 0, Button bit 1). Any other
/// report ID: `STATUS_NOT_SUPPORTED`. `reportBufferLen` is not validated (SPI-B4). C read byte 2 of the
/// 2-byte report 6 (out of bounds) and never used the flags; the port reads only the first
/// `min(reportBufferLen, 2)` bytes ([`XferPacket::set_packet`]). Information stays 0.
pub(crate) fn set_features(context: &DeviceContext, request: &Request) -> NTSTATUS {
    let packet = match read_xfer_packet(request) {
        Ok(packet) => packet.set_packet(),
        Err(status) => return status,
    };
    // SAFETY: the context of the live device this request is for; IRQL <= DISPATCH_LEVEL.
    let mut io = unsafe { Io::new(context) };
    let status = set_feature(&mut io, &context.runtime, &packet);
    tlg::write_event!(
        PROVIDER,
        "SetFeature",
        level(Verbose),
        keyword(keyword::DRIVER),
        u8("ReportId", &packet.report_id),
        u32("ReportBufferLen", &packet.report_buffer_len),
        win_ntstatus("Status", &status)
    );
    status
}
