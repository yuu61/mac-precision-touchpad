//! KMDF HID minidriver helpers for request buffers and queue setup.

use core::marker::PhantomData;
use core::ptr::{copy_nonoverlapping, null_mut};

use wdk_sys::{
    _WDF_IO_QUEUE_DISPATCH_TYPE, _WDF_TRI_STATE, HID_XFER_PACKET, NTSTATUS,
    PFN_WDF_IO_QUEUE_IO_INTERNAL_DEVICE_CONTROL, PFN_WDF_IO_QUEUE_IO_STOP, PVOID,
    WDF_IO_QUEUE_CONFIG, WDF_OBJECT_ATTRIBUTES, WDFDEVICE, WDFMEMORY, WDFQUEUE, WDFREQUEST,
    call_unsafe_wdf_function_binding,
};

use amtptp_core::hid::feature::{GetFeaturePacket, SET_FEATURE_READ_LEN, SetFeaturePacket};
use amtptp_core::hid::hidport::{HID_XFER_PACKET_LEN, check_xfer_packet};
use amtptp_core::hid::ioctl::{IOCTL_HID_GET_FEATURE, IOCTL_HID_SET_FEATURE};

use crate::init::{
    io_queue_config_init, io_queue_config_init_default_queue, request_parameters_init,
};
use crate::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_REQUEST};

// The host crates parse and build transfer packets with this length; one check for all drivers.
const _: () = assert!(size_of::<HID_XFER_PACKET>() == HID_XFER_PACKET_LEN);

/// Retrieves the WDF output memory for a descriptor or report.
///
/// # Safety
/// The caller must own the live request and use the memory only while the request remains pending,
/// at an IRQL allowed by `WdfRequestRetrieveOutputMemory`.
///
/// # Errors
/// Returns the failure status from WDF.
pub unsafe fn retrieve_output_memory(request: WDFREQUEST) -> Result<WDFMEMORY, NTSTATUS> {
    let mut memory: WDFMEMORY = null_mut();
    // SAFETY: the caller owns the request and memory is a writable out parameter.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(WdfRequestRetrieveOutputMemory, request, &raw mut memory)
    };
    if NT_SUCCESS(status) {
        Ok(memory)
    } else {
        Err(status)
    }
}

/// Copies a descriptor or report to offset zero, with WDF's buffer-size check.
///
/// # Safety
/// The caller must hold a valid, writable memory object at an IRQL allowed by
/// `WdfMemoryCopyFromBuffer`. Its destination must not overlap `source`.
#[must_use]
pub unsafe fn copy_to_output_memory(memory: WDFMEMORY, source: &[u8]) -> NTSTATUS {
    // SAFETY: the caller guarantees the destination. WDF reads the valid source slice.
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfMemoryCopyFromBuffer,
            memory,
            0,
            source.as_ptr().cast_mut().cast(),
            source.len()
        )
    }
}

/// Retrieves a request's output buffer and its length, typically for `HID_DEVICE_ATTRIBUTES`.
///
/// # Safety
/// The caller must own the live request and access the buffer only while the request is pending,
/// at an IRQL allowed by `WdfRequestRetrieveOutputBuffer`.
///
/// # Errors
/// Returns the failure status from WDF.
pub unsafe fn retrieve_output_buffer(
    request: WDFREQUEST,
    minimum_length: usize,
) -> Result<(*mut u8, usize), NTSTATUS> {
    let mut buffer = null_mut();
    let mut length = 0;
    // SAFETY: the caller owns the request and both out parameters are writable.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfRequestRetrieveOutputBuffer,
            request,
            minimum_length,
            &raw mut buffer,
            &raw mut length
        )
    };
    if NT_SUCCESS(status) {
        Ok((buffer.cast(), length))
    } else {
        Err(status)
    }
}

/// `WdfRequestWdmGetIrp(Request)->UserBuffer`, the C idiom for the `HID_XFER_PACKET` of a
/// `METHOD_NEITHER` HID IOCTL. Returns null if the framework has no IRP for the request (the C code
/// would dereference NULL there; treating it as a null buffer is the P2 fix).
///
/// # Safety
/// `request` is a live request the driver owns, at IRQL <= `DISPATCH_LEVEL`.
unsafe fn request_user_buffer(request: WDFREQUEST) -> PVOID {
    // SAFETY: valid request handle per the caller contract.
    let irp = unsafe { call_unsafe_wdf_function_binding!(WdfRequestWdmGetIrp, request) };
    if irp.is_null() {
        return null_mut();
    }
    // SAFETY: non-null IRP of a live request (caller contract); plain field read.
    unsafe { (*irp).UserBuffer }
}

