//! `FilterEvtIoIntDeviceControl` (Queue.c:56-117) and the synchronous IOCTL handlers (Hid.c).

use amtptp_core::hid::feature::{
    GetFeaturePacket, SetFeaturePacket, decode_set_feature_packet, get_feature as feature_reply,
};
use amtptp_core::hid::hidport::{HID_DEVICE_ATTRIBUTES_LEN, check_xfer_length};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_DEVICE_STATE,
    STATUS_NOT_SUPPORTED, STATUS_SUCCESS, nt_success,
};
use amtptp_core::io::pipeline::UpperReads;

use super::{FilterIo, read_report};
use crate::bluetooth::state::DeviceState;
use crate::bluetooth::{DEVICE_ATTRIBUTES, HID_DESCRIPTOR, REPORT_DESCRIPTOR};
use crate::hid_string::{HidStrings, StringReply, StringRequest};

/// The framework calls on a request from HIDCLASS that the dispatcher answers itself. The request is
/// the dispatcher's until it completes it ([`UpperReads::complete_upper`]).
pub trait UpperRequests: UpperReads {
    /// The output memory of a request.
    type OutputMemory: Copy;

    /// `WdfRequestRetrieveOutputMemory`.
    ///
    /// # Errors
    /// The status of the call.
    fn retrieve_output_memory(
        &mut self,
        request: Self::Upper,
    ) -> Result<Self::OutputMemory, NtStatus>;

    /// `WdfMemoryCopyFromBuffer(memory, 0, bytes)`.
    fn copy_to_memory(&mut self, memory: Self::OutputMemory, bytes: &[u8]) -> NtStatus;

    /// `WdfRequestSetInformation`.
    fn set_information(&mut self, request: Self::Upper, information: usize);

    /// `WdfRequestRetrieveOutputBuffer(request, minimum_length)`: at least `minimum_length` bytes.
    ///
    /// # Errors
    /// The status of the call.
    fn retrieve_output_buffer(
        &mut self,
        request: Self::Upper,
        minimum_length: usize,
    ) -> Result<&mut [u8], NtStatus>;

    /// The `HID_XFER_PACKET` behind `Irp->UserBuffer` of a `GET_FEATURE`: its report ID,
    /// `reportBufferLen` and whether `reportBuffer` is NULL. `None` for a NULL `UserBuffer`.
    fn get_feature_packet(&mut self, request: Self::Upper) -> Option<GetFeaturePacket>;

    /// Writes `report` to the start of the `reportBuffer` of a `GET_FEATURE` whose packet
    /// [`Self::get_feature_packet`] returned. Returns whether it wrote it: not for a NULL
    /// `reportBuffer` or one shorter than `report`.
    fn write_feature_report(&mut self, request: Self::Upper, report: &[u8]) -> bool;

    /// The same packet for a `SET_FEATURE`, with the first `min(reportBufferLen, 2)` bytes of
    /// `reportBuffer` copied out (none for a NULL `reportBuffer`).
    fn set_feature_packet(&mut self, request: Self::Upper) -> Option<SetFeaturePacket>;

    /// The `Type3InputBuffer` of an `IOCTL_HID_GET_STRING` (`WdfRequestGetParameters`): the
    /// string ID and the language ID ([`StringRequest`]).
    fn string_request(&mut self, request: Self::Upper) -> usize;

    /// Runs `f` on the strings the driver read from the data source when it opened it (`None`
    /// until then), under their lock. `f` makes no framework call.
    fn with_source_strings<R>(&mut self, f: impl FnOnce(Option<&HidStrings>) -> R) -> R;
}

/// `FilterEvtIoIntDeviceControl`: handles one internal IOCTL from the default (parallel) queue.
///
/// The request is completed or parked exactly once. The synchronous handlers complete it with their
/// status and leave `Information` as they set it (only the descriptor, attribute and string
/// handlers set it). `output_buffer_length` and `input_buffer_length` are the callback's arguments
/// (the values the C handlers read with `WdfRequestGetParameters`).
///
/// - `GET_DEVICE_DESCRIPTOR`, `GET_REPORT_DESCRIPTOR`, `GET_DEVICE_ATTRIBUTES`: answered from the
///   device's static identity, from the first request on (C answered the descriptors only after
///   `SelfManagedIoInit` had read the product ID);
/// - `GET_STRING`: answered from the data source's strings (C forwarded it to the PDO);
/// - `READ_REPORT`: `read_report`;
/// - `GET_FEATURE`, `SET_FEATURE`: handled in software; a `GET_FEATURE` that succeeds sets
///   `Information` to the report's length, every other completion leaves it untouched (HF-B21);
/// - every other code: `STATUS_NOT_SUPPORTED`, never passed down.
pub fn dispatch_internal_ioctl<Io: FilterIo + UpperRequests>(
    io: &mut Io,
    state: &DeviceState,
    request: Io::Upper,
    output_buffer_length: usize,
    input_buffer_length: usize,
    io_control_code: u32,
) {
    let status = match InternalIoctl::from_code(io_control_code) {
        InternalIoctl::GetDeviceDescriptor => copy_descriptor(io, request, &HID_DESCRIPTOR),
        InternalIoctl::GetReportDescriptor => copy_descriptor(io, request, &REPORT_DESCRIPTOR),
        InternalIoctl::GetDeviceAttributes => get_device_attributes(io, request),
        InternalIoctl::GetString => get_string(io, request),
        InternalIoctl::ReadReport => {
            let _parked = read_report(io, state, request);
            return;
        }
        InternalIoctl::GetFeature => get_feature(io, request, output_buffer_length),
        InternalIoctl::SetFeature => set_feature(io, state, request, input_buffer_length),
        InternalIoctl::NotSupported => STATUS_NOT_SUPPORTED,
    };
    io.complete_upper(request, status);
}

