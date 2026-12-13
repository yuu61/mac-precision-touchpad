//! `AmtPtpDeviceUsbKmEvtIoDeviceControl` (Queue.c:105-182): the internal IOCTLs that mshidkmdf sends
//! down, on the parallel default queue, and on the passive-level queue the port adds for the two
//! that send synchronous USB transfers (`GET_STRING`, `SET_FEATURE`).

use amtptp_core::hid::feature::SetFeaturePacket;
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::{
    NtStatus, STATUS_INVALID_DEVICE_STATE, STATUS_NOT_SUPPORTED, STATUS_SUCCESS, nt_success,
};
use amtptp_core::io::pipeline::{UpperReads, park_upper_read};
use amtptp_core::io::requests::{
    Answer, FeatureAnswer, HidRequests, copy_descriptor, get_device_attributes, get_feature,
    set_feature,
};

use crate::usb::feature::{apply_feature_change, contacts_stale};
use crate::usb::hid::{
    HID_DESCRIPTOR, UsbStringIndexes, device_attributes, report_descriptor_for,
    usb_string_descriptor, usb_string_reply,
};
use crate::usb::reader::{ReaderIo, reset_contacts};
use crate::usb::state::DeviceState;
use crate::usb::wellspring::ControlTransfer;

/// The units of the buffer `WdfUsbTargetDeviceQueryString` writes: a USB string descriptor has an
/// 8-bit byte length including its two-byte header, so at most 127 units, and one more for a NUL.
pub const USB_STRING_UNITS: usize = 128;

/// The framework calls of the dispatchers besides the reader's and the shared handlers'
/// ([`HidRequests`]). The request is the dispatcher's until it completes it or hands it on.
pub trait UsbRequests: ReaderIo {
    /// `WdfRequestForwardToIoQueue` to the device's passive-level queue: its status. After a
    /// failure the request is still the driver's.
    fn forward_to_passive_queue(&mut self, request: Self::Upper) -> NtStatus;

    /// The `Type3InputBuffer` of an `IOCTL_HID_GET_STRING` (`WdfRequestGetParameters`): the string
    /// ID and the language ID.
    fn string_request(&mut self, request: Self::Upper) -> usize;

    /// `WdfUsbTargetDeviceGetDeviceDescriptor`: the string indexes of the device, or `None` before
    /// `PrepareHardware` created the USB device.
    fn string_indexes(&mut self) -> Option<UsbStringIndexes>;

    /// `WdfUsbTargetDeviceQueryString(index, language)`, sent synchronously at `PASSIVE_LEVEL` with
    /// `units` and `NumCharacters` = 127: the `NumCharacters` it returned.
    ///
    /// # Errors
    /// The status of the call.
    fn query_string(
        &mut self,
        index: u8,
        language: u16,
        units: &mut [u16; USB_STRING_UNITS],
    ) -> Result<u16, NtStatus>;
}

/// What [`dispatch_internal_ioctl`] did with a request, for the driver's trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatched {
    /// Answered by a handler of [`amtptp_core::io::requests`] and completed with its status.
    Answered(Answer),
    /// `GET_STRING` or `SET_FEATURE`, moved to the passive-level queue
    /// ([`dispatch_passive_ioctl`]); a move that failed completed the request with its status.
    Passive(NtStatus),
    /// `READ_REPORT`: whether the read is parked ([`park_upper_read`]).
    Read(bool),
    /// Another code, completed with `STATUS_NOT_SUPPORTED`.
    NotSupported,
}

/// The default queue's `EvtIoInternalDeviceControl`, at IRQL <= `DISPATCH_LEVEL`. The request is
/// completed or handed on exactly once. `output_buffer_length` is the callback's argument, which
/// the C handlers read with `WdfRequestGetParameters`.
///
/// - `GET_DEVICE_DESCRIPTOR` (`AmtPtpGetHidDescriptor`, Hid.c:26-119): the 9-byte
///   [`HID_DESCRIPTOR`], `Information` 9;
/// - `GET_REPORT_DESCRIPTOR`: the 511-byte report descriptor of the enumerated model
///   ([`report_descriptor_for`]), `Information` 511;
/// - `GET_DEVICE_ATTRIBUTES` (`AmtPtpGetDeviceAttribs`, Hid.c:121-167): the cached USB `idVendor`
///   and `idProduct` ([`device_attributes`]; 0 before the first `PrepareHardware`), `Reserved`
///   zeroed, `Information` 32;
/// - `GET_STRING` and `SET_FEATURE`: moved to the passive-level queue;
/// - `READ_REPORT`: parked ([`park_upper_read`]);
/// - `GET_FEATURE` (`AmtPtpReportFeatures`, Hid.c:287-418): [`get_feature`]; a report that is
///   written sets `Information` to its length (3 or 257; C left it 0, KM-B13);
/// - every other code: `STATUS_NOT_SUPPORTED`.
///
/// The descriptor, attribute and `GET_FEATURE` handlers are the three drivers' shared ones.
pub fn dispatch_internal_ioctl<Io>(
    io: &mut Io,
    state: &DeviceState,
    request: <Io as UpperReads>::Upper,
    output_buffer_length: usize,
    io_control_code: u32,
) -> Dispatched
where
    Io: UsbRequests + HidRequests<Request = <Io as UpperReads>::Upper>,
{
    let answer = match InternalIoctl::from_code(io_control_code) {
        InternalIoctl::GetDeviceDescriptor => {
            Answer::Output(copy_descriptor(io, request, || Ok(&HID_DESCRIPTOR)))
        }
        InternalIoctl::GetReportDescriptor => Answer::Output(copy_descriptor(io, request, || {
            Ok(report_descriptor_for(state.config()))
        })),
        InternalIoctl::GetDeviceAttributes => Answer::Output(get_device_attributes(
            io,
            request,
            device_attributes(state.usb_device_ids()),
        )),
        InternalIoctl::GetString | InternalIoctl::SetFeature => {
            let status = io.forward_to_passive_queue(request);
            if !nt_success(status) {
                io.complete_upper(request, status);
            }
            return Dispatched::Passive(status);
        }
        InternalIoctl::ReadReport => return Dispatched::Read(park_upper_read(io, request)),
        InternalIoctl::GetFeature => {
            Answer::GetFeature(get_feature(io, request, output_buffer_length))
        }
        InternalIoctl::NotSupported => {
            io.complete_upper(request, STATUS_NOT_SUPPORTED);
            return Dispatched::NotSupported;
        }
    };
    io.complete_upper(request, answer.status());
    Dispatched::Answered(answer)
}