/// The `HID_XFER_PACKET` of an `IOCTL_HID_GET_FEATURE` or `IOCTL_HID_SET_FEATURE`, the one place the
/// drivers read it and pass report bytes in or out. Its values go to the rules of
/// [`amtptp_core::hid::feature`] as [`GetFeaturePacket`] or [`SetFeaturePacket`]; no slice of
/// `reportBufferLen` bytes is ever built, and a NULL `reportBuffer` is passed on as such (the rules
/// decide what it means: KM-B16, SPI-X1 and the Bluetooth filter's NULL row).
///
/// `'r` is the time the request stays pending: the packet points into HIDCLASS's buffers.
#[derive(Debug)]
pub struct XferPacket<'r> {
    packet: HID_XFER_PACKET,
    get: bool,
    request: PhantomData<&'r mut HID_XFER_PACKET>,
}

impl XferPacket<'_> {
    /// Reads the packet of a feature request after the checks of
    /// [`amtptp_core::hid::hidport::check_xfer_packet`], in the C drivers' order: the IOCTL buffer
    /// length (`OutputBufferLength` for GET, `InputBufferLength` for SET) must be at least 16, then
    /// `Irp->UserBuffer` must not be NULL. A request without an IRP has no `UserBuffer` (C would
    /// dereference NULL there).
    ///
    /// # Safety
    /// `request` is a live HIDCLASS request the caller owns, at IRQL <= `DISPATCH_LEVEL`. HIDCLASS puts
    /// the address of a kernel `HID_XFER_PACKET` in `Irp->UserBuffer`, whose `reportBuffer` is the
    /// caller's report buffer of `reportBufferLen` bytes (written by a GET, read by a SET), and nothing
    /// else uses it while the packet lives (the HID minidriver contract, trusted as the C drivers trust
    /// it). `'r` ends before the request is completed.
    ///
    /// # Errors
    /// `STATUS_BUFFER_TOO_SMALL` for a short IOCTL buffer, `STATUS_INVALID_DEVICE_REQUEST` for a NULL
    /// `UserBuffer` or a request that is neither GET nor SET feature.
    pub unsafe fn read(request: WDFREQUEST) -> Result<Self, NTSTATUS> {
        let mut parameters = request_parameters_init();
        // SAFETY: the caller's live request; `parameters` is initialized with its size.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestGetParameters,
                request,
                &raw mut parameters
            );
        }
        // SAFETY: an internal device-control request, so `DeviceIoControl` is the active member
        // (plain integer reads).
        let (code, output_length, input_length) = unsafe {
            let ioctl = parameters.Parameters.DeviceIoControl;
            (
                ioctl.IoControlCode,
                ioctl.OutputBufferLength,
                ioctl.InputBufferLength,
            )
        };
        let (get, ioctl_buffer_length) = match code {
            IOCTL_HID_GET_FEATURE => (true, output_length),
            IOCTL_HID_SET_FEATURE => (false, input_length),
            _ => return Err(STATUS_INVALID_DEVICE_REQUEST),
        };
        // SAFETY: the caller's live request; only the field is read.
        let user_buffer = unsafe { request_user_buffer(request) }.cast::<HID_XFER_PACKET>();
        check_xfer_packet(ioctl_buffer_length, !user_buffer.is_null())?;
        // SAFETY: a non-NULL `UserBuffer` of at least 16 bytes (just checked) holding HIDCLASS's
        // packet (caller contract); the read needs no alignment.
        let packet = unsafe { user_buffer.read_unaligned() };
        Ok(Self {
            packet,
            get,
            request: PhantomData,
        })
    }

    /// `reportId`.
    #[must_use]
    pub const fn report_id(&self) -> u8 {
        self.packet.reportId
    }

    /// `reportBufferLen`.
    #[must_use]
    pub const fn report_buffer_len(&self) -> u32 {
        self.packet.reportBufferLen
    }

    /// The packet's values for [`amtptp_core::hid::feature::get_feature`].
    #[must_use]
    pub const fn get_packet(&self) -> GetFeaturePacket {
        GetFeaturePacket {
            report_id: self.report_id(),
            report_buffer_len: self.report_buffer_len(),
            report_buffer_present: !self.packet.reportBuffer.is_null(),
        }
    }

    /// The packet's values for [`amtptp_core::hid::feature::decode_set_feature_packet`]: the first
    /// `min(reportBufferLen, 2)` bytes of `reportBuffer` copied out, none for a NULL `reportBuffer`.
    /// Nothing at or past `reportBufferLen` is read.
    #[must_use]
    pub fn set_packet(&self) -> SetFeaturePacket {
        let report_buffer_len = self.report_buffer_len();
        let report = (!self.packet.reportBuffer.is_null()).then(|| {
            let mut report = [0_u8; SET_FEATURE_READ_LEN];
            let readable = usize::try_from(report_buffer_len)
                .unwrap_or(usize::MAX)
                .min(SET_FEATURE_READ_LEN);
            // SAFETY: `reportBuffer` is readable for `reportBufferLen` bytes until `'r` ends (`read`
            // contract) and `readable` is at most that and at most the local array's length; the
            // bytes are copied out, no reference into the caller's memory is made.
            unsafe {
                copy_nonoverlapping(
                    self.packet.reportBuffer.cast_const(),
                    report.as_mut_ptr(),
                    readable,
                );
            }
            report
        });
        SetFeaturePacket {
            report_id: self.report_id(),
            report_buffer_len,
            report,
        }
    }

    /// Writes `report` to the start of the `reportBuffer` of a `GET_FEATURE`; every other byte stays
    /// untouched, as in C. Returns whether it wrote it: not for a `SET_FEATURE`, a NULL `reportBuffer`
    /// or a `report` longer than `reportBufferLen`.
    pub fn write_report(&mut self, report: &[u8]) -> bool {
        let fits = u64::try_from(report.len())
            .is_ok_and(|length| length <= u64::from(self.report_buffer_len()));
        if !self.get || self.packet.reportBuffer.is_null() || !fits {
            return false;
        }
        // SAFETY: a GET's `reportBuffer` is writable for `reportBufferLen` bytes until `'r` ends
        // (`read` contract), and `report` is no longer than that; the caller's buffer cannot overlap
        // `report`, which the driver owns. No reference to the caller's memory is made.
        unsafe {
            copy_nonoverlapping(report.as_ptr(), self.packet.reportBuffer, report.len());
        }
        true
    }
}