/// `PtpFilterGetHidDescriptor` / `PtpFilterGetReportDescriptor` (Hid.c:6-56, 91-140): retrieve the
/// output memory, then copy and set `Information` to the descriptor length.
fn copy_descriptor<Io: UpperRequests>(
    io: &mut Io,
    request: Io::Upper,
    bytes: &'static [u8],
) -> NtStatus {
    let memory = match io.retrieve_output_memory(request) {
        Ok(memory) => memory,
        Err(status) => return status,
    };
    let status = io.copy_to_memory(memory, bytes);
    if !nt_success(status) {
        return status;
    }
    io.set_information(request, bytes.len());
    STATUS_SUCCESS
}

/// `PtpFilterGetDeviceAttribs` (Hid.c:58-89): `Size`, VID 0x8910, the real PID and version 0x0100;
/// `Reserved` zeroed; `Information = 32`.
fn get_device_attributes<Io: UpperRequests>(io: &mut Io, request: Io::Upper) -> NtStatus {
    match io.retrieve_output_buffer(request, HID_DEVICE_ATTRIBUTES_LEN) {
        Ok(buffer) => {
            if DEVICE_ATTRIBUTES.write_to(buffer).is_err() {
                // Unreachable: the framework guarantees the minimum length.
                return STATUS_BUFFER_TOO_SMALL;
            }
        }
        Err(status) => return status,
    }
    io.set_information(request, HID_DEVICE_ATTRIBUTES_LEN);
    STATUS_SUCCESS
}

/// `PtpFilterGetStrings` (Hid.c:142-174) forwarded the request to the PDO, where the detour delivered
/// it to `HidBth`. Without the detour the strings come from the data source
/// ([`UpperRequests::with_source_strings`]): the string and its NUL in UTF-16LE, and `Information`
/// is their length ([`crate::hid_string`]). The language ID is ignored.
///
/// `STATUS_INVALID_DEVICE_STATE` until the source has been opened, then `STATUS_NOT_SUPPORTED` for
/// another string ID (`STATUS_INVALID_PARAMETER` before 2026-12-13, as the USB driver answers), or
/// the status of retrieving the output buffer.
fn get_string<Io: UpperRequests>(io: &mut Io, request: Io::Upper) -> NtStatus {
    let asked = StringRequest::from_type3(io.string_request(request));
    let text = io.with_source_strings(|strings| {
        let strings = strings.ok_or(STATUS_INVALID_DEVICE_STATE)?;
        asked.map(|asked| *strings.get(asked.string))
    });
    let reply = match text {
        Ok(text) => StringReply::new(text.as_slice()),
        Err(status) => return status,
    };
    let bytes = reply.as_bytes();
    match io.retrieve_output_buffer(request, bytes.len()) {
        Ok(buffer) => match buffer.get_mut(..bytes.len()) {
            Some(output) => output.copy_from_slice(bytes),
            // Unreachable: the framework guarantees the minimum length.
            None => return STATUS_BUFFER_TOO_SMALL,
        },
        Err(status) => return status,
    }
    io.set_information(request, bytes.len());
    STATUS_SUCCESS
}

/// `PtpFilterGetHidFeatures` (Hid.c:176-262). Success sets `Information` to the report's length (3 or
/// 257); C never set it (HF-B21, and the port did not either before 2026-12-13).
fn get_feature<Io: UpperRequests>(
    io: &mut Io,
    request: Io::Upper,
    output_buffer_length: usize,
) -> NtStatus {
    if let Err(status) = check_xfer_length(output_buffer_length) {
        return status;
    }
    let Some(packet) = io.get_feature_packet(request) else {
        return STATUS_INVALID_DEVICE_REQUEST;
    };
    let reply = feature_reply(packet);
    if !nt_success(reply.status) {
        return reply.status;
    }
    // Not reachable: the rule replies only for a report buffer that is there and holds the report.
    if !io.write_feature_report(request, reply.write) {
        return STATUS_INVALID_DEVICE_REQUEST;
    }
    io.set_information(request, reply.write.len());
    STATUS_SUCCESS
}

/// `PtpFilterSetHidFeatures` (Hid.c:264-345). `Information` is never set (HF-B21). A change that
/// turns surface reporting off forgets the tracked contacts.
fn set_feature<Io: UpperRequests>(
    io: &mut Io,
    state: &DeviceState,
    request: Io::Upper,
    input_buffer_length: usize,
) -> NtStatus {
    if let Err(status) = check_xfer_length(input_buffer_length) {
        return status;
    }
    let decoded = match io.set_feature_packet(request) {
        Some(packet) => decode_set_feature_packet(&packet),
        None => return STATUS_INVALID_DEVICE_REQUEST,
    };
    match decoded {
        Ok(change) => {
            state.reporting().apply(change);
            if !state.reporting().effective().surface {
                io.with_delivery(|_, delivery| delivery.contacts.reset());
            }
            STATUS_SUCCESS
        }
        Err(status) => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing() {
        assert_eq!(
            InternalIoctl::from_code(0x000B_0003),
            InternalIoctl::GetDeviceDescriptor
        );
        assert_eq!(
            InternalIoctl::from_code(0x000B_000F),
            InternalIoctl::NotSupported
        );
        assert_eq!(
            InternalIoctl::from_code(0x000B_01A2),
            InternalIoctl::NotSupported
        );
        assert_eq!(
            InternalIoctl::from_code(0x000B_0191),
            InternalIoctl::SetFeature
        );
        assert_eq!(
            InternalIoctl::from_code(0x000B_0192),
            InternalIoctl::GetFeature
        );
    }
}