/// What [`dispatch_passive_ioctl`] did with a request, for the driver's trace. The request is
/// completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassiveDispatched {
    /// `GET_STRING`, with this status.
    String(NtStatus),
    /// `SET_FEATURE`.
    SetFeature(FeatureAnswer<SetFeaturePacket>),
    /// A code the default queue does not move here: `STATUS_NOT_SUPPORTED`.
    NotSupported,
}

/// The passive-level queue's `EvtIoInternalDeviceControl`, for the requests that send synchronous
/// USB transfers. `device` makes the transfers of a mode switch; `input_buffer_length` is the
/// callback's argument.
///
/// - `GET_STRING` (not in C, KM-X13): the USB string the request's ID names, in its language,
///   with one NUL, in UTF-16LE. In this order: no USB device yet gives
///   `STATUS_INVALID_DEVICE_STATE`; the string descriptor to query ([`usb_string_descriptor`]);
///   the query; the reply ([`usb_string_reply`]); then the output memory and the copy, with
///   `Information` the reply's length. A failed step completes the request with its status.
/// - `SET_FEATURE` (`AmtPtpSetFeatures`, Hid.c:420-559): the shared handler, then the change
///   ([`crate::usb::feature`]); whatever the outcome, and once the mode lock is released, the
///   tracked contacts are forgotten if the host's are stale: the trackpad no longer sends raw
///   frames, or surface reports are off. `Information` stays 0 (KM-B13).
pub fn dispatch_passive_ioctl<Io, T>(
    io: &mut Io,
    device: &mut T,
    state: &DeviceState,
    request: <Io as UpperReads>::Upper,
    input_buffer_length: usize,
    io_control_code: u32,
) -> PassiveDispatched
where
    Io: UsbRequests + HidRequests<Request = <Io as UpperReads>::Upper>,
    T: ControlTransfer + ?Sized,
{
    match InternalIoctl::from_code(io_control_code) {
        InternalIoctl::GetString => {
            let status = get_string(io, request);
            io.complete_upper(request, status);
            PassiveDispatched::String(status)
        }
        InternalIoctl::SetFeature => {
            let answer = set_feature(io, request, input_buffer_length, |_, change| {
                apply_feature_change(state, device, change)
            });
            if contacts_stale(state) {
                reset_contacts(io);
            }
            io.complete_upper(request, answer.status);
            PassiveDispatched::SetFeature(answer)
        }
        InternalIoctl::GetDeviceDescriptor
        | InternalIoctl::GetDeviceAttributes
        | InternalIoctl::GetReportDescriptor
        | InternalIoctl::ReadReport
        | InternalIoctl::GetFeature
        | InternalIoctl::NotSupported => {
            io.complete_upper(request, STATUS_NOT_SUPPORTED);
            PassiveDispatched::NotSupported
        }
    }
}

/// `IOCTL_HID_GET_STRING`, as [`dispatch_passive_ioctl`] lists its steps: the status to complete
/// the request with.
fn get_string<Io>(io: &mut Io, request: <Io as UpperReads>::Upper) -> NtStatus
where
    Io: UsbRequests + HidRequests<Request = <Io as UpperReads>::Upper>,
{
    let Some(indexes) = io.string_indexes() else {
        return STATUS_INVALID_DEVICE_STATE;
    };
    let (index, language) = match usb_string_descriptor(io.string_request(request), indexes) {
        Ok(query) => query,
        Err(status) => return status,
    };
    let mut units = [0_u16; USB_STRING_UNITS];
    let reply = match io
        .query_string(index, language, &mut units)
        .and_then(|length| usb_string_reply(&units, length))
    {
        Ok(reply) => reply,
        Err(status) => return status,
    };
    match copy_descriptor(io, request, || Ok(reply.as_bytes())) {
        Ok(()) => STATUS_SUCCESS,
        Err(failure) => failure.status,
    }
}
