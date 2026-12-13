//! `AmtPtpDeviceSpiKmEvtIoInternalDeviceControl` (Queue.c:133-222) and the HID handlers of Hid.c:
//! the internal IOCTLs that mshidkmdf sends down.

use crate::hid::ioctl::InternalIoctl;
use crate::hid::status::{STATUS_NOT_SUPPORTED, STATUS_SUCCESS};
use crate::io::pipeline::UpperReads;
use crate::io::requests::{
    Answer, HidRequests, copy_descriptor, get_device_attributes, get_feature, set_feature,
};
use crate::spi::descriptors::{device_attributes, hid_descriptor_for, report_descriptor_for};
use crate::spi::device::DeviceConfig;
use crate::spi::runtime::DeviceRuntime;

use super::{ReadReport, SpiIo, read_report};

/// What [`dispatch_internal_ioctl`] did with a request, for the driver's trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatched {
    /// Answered by a handler of [`crate::io::requests`] and completed with its status.
    Answered(Answer),
    /// `IOCTL_HID_GET_STRING`, passed down ([`SpiIo::forward_to_lower`]).
    Forwarded,
    /// `IOCTL_HID_READ_REPORT` ([`read_report`]).
    Read(ReadReport),
    /// Another code, completed with `STATUS_NOT_SUPPORTED` and not passed down (SPI-B16).
    NotSupported,
}

/// Handles one internal IOCTL. The request is completed or handed on exactly once. The handlers
/// that answer it complete it with their status and the `Information` they set (only a success
/// sets it); `output_buffer_length` and `input_buffer_length` are the callback's arguments, which
/// the C handlers read with `WdfRequestGetParameters`. `config` is what `PrepareHardware` stored.
///
/// - `GET_DEVICE_DESCRIPTOR` (`AmtPtpGetHidDescriptor`, Hid.c:107-304): the 9-byte HID
///   descriptor `09 21 00 01 00 01 22 f0 01` (C: `f5 01`), `Information` 9; a PID outside the
///   family switch gives `STATUS_NOT_FOUND` (unreachable after a successful `PrepareHardware`).
/// - `GET_REPORT_DESCRIPTOR` (`AmtPtpGetReportDescriptor`, Hid.c:364-531): the family's Touch Pad
///   or Touch Screen report descriptor (by `ReportType`), `Information` 496 (C: 501); an unknown
///   PID or report type gives `STATUS_NOT_FOUND`.
/// - `GET_DEVICE_ATTRIBUTES` (`AmtPtpGetDeviceAttribs`, Hid.c:306-362): the 32-byte structure,
///   `Information` 32.
/// - `GET_STRING` (`AmtPtpGetStrings`, Hid.c:533-579): passed down unchanged, so the strings are
///   Apple's.
/// - `READ_REPORT`: [`read_report`].
/// - `GET_FEATURE` (`AmtPtpReportFeatures`, Hid.c:581-725): report 7 (device caps) writes
///   `07 05 00`, report 8 (HQA) its ID and the 256-byte blob, and `Information` is that length
///   (SPI-B4: C left it 0); a shorter `reportBufferLen` gives `STATUS_INVALID_BUFFER_SIZE` and
///   another ID `STATUS_NOT_SUPPORTED` ([`crate::hid::feature::get_feature`]).
/// - `SET_FEATURE` (`AmtPtpSetFeatures`, Hid.c:727-861): reports 4 (input mode) and 6 (function
///   switch) update the PTP flags of `runtime`; another ID gives `STATUS_NOT_SUPPORTED`. Report 6
///   is read from byte 1 with Surface = bit 0 and Button = bit 1, and a report without byte 1
///   changes nothing (P3 fix of SPI-B2: C read byte 2, past the 2-byte report). Once the packet
///   is read, the contacts the host last saw are forgotten while surface reports are off, as the
///   host is sent none then.
///
/// Both feature requests check the IOCTL buffer length, then `UserBuffer`, and a NULL
/// `reportBuffer` follows the one rule of [`crate::hid::feature`] (SPI-X1).
pub fn dispatch_internal_ioctl<Io>(
    io: &mut Io,
    runtime: &DeviceRuntime,
    config: &DeviceConfig,
    request: <Io as UpperReads>::Upper,
    output_buffer_length: usize,
    input_buffer_length: usize,
    io_control_code: u32,
) -> Dispatched
where
    Io: SpiIo + HidRequests<Request = <Io as UpperReads>::Upper>,
{
    let answer = match InternalIoctl::from_code(io_control_code) {
        InternalIoctl::GetDeviceDescriptor => {
            Answer::Output(copy_descriptor(io, request, || hid_descriptor_for(config)))
        }
        InternalIoctl::GetReportDescriptor => Answer::Output(copy_descriptor(io, request, || {
            report_descriptor_for(config)
        })),
        InternalIoctl::GetDeviceAttributes => Answer::Output(get_device_attributes(
            io,
            request,
            device_attributes(config),
        )),
        InternalIoctl::GetString => {
            io.forward_to_lower(request);
            return Dispatched::Forwarded;
        }
        InternalIoctl::ReadReport => return Dispatched::Read(read_report(io, request)),
        InternalIoctl::GetFeature => {
            Answer::GetFeature(get_feature(io, request, output_buffer_length))
        }
        InternalIoctl::SetFeature => {
            let answer = set_feature(io, request, input_buffer_length, |_, change| {
                runtime.reporting().apply(change);
                STATUS_SUCCESS
            });
            if answer.packet.is_some() && !runtime.reporting().effective().surface {
                io.with_pipeline(|_, pipeline| pipeline.delivery.contacts.reset());
            }
            Answer::SetFeature(answer)
        }
        InternalIoctl::NotSupported => {
            io.complete_upper(request, STATUS_NOT_SUPPORTED);
            return Dispatched::NotSupported;
        }
    };
    io.complete_upper(request, answer.status());
    Dispatched::Answered(answer)
}
