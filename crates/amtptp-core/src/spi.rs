//! Hardware-independent logic of the `AmtPtpDeviceSpiKm` (KMDF, SPI) driver.
//!
//! `AmtPtpDeviceSpiKm` is a KMDF **lower filter** under `mshidkmdf.sys` on Apple's SPI HID child
//! (`SPI\VID_05ac&PID_xxxx&MI_02`). It answers the HID-minidriver internal IOCTLs itself, with a synthetic
//! identity (VID 0x8910 and its own Precision Touchpad report descriptor). Each upstream
//! `IOCTL_HID_READ_REPORT` is queued and triggers one lower read if it arrives while the device is
//! `D0ActiveAndConfigured` ([`session::SpiSession::is_configured`]); reads queued while unconfigured get
//! their lower reads when the device becomes configured ([`io::issue_backlog_reads`]).
//! Suspending the device stops the timers and cancels the lower reads in flight, whose completions are
//! then dropped ([`session`]). Apple's multitouch packet
//! is converted into a 30-byte PTP input report. This crate holds everything that does not need WDF; the
//! driver crate (`drivers/spi`) is the glue.
//!
//! Modules:
//! - [`device`]: `SpiTrackpadConfigTable`, the PID-to-family switch, `REPORT_TYPE` and the
//!   `PrepareHardware` logic ([`device::DeviceConfig`]).
//! - [`descriptors`]: HID descriptor, the 8 report descriptors and `HID_DEVICE_ATTRIBUTES`.
//! - [`input`]: packet parsing, `ScanTime` arithmetic and report construction.
//! - [`runtime`]: the state every callback reads without the pipeline lock: the reporting clock and the
//!   PTP flags (atomics).
//! - [`session`]: the state under the pipeline lock: the power phase (`DeviceStatus`) with the budgets
//!   of the mode-recovery and read-retry timers.
//! - [`io`]: the internal-IOCTL dispatcher and the callbacks of the read path and of power
//!   management, over the framework calls of [`io::SpiIo`] and [`crate::io::requests`].
//! - [`wire`]: the bytes and parameters of the requests sent to the lower device, and `AddDevice` constants.
//!
//! Behavior follows the C driver at commit 2edb0f2 (policy P1) except where `docs/rust-port/spikm.md`
//! records a difference: its `SPI-B*` decisions and `SPI-X*` additions, such as the P2 fixes, the
//! stop/resume fixes (SPI-B12/B13/B14), the contact tracking and the 496-byte report descriptor
//! without C's settings collection. The fixtures under `tests/spi/fixtures/` (produced by running the
//! real C code) are replayed by the integration tests.
//!
//! # How the driver uses this
//!
//! The device context holds a [`device::SharedDeviceConfig`] (two atomic words; written only in
//! `PrepareHardware`, which runs again on every restart while reads may still complete, so readers take a
//! [`device::SharedDeviceConfig::load`] snapshot), a [`runtime::DeviceRuntime`] (atomics; shared by every
//! callback) and a [`crate::io::pipeline::ReadPipeline`] with a [`session::SpiSession`] behind a
//! `WDFSPINLOCK`, plus the WDF handles.
//!
//! `PrepareHardware`, the callbacks of the read path and those of power management are the functions of
//! [`io`]. The driver crate implements [`io::SpiIo`] with one framework call per method (the registry
//! read is three: open, query, close) and calls them; nothing about their order is left to the driver
//! crate. What remains there:
//!
//! **`AddDevice`** (`WdfFdoInitSetFilter`; no `WdfPdoInitAllowForwardingRequestToParent`): the lookaside list
//! uses [`wire::LOWER_READ_BUFFER_LEN`] and [`wire::POOL_TAG`] (parent: the device); the passive-level
//! one-shot timers have period [`runtime::RECOVERY_TIMER_PERIOD`]; no local I/O target gives
//! [`wire::NO_IO_TARGET_STATUS`]; the context starts as [`runtime::DeviceRuntime::new`],
//! [`session::SpiSession::new`] and [`device::SharedDeviceConfig::new`].
//!
//! **`EvtIoInternalDeviceControl`** is [`io::dispatch_internal_ioctl`]: the descriptor, attribute
//! and feature requests are answered by the shared handlers of [`crate::io::requests`] (the driver
//! implements [`crate::io::requests::HidRequests`]), `GetString` goes to the lower target
//! ([`io::SpiIo::forward_to_lower`]: format with the current type and send-and-forget; on a send
//! failure complete with `WdfRequestGetStatus`), and `ReadReport` to [`io::read_report`]. The
//! driver traces what it returns ([`io::Dispatched`]).

pub mod descriptors;
pub mod device;
pub mod input;
pub mod io;
pub mod runtime;
pub mod session;
pub mod wire;
