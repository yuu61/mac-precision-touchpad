//! The framework calls of the HID requests the driver answers itself (C: Hid.c), and their trace.
//! [`amtptp_core::spi::io::dispatch_internal_ioctl`] decides what happens; all of it runs at IRQL
//! <= `DISPATCH_LEVEL` from the internal-IOCTL dispatcher, so nothing here is pageable (the C
//! `PAGED_CODE()` and `_IRQL_requires_(PASSIVE_LEVEL)` annotations were wrong: SPI-B22, SPI-B25).

use amtptp_core::hid::feature::{GetFeaturePacket, SetFeaturePacket};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::io::requests::{Answer, HidRequests, RequestOutput};
use tracelogging as tlg;
use wdf_support::ntstatus::NT_SUCCESS;
use wdf_support::pipeline::{MemoryHandle, RequestHandle};
use wdf_support::request::Request;
use wdk_sys::NTSTATUS;

use crate::device::DeviceContext;
use crate::io::Io;
use crate::{PROVIDER, keyword};

impl RequestOutput for Io<'_> {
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

impl HidRequests for Io<'_> {
    fn retrieve_output_buffer(
        &mut self,
        request: RequestHandle,
        minimum_length: usize,
    ) -> Result<&mut [u8], NTSTATUS> {
        self.requests
            .retrieve_output_buffer(request, minimum_length)
    }

    fn get_feature_packet(&mut self, request: RequestHandle) -> Option<GetFeaturePacket> {
        self.requests.get_feature_packet(request)
    }

    fn write_feature_report(&mut self, request: RequestHandle, report: &[u8]) -> bool {
        self.requests.write_feature_report(request, report)
    }

    fn set_feature_packet(&mut self, request: RequestHandle) -> Option<SetFeaturePacket> {
        self.requests.set_feature_packet(request)
    }
}

/// `AmtPtpGetStrings` (Hid.c:533-579), `IOCTL_HID_GET_STRING`: passed down unchanged
/// (`WdfRequestFormatRequestUsingCurrentType` + send-and-forget to the local I/O target), so the strings
/// are Apple's. If the send fails, the request is completed with `WdfRequestGetStatus`.
///
/// # Safety
/// `request` was presented to the dispatcher, which hands it over here.
pub(crate) unsafe fn forward_string(context: &DeviceContext, request: RequestHandle) {
    // SAFETY: caller contract; the request is sent or completed below.
    let request = unsafe {
        Request::from_raw(
            request.get(),
            wdf_support::ntstatus::STATUS_INVALID_DEVICE_STATE,
        )
    };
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

/// Traces a request the dispatcher answered: the step of a descriptor or attributes request that
/// failed (`HidRequestFailed`), a `GET_FEATURE` that failed after its packet was read
/// (`GetFeatureFailed`), and every `SET_FEATURE` whose packet was read (`SetFeature`).
pub(crate) fn trace_answer(ioctl: InternalIoctl, answer: Answer) {
    match answer {
        Answer::Output(Err(failure)) => {
            let request: &[u8] = match ioctl {
                InternalIoctl::GetDeviceDescriptor => b"GetHidDescriptor",
                InternalIoctl::GetReportDescriptor => b"GetReportDescriptor",
                // Only the three descriptor and attribute requests answer with `Output`.
                InternalIoctl::GetDeviceAttributes
                | InternalIoctl::GetString
                | InternalIoctl::ReadReport
                | InternalIoctl::GetFeature
                | InternalIoctl::SetFeature
                | InternalIoctl::NotSupported => b"GetDeviceAttribs",
            };
            tlg::write_event!(
                PROVIDER,
                "HidRequestFailed",
                level(Error),
                keyword(keyword::DRIVER),
                str8("Request", request),
                str8("Step", failure.step.name().as_bytes()),
                win_ntstatus("Status", &failure.status)
            );
        }
        Answer::GetFeature(answer) => {
            if let Some(packet) = answer.packet
                && !NT_SUCCESS(answer.status)
            {
                tlg::write_event!(
                    PROVIDER,
                    "GetFeatureFailed",
                    level(Warning),
                    keyword(keyword::DRIVER),
                    u8("ReportId", &packet.report_id),
                    u32("ReportBufferLen", &packet.report_buffer_len),
                    win_ntstatus("Status", &answer.status)
                );
            }
        }
        Answer::SetFeature(answer) => {
            if let Some(packet) = answer.packet {
                tlg::write_event!(
                    PROVIDER,
                    "SetFeature",
                    level(Verbose),
                    keyword(keyword::DRIVER),
                    u8("ReportId", &packet.report_id),
                    u32("ReportBufferLen", &packet.report_buffer_len),
                    win_ntstatus("Status", &answer.status)
                );
            }
        }
        Answer::Output(Ok(())) => {}
    }
}
