//! `FilterEvtIoIntDeviceControl` (Queue.c:56-117) and the synchronous IOCTL handlers (Hid.c).

use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_STATE, STATUS_NOT_SUPPORTED,
    STATUS_SUCCESS,
};
use amtptp_core::io::pipeline::UpperReads;
use amtptp_core::io::requests::{
    Failure, HidRequests, copy_descriptor, get_device_attributes, get_feature, set_feature,
};

use super::{FilterIo, read_report};
use crate::bluetooth::state::DeviceState;
use crate::bluetooth::{DEVICE_ATTRIBUTES, HID_DESCRIPTOR, REPORT_DESCRIPTOR};
use crate::hid_string::{HidStrings, StringReply, StringRequest};

/// The framework calls on a request from HIDCLASS that the dispatcher answers itself, besides the
/// ones of the shared handlers ([`HidRequests`]). The request is the dispatcher's until it
/// completes it ([`UpperReads::complete_upper`]).
pub trait UpperRequests: UpperReads {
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
/// status and leave `Information` as they set it (only a descriptor, attribute, string or
/// `GET_FEATURE` request that succeeds sets it). `output_buffer_length` and `input_buffer_length` are
/// the callback's arguments (the values the C handlers read with `WdfRequestGetParameters`).
///
/// - `GET_DEVICE_DESCRIPTOR`, `GET_REPORT_DESCRIPTOR` (`PtpFilterGetHidDescriptor`,
///   `PtpFilterGetReportDescriptor`, Hid.c:6-56, 91-140) and `GET_DEVICE_ATTRIBUTES`
///   (`PtpFilterGetDeviceAttribs`, Hid.c:58-89: VID 0x8910, the real PID, version 0x0100): the
///   shared handlers of [`amtptp_core::io::requests`], with the device's static identity, from
///   the first request on (C answered the descriptors only after `SelfManagedIoInit` had read the
///   product ID);
/// - `GET_STRING`: answered from the data source's strings (C forwarded it to the PDO);
/// - `READ_REPORT`: `read_report`;
/// - `GET_FEATURE`, `SET_FEATURE` (`PtpFilterGetHidFeatures`, `PtpFilterSetHidFeatures`,
///   Hid.c:176-345): the shared handlers; a `GET_FEATURE` that succeeds sets `Information` to the
///   report's length (HF-B21: C never set it), and a change that turns surface reporting off
///   forgets the tracked contacts;
/// - every other code: `STATUS_NOT_SUPPORTED`, never passed down.
pub fn dispatch_internal_ioctl<Io>(
    io: &mut Io,
    state: &DeviceState,
    request: Io::Upper,
    output_buffer_length: usize,
    input_buffer_length: usize,
    io_control_code: u32,
) where
    Io: FilterIo + UpperRequests + HidRequests<Request = <Io as UpperReads>::Upper>,
{
    let status = match InternalIoctl::from_code(io_control_code) {
        InternalIoctl::GetDeviceDescriptor => {
            output_status(copy_descriptor(io, request, || Ok(&HID_DESCRIPTOR)))
        }
        InternalIoctl::GetReportDescriptor => {
            output_status(copy_descriptor(io, request, || Ok(&REPORT_DESCRIPTOR)))
        }
        InternalIoctl::GetDeviceAttributes => {
            output_status(get_device_attributes(io, request, DEVICE_ATTRIBUTES))
        }
        InternalIoctl::GetString => get_string(io, request),
        InternalIoctl::ReadReport => {
            let _parked = read_report(io, state, request);
            return;
        }
        InternalIoctl::GetFeature => get_feature(io, request, output_buffer_length).status,
        InternalIoctl::SetFeature => {
            set_feature(io, request, input_buffer_length, |io, change| {
                state.reporting().apply(change);
                if !state.reporting().effective().surface {
                    io.with_delivery(|_, delivery| delivery.contacts.reset());
                }
                STATUS_SUCCESS
            })
            .status
        }
        InternalIoctl::NotSupported => STATUS_NOT_SUPPORTED,
    };
    io.complete_upper(request, status);
}

/// The status of a request answered from the output buffer.
const fn output_status(result: Result<(), Failure>) -> NtStatus {
    match result {
        Ok(()) => STATUS_SUCCESS,
        Err(failure) => failure.status,
    }
}

/// `PtpFilterGetStrings` (Hid.c:142-174) forwarded the request to the PDO, where the detour delivered
/// it to `HidBth`. Without the detour the strings come from the data source
/// ([`UpperRequests::with_source_strings`]): the string and its NUL in UTF-16LE, and `Information`
/// is their length ([`crate::hid_string`]). The language ID is ignored.
///
/// `STATUS_INVALID_DEVICE_STATE` until the source has been opened, then `STATUS_NOT_SUPPORTED` for
/// another string ID (`STATUS_INVALID_PARAMETER` before 2026-12-13, as the USB driver answers), or
/// the status of retrieving the output buffer.
fn get_string<Io>(io: &mut Io, request: Io::Upper) -> NtStatus
where
    Io: UpperRequests + HidRequests<Request = <Io as UpperReads>::Upper>,
{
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
