//! The framework calls of the requests a driver answers from its own data
//! (`amtptp_core::io::requests`): [`Requests`] makes each of them on a request the driver owns.
//! A driver's implementation of the traits forwards to it and adds its trace.

use core::slice;

use amtptp_core::hid::feature::{GetFeaturePacket, SetFeaturePacket};
use amtptp_core::io::requests::{HidRequests, RequestOutput};
use wdk_sys::{NTSTATUS, ULONG_PTR, WDFMEMORY, call_unsafe_wdf_function_binding};

use crate::handle::WdfHandle;
use crate::hid::{self, XferPacket};
use crate::ntstatus::{STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_DEVICE_STATE};
use crate::pipeline::{MemoryHandle, RequestHandle};

/// The calls on a request that the driver owns and has not completed.
#[derive(Debug)]
pub struct Requests {
    _private: (),
}

impl Requests {
    /// The calls, for requests that keep the contract below.
    ///
    /// # Safety
    /// Every request passed to a method is a live request the driver owns and does not complete
    /// before the method returns or while the slice it returns is used, at IRQL <= `DISPATCH_LEVEL`.
    /// A feature request is one from HIDCLASS, whose `Irp->UserBuffer` is NULL or the address of a
    /// `HID_XFER_PACKET` ([`XferPacket::read`]).
    #[must_use]
    pub const unsafe fn new() -> Self {
        Self { _private: () }
    }
}

impl RequestOutput for Requests {
    type Request = RequestHandle;
    type Memory = MemoryHandle;

    fn retrieve_output_memory(&mut self, request: RequestHandle) -> Result<MemoryHandle, NTSTATUS> {
        // SAFETY: a live request the driver owns (`new`).
        let memory = unsafe { hid::retrieve_output_memory(request.get()) }?;
        if memory.is_null() {
            // Unreachable: success always returns a memory object.
            return Err(STATUS_INVALID_DEVICE_STATE);
        }
        Ok(WdfHandle::new(memory))
    }

    fn copy_to_memory(&mut self, memory: MemoryHandle, bytes: &[u8]) -> NTSTATUS {
        let memory: WDFMEMORY = memory.get();
        // SAFETY: the output memory of a request that is still pending (`new`): HIDCLASS's
        // buffer, which bytes the driver holds cannot overlap.
        unsafe { hid::copy_to_output_memory(memory, bytes) }
    }

    fn set_information(&mut self, request: RequestHandle, information: usize) {
        // Lossless: both are 64 bits wide on the driver targets.
        let information = information as ULONG_PTR;
        // SAFETY: a request the driver owns and has not completed (`new`).
        unsafe {
            call_unsafe_wdf_function_binding!(WdfRequestSetInformation, request.get(), information);
        }
    }
}

impl HidRequests for Requests {
    fn retrieve_output_buffer(
        &mut self,
        request: RequestHandle,
        minimum_length: usize,
    ) -> Result<&mut [u8], NTSTATUS> {
        // SAFETY: a live request the driver owns (`new`).
        let (buffer, _) = unsafe { hid::retrieve_output_buffer(request.get(), minimum_length) }?;
        if buffer.is_null() {
            // Unreachable: KMDF does not return success with a NULL buffer for a non-zero minimum
            // length; the C drivers would write through it.
            return Err(STATUS_INVALID_DEVICE_REQUEST);
        }
        // SAFETY: on success the buffer holds at least `minimum_length` bytes and belongs to the
        // request until it is completed, which the caller does not do while the slice is used
        // (`new`); nothing else references that memory meanwhile.
        Ok(unsafe { slice::from_raw_parts_mut(buffer, minimum_length) })
    }

    fn get_feature_packet(&mut self, request: RequestHandle) -> Option<GetFeaturePacket> {
        // SAFETY: a feature request from HIDCLASS the driver owns (`new`); the packet is used here
        // only.
        let packet = unsafe { XferPacket::read(request.get()) }.ok()?;
        Some(packet.get_packet())
    }

    fn write_feature_report(&mut self, request: RequestHandle, report: &[u8]) -> bool {
        // SAFETY: as in `get_feature_packet`.
        unsafe { XferPacket::read(request.get()) }
            .is_ok_and(|mut packet| packet.write_report(report))
    }

    fn set_feature_packet(&mut self, request: RequestHandle) -> Option<SetFeaturePacket> {
        // SAFETY: as in `get_feature_packet`.
        let packet = unsafe { XferPacket::read(request.get()) }.ok()?;
        Some(packet.set_packet())
    }
}
