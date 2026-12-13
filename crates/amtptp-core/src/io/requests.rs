//! The requests from HIDCLASS that a driver answers from its own data, and the handlers the three
//! trackpad drivers share for them: the HID descriptor and the report descriptor, the device
//! attributes, and the feature reports.
//!
//! [`RequestOutput`] is the output of a request: also the three calls that complete an upper read
//! with a report under the pipeline lock ([`crate::io::pipeline::LockedIo`]). [`HidRequests`] adds
//! the output buffer and the `HID_XFER_PACKET` of a feature request. A driver implements each
//! method with one framework call (or a read of the packet), and the host tests implement them
//! with a recording model.
//!
//! The handlers follow the SPI driver (Hid.c): each step is one call, the first that fails decides
//! the status, and only a handler that succeeds sets `Information`. They leave the completion to
//! the driver's dispatcher and return what they did ([`Answer`]) for its trace.

use crate::domain::FeatureChange;
use crate::hid::feature::{self, GetFeaturePacket, SetFeaturePacket, decode_set_feature_packet};
use crate::hid::hidport::{HID_DEVICE_ATTRIBUTES_LEN, HidDeviceAttributes, check_xfer_length};
use crate::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS, nt_success,
};

/// The output of a request the driver owns and has not completed.
pub trait RequestOutput {
    /// A request.
    type Request: Copy;
    /// The output memory of a request.
    type Memory: Copy;

    /// `WdfRequestRetrieveOutputMemory`.
    ///
    /// # Errors
    /// The status of the call.
    fn retrieve_output_memory(&mut self, request: Self::Request) -> Result<Self::Memory, NtStatus>;

    /// `WdfMemoryCopyFromBuffer(memory, 0, bytes)`.
    fn copy_to_memory(&mut self, memory: Self::Memory, bytes: &[u8]) -> NtStatus;

    /// `WdfRequestSetInformation`.
    fn set_information(&mut self, request: Self::Request, information: usize);
}

/// The rest of what the shared handlers read and write.
pub trait HidRequests: RequestOutput {
    /// `WdfRequestRetrieveOutputBuffer` with a minimum length: the first `minimum_length` bytes of
    /// the output buffer. A NULL buffer fails with `STATUS_INVALID_DEVICE_REQUEST`.
    ///
    /// # Errors
    /// The status of the call.
    fn retrieve_output_buffer(
        &mut self,
        request: Self::Request,
        minimum_length: usize,
    ) -> Result<&mut [u8], NtStatus>;

    /// The `HID_XFER_PACKET` that `Irp->UserBuffer` of an `IOCTL_HID_GET_FEATURE` points to (the
    /// HID minidriver contract), or `None` when `UserBuffer` is NULL.
    fn get_feature_packet(&mut self, request: Self::Request) -> Option<GetFeaturePacket>;

    /// Copies `report` to the start of the `reportBuffer` of that packet. Writes nothing, and
    /// returns `false`, when `reportBuffer` is NULL or `reportBufferLen` is shorter than `report`.
    fn write_feature_report(&mut self, request: Self::Request, report: &[u8]) -> bool;

    /// The packet of an `IOCTL_HID_SET_FEATURE`, with the first `min(reportBufferLen, 2)` bytes of
    /// its `reportBuffer` (none when it is NULL), or `None` when `UserBuffer` is NULL.
    fn set_feature_packet(&mut self, request: Self::Request) -> Option<SetFeaturePacket>;
}

/// A step of [`copy_descriptor`] or [`get_device_attributes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// [`RequestOutput::retrieve_output_memory`].
    RetrieveOutputMemory,
    /// The choice of the descriptor for the device.
    Descriptor,
    /// [`RequestOutput::copy_to_memory`].
    CopyToMemory,
    /// [`HidRequests::retrieve_output_buffer`].
    RetrieveOutputBuffer,
}

impl Step {
    /// The name a driver traces: the framework function, or `DescriptorNotFound`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::RetrieveOutputMemory => "WdfRequestRetrieveOutputMemory",
            Self::Descriptor => "DescriptorNotFound",
            Self::CopyToMemory => "WdfMemoryCopyFromBuffer",
            Self::RetrieveOutputBuffer => "WdfRequestRetrieveOutputBuffer",
        }
    }
}

/// The step that failed, and its status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The step.
    pub step: Step,
    /// Its status, which the request completes with.
    pub status: NtStatus,
}

impl Failure {
    const fn at(step: Step) -> impl Fn(NtStatus) -> Self {
        move |status| Self { step, status }
    }
}

/// What a feature handler did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureAnswer<P> {
    /// The packet it read; `None` when the length of the IOCTL buffer or a NULL `UserBuffer`
    /// failed the request first.
    pub packet: Option<P>,
    /// The status the request completes with.
    pub status: NtStatus,
}

/// What a handler did with a request it answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// `IOCTL_HID_GET_DEVICE_DESCRIPTOR`, `IOCTL_HID_GET_REPORT_DESCRIPTOR` or
    /// `IOCTL_HID_GET_DEVICE_ATTRIBUTES`: the failed step, if one failed.
    Output(Result<(), Failure>),
    /// `IOCTL_HID_GET_FEATURE`.
    GetFeature(FeatureAnswer<GetFeaturePacket>),
    /// `IOCTL_HID_SET_FEATURE`.
    SetFeature(FeatureAnswer<SetFeaturePacket>),
}

