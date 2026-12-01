//! NTSTATUS values used by the AmtPtp drivers.
//!
//! wdk-sys 0.5.2 already defines every `STATUS_*` constant (hand-written in its
//! `constants.rs`, unconditionally for KMDF and UMDF), so nothing is defined
//! here. This module re-exports the set the four C drivers use (every
//! `STATUS_*` name in `src/**/*.c|h`, plus a few common ones) and checks the
//! values against `ntstatus.h` (SDK 10.0.28000.0) at compile time.
//!
//! `NT_SUCCESS` is a `const fn` in wdk-sys and is re-exported too.

pub use wdk_sys::{
    NT_SUCCESS, NTSTATUS, STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_CANCELLED,
    STATUS_DATA_ERROR, STATUS_DEVICE_DATA_ERROR, STATUS_DEVICE_NOT_CONNECTED,
    STATUS_INSUFFICIENT_RESOURCES, STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST,
    STATUS_INVALID_DEVICE_STATE, STATUS_INVALID_PARAMETER, STATUS_INVALID_STATE_TRANSITION,
    STATUS_IO_TIMEOUT, STATUS_NOT_FOUND, STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED,
    STATUS_PENDING, STATUS_SUCCESS, STATUS_UNKNOWN_REVISION, STATUS_UNSUCCESSFUL,
};

/// `(NTSTATUS)0x...L` from `ntstatus.h`: the bit pattern reinterpreted as i32.
const fn hex(value: u32) -> NTSTATUS {
    // Same bit pattern as the C cast (NTSTATUS)0xC0000001L.
    value as NTSTATUS
}

const _: () = {
    assert!(STATUS_SUCCESS == hex(0x0000_0000));
    assert!(STATUS_PENDING == hex(0x0000_0103));
    assert!(STATUS_BUFFER_OVERFLOW == hex(0x8000_0005));
    assert!(STATUS_UNSUCCESSFUL == hex(0xC000_0001));
    assert!(STATUS_NOT_IMPLEMENTED == hex(0xC000_0002));
    assert!(STATUS_INVALID_PARAMETER == hex(0xC000_000D));
    assert!(STATUS_INVALID_DEVICE_REQUEST == hex(0xC000_0010));
    assert!(STATUS_BUFFER_TOO_SMALL == hex(0xC000_0023));
    assert!(STATUS_DATA_ERROR == hex(0xC000_003E));
    assert!(STATUS_UNKNOWN_REVISION == hex(0xC000_0058));
    assert!(STATUS_INSUFFICIENT_RESOURCES == hex(0xC000_009A));
    assert!(STATUS_DEVICE_DATA_ERROR == hex(0xC000_009C));
    assert!(STATUS_DEVICE_NOT_CONNECTED == hex(0xC000_009D));
    assert!(STATUS_IO_TIMEOUT == hex(0xC000_00B5));
    assert!(STATUS_NOT_SUPPORTED == hex(0xC000_00BB));
    assert!(STATUS_CANCELLED == hex(0xC000_0120));
    assert!(STATUS_INVALID_DEVICE_STATE == hex(0xC000_0184));
    assert!(STATUS_INVALID_BUFFER_SIZE == hex(0xC000_0206));
    assert!(STATUS_NOT_FOUND == hex(0xC000_0225));
    assert!(STATUS_INVALID_STATE_TRANSITION == hex(0xC000_A003));
};

// The host crates (`amtptp_core::hid::status`) define the statuses they return as plain constants;
// they must be the values the drivers complete requests with.
const _: () = {
    use amtptp_core::hid::status as host;
    assert!(host::STATUS_SUCCESS == wdk_sys::STATUS_SUCCESS);
    assert!(host::STATUS_BUFFER_OVERFLOW == wdk_sys::STATUS_BUFFER_OVERFLOW);
    assert!(host::STATUS_NO_MORE_ENTRIES == wdk_sys::STATUS_NO_MORE_ENTRIES);
    assert!(host::STATUS_UNSUCCESSFUL == wdk_sys::STATUS_UNSUCCESSFUL);
    assert!(host::STATUS_INVALID_PARAMETER == wdk_sys::STATUS_INVALID_PARAMETER);
    assert!(host::STATUS_NO_SUCH_DEVICE == wdk_sys::STATUS_NO_SUCH_DEVICE);
    assert!(host::STATUS_INVALID_DEVICE_REQUEST == wdk_sys::STATUS_INVALID_DEVICE_REQUEST);
    assert!(host::STATUS_BUFFER_TOO_SMALL == wdk_sys::STATUS_BUFFER_TOO_SMALL);
    assert!(host::STATUS_OBJECT_NAME_NOT_FOUND == wdk_sys::STATUS_OBJECT_NAME_NOT_FOUND);
    assert!(host::STATUS_DATA_ERROR == wdk_sys::STATUS_DATA_ERROR);
    assert!(host::STATUS_DELETE_PENDING == wdk_sys::STATUS_DELETE_PENDING);
    assert!(host::STATUS_UNKNOWN_REVISION == wdk_sys::STATUS_UNKNOWN_REVISION);
    assert!(host::STATUS_DEVICE_DATA_ERROR == wdk_sys::STATUS_DEVICE_DATA_ERROR);
    assert!(host::STATUS_DEVICE_NOT_CONNECTED == wdk_sys::STATUS_DEVICE_NOT_CONNECTED);
    assert!(host::STATUS_NOT_SUPPORTED == wdk_sys::STATUS_NOT_SUPPORTED);
    assert!(host::STATUS_CANCELLED == wdk_sys::STATUS_CANCELLED);
    assert!(host::STATUS_INVALID_DEVICE_STATE == wdk_sys::STATUS_INVALID_DEVICE_STATE);
    assert!(host::STATUS_INVALID_BUFFER_SIZE == wdk_sys::STATUS_INVALID_BUFFER_SIZE);
    assert!(host::STATUS_NOT_FOUND == wdk_sys::STATUS_NOT_FOUND);
    assert!(host::STATUS_INVALID_STATE_TRANSITION == wdk_sys::STATUS_INVALID_STATE_TRANSITION);
};
