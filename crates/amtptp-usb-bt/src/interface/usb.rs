//! Hardware-independent logic of the `AmtPtpDeviceUsbKm` (KMDF, Wellspring, T2 and USB Magic Trackpad 2) driver.
//!
//! The driver is a KMDF lower filter under `mshidkmdf` that acts as the HID minidriver of the trackpad's
//! USB interface (`MI_01` on Wellspring laptops and the Magic Trackpad 2, `MI_02` on the T2
//! keyboard/trackpad), as the C driver (`src/AmtPtpDeviceUsbKm`) did. Everything it does that does not
//! need WDF is here, as pure functions or as sequences over small traits the WDF glue implements:
//!
//! - [`config`]: `Bcm5974ConfigTable` and the PID lookup (unknown PIDs get the 0xFFFF fallback row).
//! - [`state`]: the shared per-device state (the non-handle part of `DEVICE_CONTEXT`), all atomics.
//! - [`hid`]: report/HID descriptors, device attributes, the internal-IOCTL routing and the synchronous
//!   descriptor/attribute handlers.
//! - [`feature`]: `GET_FEATURE` / `SET_FEATURE` (`HID_XFER_PACKET`) handling.
//! - [`wellspring`]: the wellspring mode switch (two HID class control transfers) over
//!   [`wellspring::ControlTransfer`].
//! - [`input`]: reader packet → 50-byte PTP input report and `ScanTime`.
//! - [`reader`]: the reader's completion and the parked `READ_REPORT`s, over [`reader::ReaderIo`] and
//!   the read pipeline of `amtptp_core::hid::pipeline`.
//! - [`lifecycle`]: `PrepareHardware` / `D0Entry` / `D0Exit` sequencing over [`lifecycle::UsbHardware`], the
//!   readers-failed and `EvtIoStop` decisions, and the queue and reader configuration.
//! - [`status`]: the NTSTATUS values and the [`status::Completion`] (status + Information) type.
//! - [`output`]: the request output buffer as written by `WdfMemoryCopyFromBuffer` ([`output::OutputMemory`]).
//!
//! The Rust port originally preserved observable C behaviors such as wLength 4, `DATA_ERROR` for 6+
//! fingers, and Information 0 for `GET/SET_FEATURE`. The reporting code now uses the PTP Scan Time
//! units and returns the complete HQA feature report.
//!
//! # How the driver uses this
//!
//! The device context holds the WDF handles (USB device, interface, pipe handles, `InputQueue`) and one
//! [`state::DeviceState`]:
//!
//! - **`EvtDriverDeviceAdd`**: `WdfFdoInitSetFilter`; PnP callbacks PrepareHardware/D0Entry/D0Exit only;
//!   `WdfDeviceCreate` with the context, `ptr.write(DeviceState::new())`, then
//!   [`state::DeviceState::on_device_create`], the recovery work item and three queues: the parallel
//!   default queue, the manual `InputQueue` of pended `READ_REPORT`s, and a parallel passive-level queue
//!   (not power-managed) for the requests that send synchronous USB transfers (`GET_STRING`,
//!   `SET_FEATURE`). Return the first failure. (Do not call `WdfPdoInitAllowForwardingRequestToParent`:
//!   spec B12.)
//! - **`EvtDevicePrepareHardware` / `EvtDeviceD0Entry` / `EvtDeviceD0Exit`**: implement
//!   [`lifecycle::UsbHardware`] (+ [`wellspring::ControlTransfer`]) on a small per-call struct that wraps
//!   the device's WDF handles, then return [`lifecycle::prepare_hardware`], [`lifecycle::d0_entry`] or
//!   [`lifecycle::d0_exit`].
//! - **`EvtIoInternalDeviceControl`** (default queue): `match` [`hid::route_internal_ioctl`]:
//!   - descriptor / report descriptor: `WdfRequestRetrieveOutputMemory` → `WDFMEMORY` wrapper implementing
//!     [`output::OutputMemory`] with `WdfMemoryCopyFromBuffer` (or `Err(status)`) →
//!     [`hid::get_hid_descriptor_to`] / [`hid::get_report_descriptor_to`];
//!   - attributes: `WdfRequestRetrieveOutputBuffer(.., 32, ..)` → [`hid::get_device_attributes`] with
//!     [`state::DeviceState::usb_device_ids`];
//!   - strings: query the USB descriptor in the requested language and include the NUL terminator;
//!   - `READ_REPORT`: `amtptp_core::hid::pipeline::park_upper_read`
//!     (`WdfRequestForwardToIoQueue(InputQueue)`; a read the queue refuses is completed with that status);
//!   - `GET/SET_FEATURE`: [`feature::get_feature`] / [`feature::set_feature`] with the request's
//!     Output/InputBufferLength and a closure that reads `Irp->UserBuffer` as `HID_XFER_PACKET`;
//!   - otherwise [`hid::not_supported`].
//!
//!   Complete every non-pending request like the C: `WdfRequestSetInformation(information)` only when
//!   `information` is non-zero (the C calls it exactly on those paths), then `WdfRequestComplete(status)`.
//!   (`WdfRequestCompleteWithInformation(status, 0)` would overwrite an incoming non-zero Information
//!   that the C leaves in place.)
//! - **Continuous reader completion** (≤ `DISPATCH_LEVEL`): [`reader::interrupt_packet`]. The mode-recovery
//!   work item is [`reader::mode_recovery_work_item`], and `D0Exit` ends with [`reader::reader_stopped`].
//! - **`EvtUsbTargetPipeReadersFailed`**: apply the restart, stop, or device failure decision from
//!   [`lifecycle::on_readers_failed`].
//! - **`EvtIoStop`**: [`lifecycle::io_stop`] (nothing to do).
//!
//! Scan Time uses the counter sampled in the reader callback and the frequency cached at D0 entry.

pub use crate::application::usb::{lifecycle, state, wellspring};
pub use crate::infrastructure::usb as config;
pub mod feature;
pub mod hid;
pub mod input;
pub mod output;
pub mod reader;
pub mod status;
