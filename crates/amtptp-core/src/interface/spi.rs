//! Hardware-independent logic of the `AmtPtpDeviceSpiKm` (KMDF, SPI) driver.
//!
//! `AmtPtpDeviceSpiKm` is a KMDF **lower filter** under `mshidkmdf.sys` on Apple's SPI HID child
//! (`SPI\VID_05ac&PID_xxxx&MI_02`). It answers the HID-minidriver internal IOCTLs itself, with a synthetic
//! identity (VID 0x8910 and its own Precision Touchpad report descriptor). Each upstream
//! `IOCTL_HID_READ_REPORT` is queued and triggers one lower read if it arrives while the device is
//! `D0ActiveAndConfigured` ([`session::SpiSession::is_configured`]); reads queued while unconfigured get
//! their lower reads when the device becomes configured ([`session::SpiSession::backlog_reads`]).
//! Suspending the device stops the timers and cancels the lower reads in flight, whose completions are
//! then dropped ([`session`]). Apple's multitouch packet
//! is converted into a 30-byte PTP input report. This crate holds everything that does not need WDF; the
//! driver crate (`drivers/interface/spi`) is the glue.
//!
//! Modules:
//! - [`status`]: the `NTSTATUS` values (`NtStatus = i32`, same representation as `wdk_sys::NTSTATUS`).
//! - [`device`]: `SpiTrackpadConfigTable`, the PID-to-family switch, `REPORT_TYPE` and the
//!   `PrepareHardware` logic ([`device::DeviceConfig`]).
//! - [`descriptors`]: HID descriptor, the 8 report descriptors and `HID_DEVICE_ATTRIBUTES`.
//! - [`ioctl`]: internal-IOCTL routing.
//! - [`feature`]: the `GET/SET_FEATURE` handlers.
//! - [`input`]: packet parsing, `ScanTime` arithmetic and report construction.
//! - [`runtime`]: the state every callback reads without the pipeline lock: the reporting clock and the
//!   PTP flags (atomics).
//! - [`session`]: the state under the pipeline lock: the power phase (`DeviceStatus`) with the budgets
//!   of the mode-recovery and read-retry timers.
//! - [`io`]: the callbacks of the read path and of power management, over the framework calls of
//!   [`io::SpiIo`].
//! - [`wire`]: the bytes and parameters of the requests sent to the lower device, and `AddDevice` constants.
//!
//! Behavior follows the C driver at commit 2edb0f2 byte for byte (policy P1), except for the P2 fixes
//! recorded in `docs/rust-port/spikm.md` (zeroed input reports, packet bytes past the lower length read as
//! 0, no out-of-bounds read in `SET_FEATURE` 0x06, zero-initialized registry value, atomics) and the
//! stop/resume fixes (SPI-B12/B13/B14). The fixtures under `tests/spi/fixtures/` (produced by running the real
//! C code) are replayed by the integration tests.
//!
//! # How the driver uses this
//!
//! The device context holds a [`device::SharedDeviceConfig`] (per-field atomics; written only in
//! `PrepareHardware`, which runs again on every restart while reads may still complete, so readers take a
//! [`device::SharedDeviceConfig::load`] snapshot), a [`runtime::DeviceRuntime`] (atomics; shared by every
//! callback) and a [`crate::hid::pipeline::ReadPipeline`] with a [`session::SpiSession`] behind a
//! `WDFSPINLOCK`, plus the WDF handles.
//!
//! The callbacks of the read path and of power management are the functions of [`io`]. The driver crate
//! implements [`io::SpiIo`] with one framework call per method and calls them; nothing about their order
//! is left to the driver crate. What remains there:
//!
//! **`AddDevice`** (`WdfFdoInitSetFilter`; no `WdfPdoInitAllowForwardingRequestToParent`): the lookaside list
//! uses [`wire::LOWER_READ_BUFFER_LEN`] and [`wire::POOL_TAG`] (parent: the device); the passive-level
//! one-shot timers have period [`runtime::RECOVERY_TIMER_PERIOD`]; no local I/O target gives
//! [`wire::NO_IO_TARGET_STATUS`]; the context starts as [`runtime::DeviceRuntime::new`],
//! [`session::SpiSession::new`] and [`device::SharedDeviceConfig::new`].
//!
//! **`PrepareHardware`**:
//! 1. Send [`wire::LOWER_ATTRIBUTES_IOCTL`] synchronously with a zeroed [`wire::LOWER_ATTRIBUTES_LEN`]-byte
//!    output buffer, then `config = shared.load(); r = config.identify(status, &buf); shared.store(&config)`
//!    (the IDs are stored even when the lookup fails). On `Err(s)` return `s` (no registry access).
//!    Otherwise `runtime.ptp_settings().reset_selective_reporting()`.
//! 2. Open the driver's Parameters key ([`device::PARAMETERS_KEY_ACCESS`]); if that fails use `None`, else
//!    query [`device::DESIRED_REPORT_TYPE_VALUE_NAME`] into a **zeroed** 4-byte buffer and use
//!    [`device::desired_report_type_value`] with `query_status` and `buf`, then close the key.
//!    `config.apply_desired_report_type(value)`, `shared.store(&config)` and return `STATUS_SUCCESS`.
//!
//! **`EvtIoInternalDeviceControl`** dispatches according to [`ioctl::classify_internal_ioctl`].
//! - `GetDeviceDescriptor` / `GetReportDescriptor`: `WdfRequestRetrieveOutputMemory` (fail: complete with
//!   it), then call [`descriptors::hid_descriptor_for`] or [`descriptors::report_descriptor_for`]
//!   with `&config`.
//!   `Ok(bytes)`: `WdfMemoryCopyFromBuffer(mem, 0, bytes)` (fail: complete with it), Information =
//!   `bytes.len()`; `Err(s)`: complete with `s`.
//! - `GetDeviceAttributes`: `WdfRequestRetrieveOutputBuffer(32)`, then
//!   get [`descriptors::device_attributes`] for `&config` and write them to `buf`
//!   (32 bytes including zeroed reserved fields).
//!   Information = [`descriptors::DEVICE_ATTRIBUTES_INFORMATION`].
//! - `GetFeature` / `SetFeature`: see the [`feature`] module docs (Information always 0); `SetFeature`
//!   goes through [`io::set_feature`].
//! - `GetString`: format with the current type and send-and-forget to the lower target; on send failure
//!   complete with `WdfRequestGetStatus`.
//! - `ReadReport`: [`io::read_report`].
//! - `NotSupported`: complete with [`ioctl::NOT_SUPPORTED_STATUS`].

pub mod descriptors;
pub mod device;
pub mod feature;
pub mod input;
pub mod io;
pub mod ioctl;
pub mod runtime;
pub mod session;
pub mod status;
pub mod wire;