/// Configures the parallel default queue for a HID minidriver.
#[must_use]
pub fn default_queue_config(
    internal_device_control: PFN_WDF_IO_QUEUE_IO_INTERNAL_DEVICE_CONTROL,
    stop: PFN_WDF_IO_QUEUE_IO_STOP,
) -> WDF_IO_QUEUE_CONFIG {
    let mut config =
        io_queue_config_init_default_queue(_WDF_IO_QUEUE_DISPATCH_TYPE::WdfIoQueueDispatchParallel);
    config.EvtIoInternalDeviceControl = internal_device_control;
    config.EvtIoStop = stop;
    config
}

/// Configures the non-power-managed manual queue that holds pending HID reads.
#[must_use]
pub fn read_queue_config() -> WDF_IO_QUEUE_CONFIG {
    let mut config = io_queue_config_init(_WDF_IO_QUEUE_DISPATCH_TYPE::WdfIoQueueDispatchManual);
    config.PowerManaged = _WDF_TRI_STATE::WdfFalse;
    config
}

/// Creates a HID minidriver queue with the given configuration and optional object attributes.
///
/// # Safety
/// `device` is the live device being initialized, `attributes` is null or points to valid WDF object
/// attributes, and `queue` points to writable storage. Call at `PASSIVE_LEVEL`.
#[must_use]
pub unsafe fn create_queue(
    device: WDFDEVICE,
    config: &mut WDF_IO_QUEUE_CONFIG,
    attributes: *mut WDF_OBJECT_ATTRIBUTES,
    queue: *mut WDFQUEUE,
) -> NTSTATUS {
    // SAFETY: the caller guarantees the device, IRQL and pointer validity.
    unsafe {
        call_unsafe_wdf_function_binding!(WdfIoQueueCreate, device, config, attributes, queue)
    }
}
