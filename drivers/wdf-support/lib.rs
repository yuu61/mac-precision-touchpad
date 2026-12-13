//! WDF glue shared by the AmtPtp drivers.
//!
//! Built against the KMDF 1.31 bindings in the driver workspace.
//!
//! Contents:
//! - [`init`]: Rust equivalents of the `FORCEINLINE` `WDF_*_INIT` helpers and
//!   `WDF_REL_TIMEOUT_IN_*` (bindgen does not emit inline functions, so wdk-sys
//!   has none of them). The initializers match the WDK for a fixed KMDF version.
//! - [`context`] + [`declare_context_type!`]: `WDF_DECLARE_CONTEXT_TYPE_WITH_NAME`, for `Sync`
//!   context types only.
//! - [`device`]: the one-shot timers and the lookaside list a driver parents to its device, and
//!   [`device::fail_and_restart`].
//! - [`driver`]: [`driver::create_driver`], the `WdfDriverCreate` of every `DriverEntry`.
//! - [`handle`]: [`handle::WdfHandle`] and [`handle::ContextPtr`], the `Sync` forms of the WDF handles
//!   and context pointers a context stores.
//! - [`request`]: [`request::Request`], an owned `WDFREQUEST` that is completed,
//!   forwarded or explicitly released exactly once.
//! - [`sync`]: [`sync::SpinLocked`], a value guarded by a `WDFSPINLOCK`, and [`sync::WaitLock`], a
//!   `WDFWAITLOCK` for `PASSIVE_LEVEL` sequences.
//! - [`pipeline`]: the framework calls of the read pipeline (`amtptp_core::io::pipeline`): parked
//!   upper reads, driver-created lower reads and their completion routine.
//! - [`hid`]: HID minidriver helpers: output buffers, the `HID_XFER_PACKET` of a feature request
//!   (`Irp->UserBuffer`), and the default and read queue setup.
//! - [`requests`]: the framework calls of the requests a driver answers from its own data
//!   (`amtptp_core::io::requests`).
//! - [`time`]: the performance counter.
//! - [`ntstatus`]: the NTSTATUS values the C drivers use, re-exported from
//!   wdk-sys (which already defines all of them for KMDF) with
//!   compile-time checks against `ntstatus.h`.
//!
//! Everything here is `no_std` and allocation-free, so it is usable from the
//! kernel-mode drivers (which must not use `alloc`).
#![no_std]
#![deny(
    unsafe_op_in_unsafe_fn,
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

#[cfg(not(driver_model__driver_type = "KMDF"))]
compile_error!(
    "wdf-support must be built inside a KMDF driver workspace (drivers): \
     no [workspace.metadata.wdk.driver-model] was found"
);

pub mod context;
pub mod device;
pub mod driver;
pub mod handle;
pub mod hid;
pub mod init;
pub mod ntstatus;
pub mod pipeline;
pub mod request;
pub mod requests;
pub mod sync;
pub mod time;

#[doc(hidden)]
pub mod __private;
