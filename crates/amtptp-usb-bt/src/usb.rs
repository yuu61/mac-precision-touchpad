//! Hardware-independent logic of the `AmtPtpDeviceUsbKm` (KMDF, Wellspring, T2 and USB Magic Trackpad 2) driver.
//!
//! The driver is a KMDF lower filter under `mshidkmdf` that acts as the HID minidriver of the trackpad's
//! USB interface (`MI_01` on Wellspring laptops and the Magic Trackpad 2, `MI_02` on the T2
//! keyboard/trackpad), as the C driver (`src/AmtPtpDeviceUsbKm`) did. Everything it does that does not
//! need WDF is here, as pure functions or as sequences over small traits the WDF glue implements:
//!
//! - [`config`]: `Bcm5974ConfigTable` and the PID lookup (unknown PIDs get the 0xFFFF fallback row).
//! - [`state`]: the shared per-device state (the non-handle part of `DEVICE_CONTEXT`), all atomics.
//! - [`dispatch`]: the internal-IOCTL dispatchers of the default and passive-level queues, over
//!   [`dispatch::UsbRequests`] and the shared handlers of `amtptp_core::io::requests`.
//! - [`hid`]: the HID descriptor, the report descriptors, the device attributes and the USB strings.
//! - [`feature`]: what a `SET_FEATURE` changes (the input mode switch, the selective reporting).
//! - [`wellspring`]: the wellspring mode switch (two HID class control transfers) over
//!   [`wellspring::ControlTransfer`].
//! - [`input`]: reader packet → 50-byte PTP input report and `ScanTime`.
//! - [`reader`]: the reader's completion and the parked `READ_REPORT`s, over [`reader::ReaderIo`] and
//!   the read pipeline of `amtptp_core::io::pipeline`.
//! - [`lifecycle`]: `PrepareHardware` / `D0Entry` / `D0Exit` sequencing over [`lifecycle::UsbHardware`], the
//!   readers-failed and `EvtIoStop` decisions, and the reader configuration.
//! - [`mode`]: the report mode the host asked for, the one the trackpad is in, and whether the device
//!   is in D0.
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
//!   [`lifecycle::d0_exit`]. `D0Entry` and `D0Exit` also take the reader's calls ([`reader::ReaderIo`]).
//! - **`EvtIoInternalDeviceControl`** (default queue): [`dispatch::dispatch_internal_ioctl`] with
//!   the request's `OutputBufferLength`; the passive-level queue's:
//!   [`dispatch::dispatch_passive_ioctl`] with its `InputBufferLength` and the USB device's
//!   [`wellspring::ControlTransfer`]. Both run on the reader's calls ([`reader::ReaderIo`],
//!   `READ_REPORT` parks on the `InputQueue`) plus [`dispatch::UsbRequests`] and
//!   `amtptp_core::io::requests::HidRequests`, and complete or hand on the request exactly once;
//!   the glue traces what they return. `WdfRequestSetInformation` is called only on the paths
//!   that set a non-zero `Information` (descriptors, attributes, a `GET_FEATURE` reply, a
//!   string), as in C: `WdfRequestCompleteWithInformation(status, 0)` would overwrite an incoming
//!   non-zero Information that the C leaves in place.
//! - **Continuous reader completion** (≤ `DISPATCH_LEVEL`): [`reader::interrupt_packet`]. The mode-recovery
//!   work item is [`reader::mode_recovery_work_item`], and the mode-retry timer
//!   [`reader::mode_retry_timer`].
//! - **`EvtUsbTargetPipeReadersFailed`**: [`lifecycle::on_readers_failed`], which starts the reader
//!   watchdog or fails the device; return `TRUE` for [`lifecycle::ReaderFailureAction::Restart`]. The
//!   watchdog's callback is [`lifecycle::reader_watchdog`].
//! - **`EvtIoStop`**: [`lifecycle::io_stop`] (nothing to do).
//!
//! Scan Time uses the counter sampled in the reader callback and the frequency cached at D0 entry.

pub mod config;
pub mod dispatch;
pub mod feature;
pub mod hid;
pub mod input;
pub mod lifecycle;
pub mod mode;
pub mod reader;
pub mod state;
pub mod wellspring;