impl Answer {
    /// The status the request completes with.
    #[must_use]
    pub const fn status(&self) -> NtStatus {
        match self {
            Self::Output(Ok(())) => STATUS_SUCCESS,
            Self::Output(Err(failure)) => failure.status,
            Self::GetFeature(answer) => answer.status,
            Self::SetFeature(answer) => answer.status,
        }
    }
}

/// `IOCTL_HID_GET_DEVICE_DESCRIPTOR` and `IOCTL_HID_GET_REPORT_DESCRIPTOR`: retrieves the output
/// memory, chooses the descriptor (`descriptor`), copies it to offset 0 and sets `Information` to
/// its length. A failed retrieval decides the status before the descriptor is chosen. The
/// framework's copy fails a buffer shorter than the descriptor with `STATUS_BUFFER_TOO_SMALL`.
///
/// # Errors
/// The step that failed: its status is the request's.
pub fn copy_descriptor<'d, Io, D>(
    io: &mut Io,
    request: Io::Request,
    descriptor: D,
) -> Result<(), Failure>
where
    Io: RequestOutput,
    D: FnOnce() -> Result<&'d [u8], NtStatus>,
{
    let memory = io
        .retrieve_output_memory(request)
        .map_err(Failure::at(Step::RetrieveOutputMemory))?;
    let bytes = descriptor().map_err(Failure::at(Step::Descriptor))?;
    let status = io.copy_to_memory(memory, bytes);
    if !nt_success(status) {
        return Err(Failure::at(Step::CopyToMemory)(status));
    }
    io.set_information(request, bytes.len());
    Ok(())
}

/// `IOCTL_HID_GET_DEVICE_ATTRIBUTES`: writes the 32-byte `HID_DEVICE_ATTRIBUTES` of `attributes`
/// ([`HidDeviceAttributes::to_bytes`], `Reserved` zeroed) to the output buffer and sets
/// `Information` to 32. The framework fails a buffer shorter than 32 bytes with
/// `STATUS_BUFFER_TOO_SMALL`.
///
/// # Errors
/// The step that failed: its status is the request's.
pub fn get_device_attributes<Io: HidRequests>(
    io: &mut Io,
    request: Io::Request,
    attributes: HidDeviceAttributes,
) -> Result<(), Failure> {
    let bytes = attributes.to_bytes();
    let buffer = io
        .retrieve_output_buffer(request, bytes.len())
        .map_err(Failure::at(Step::RetrieveOutputBuffer))?;
    let Some(output) = buffer.get_mut(..bytes.len()) else {
        // Not reachable: the buffer holds the minimum length.
        return Err(Failure::at(Step::RetrieveOutputBuffer)(
            STATUS_BUFFER_TOO_SMALL,
        ));
    };
    output.copy_from_slice(&bytes);
    io.set_information(request, HID_DEVICE_ATTRIBUTES_LEN);
    Ok(())
}

/// `IOCTL_HID_GET_FEATURE`. The checks come first, in this order: an IOCTL output buffer shorter
/// than a `HID_XFER_PACKET` fails with `STATUS_BUFFER_TOO_SMALL` ([`check_xfer_length`]), a NULL
/// `UserBuffer` with `STATUS_INVALID_DEVICE_REQUEST`. Then [`crate::hid::feature::get_feature`]
/// decides, and a reply is written to the start of `reportBuffer` with `Information` set to its
/// length. Every other path leaves `Information` alone.
pub fn get_feature<Io: HidRequests>(
    io: &mut Io,
    request: Io::Request,
    output_buffer_length: usize,
) -> FeatureAnswer<GetFeaturePacket> {
    if let Err(status) = check_xfer_length(output_buffer_length) {
        return FeatureAnswer {
            packet: None,
            status,
        };
    }
    let Some(packet) = io.get_feature_packet(request) else {
        return FeatureAnswer {
            packet: None,
            status: STATUS_INVALID_DEVICE_REQUEST,
        };
    };
    let reply = feature::get_feature(packet);
    let status = if !nt_success(reply.status) {
        reply.status
    } else if io.write_feature_report(request, reply.write) {
        io.set_information(request, reply.write.len());
        STATUS_SUCCESS
    } else {
        // Not reachable: the rule replies only for a report buffer that is there and holds the
        // report.
        STATUS_INVALID_DEVICE_REQUEST
    };
    FeatureAnswer {
        packet: Some(packet),
        status,
    }
}

/// `IOCTL_HID_SET_FEATURE`: the checks of [`get_feature`] on the IOCTL input buffer, then the
/// packet is decoded ([`decode_set_feature_packet`]) and `apply` makes the change and returns the
/// status. A packet that does not decode fails with its status and `apply` is not called.
/// `Information` is never set.
pub fn set_feature<Io, A>(
    io: &mut Io,
    request: Io::Request,
    input_buffer_length: usize,
    apply: A,
) -> FeatureAnswer<SetFeaturePacket>
where
    Io: HidRequests,
    A: FnOnce(&mut Io, FeatureChange) -> NtStatus,
{
    if let Err(status) = check_xfer_length(input_buffer_length) {
        return FeatureAnswer {
            packet: None,
            status,
        };
    }
    let Some(packet) = io.set_feature_packet(request) else {
        return FeatureAnswer {
            packet: None,
            status: STATUS_INVALID_DEVICE_REQUEST,
        };
    };
    let status = match decode_set_feature_packet(&packet) {
        Ok(change) => apply(io, change),
        Err(status) => status,
    };
    FeatureAnswer {
        packet: Some(packet),
        status,
    }
}

#[cfg(test)]
mod tests;
