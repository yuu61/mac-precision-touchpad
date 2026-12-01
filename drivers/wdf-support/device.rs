//! Framework objects whose parent is a device, and reporting a device failure.
//!
//! Every driver creates its timers and its lookaside list with the device as the parent object, so
//! the framework deletes them with the device and nothing else has to.

use core::ptr::null_mut;

use wdk_sys::{
    _POOL_TYPE, _WDF_DEVICE_FAILED_ACTION, _WDF_EXECUTION_LEVEL, NT_SUCCESS, NTSTATUS,
    PFN_WDF_TIMER, ULONG, WDF_NO_OBJECT_ATTRIBUTES, WDFDEVICE, WDFLOOKASIDE, WDFTIMER,
    call_unsafe_wdf_function_binding,
};

use crate::init::{object_attributes_init, timer_config_init};

/// Where the callback of a timer runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerLevel {
    /// `WdfExecutionLevelPassive`: at `PASSIVE_LEVEL`, so the callback may wait (a synchronous send).
    Passive,
    /// The execution level the device gives its children (the attributes' default).
    Device,
}

/// `WdfTimerCreate`: a one-shot timer (`Period` 0) without automatic serialization, whose callback
/// runs at `level` and whose parent is `device`.
///
/// Automatic serialization is off because none of the drivers sets a synchronization scope, where
/// it does nothing, and because with a passive timer under a device whose execution level is
/// `DISPATCH_LEVEL` it can make the creation fail (`STATUS_WDF_INCOMPATIBLE_EXECUTION_LEVEL`).
///
/// # Safety
/// `device` is a live device, and the caller runs at `PASSIVE_LEVEL`.
///
/// # Errors
/// The status of a failed `WdfTimerCreate`.
pub unsafe fn create_one_shot_timer(
    device: WDFDEVICE,
    callback: PFN_WDF_TIMER,
    level: TimerLevel,
) -> Result<WDFTIMER, NTSTATUS> {
    let mut config = timer_config_init(callback);
    config.Period = 0;
    config.AutomaticSerialization = 0;
    let mut attributes = object_attributes_init();
    attributes.ParentObject = device.cast();
    if level == TimerLevel::Passive {
        attributes.ExecutionLevel = _WDF_EXECUTION_LEVEL::WdfExecutionLevelPassive;
    }
    let mut timer: WDFTIMER = null_mut();
    // SAFETY: initialized configuration and attributes whose parent is the live device (caller's
    // contract); `timer` is a valid out pointer; PASSIVE_LEVEL (caller's contract).
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfTimerCreate,
            &raw mut config,
            &raw mut attributes,
            &raw mut timer
        )
    };
    if NT_SUCCESS(status) {
        Ok(timer)
    } else {
        Err(status)
    }
}

/// `WdfLookasideListCreate`: a list of `buffer_len`-byte `NonPagedPoolNx` buffers tagged `pool_tag`,
/// whose parent is `device`. The memory objects it hands out have no attributes of their own.
///
/// # Safety
/// `device` is a live device, and the caller runs at `PASSIVE_LEVEL`.
///
/// # Errors
/// The status of a failed `WdfLookasideListCreate`.
pub unsafe fn create_lookaside(
    device: WDFDEVICE,
    buffer_len: usize,
    pool_tag: ULONG,
) -> Result<WDFLOOKASIDE, NTSTATUS> {
    let mut attributes = object_attributes_init();
    attributes.ParentObject = device.cast();
    let mut lookaside: WDFLOOKASIDE = null_mut();
    // SAFETY: initialized attributes whose parent is the live device (caller's contract); no memory
    // attributes; `lookaside` is a valid out pointer; PASSIVE_LEVEL (caller's contract).
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfLookasideListCreate,
            &raw mut attributes,
            buffer_len,
            _POOL_TYPE::NonPagedPoolNx,
            WDF_NO_OBJECT_ATTRIBUTES,
            pool_tag,
            &raw mut lookaside
        )
    };
    if NT_SUCCESS(status) {
        Ok(lookaside)
    } else {
        Err(status)
    }
}

/// `WdfDeviceSetFailed(device, WdfDeviceFailedAttemptRestart)`: the framework tears the device's
/// stack down and tries to start it again. After a few failed restarts in a short time it stops
/// trying (Microsoft Learn, "Reporting Device Failures").
///
/// # Safety
/// `device` is a live device; the caller runs at IRQL <= `DISPATCH_LEVEL`.
pub unsafe fn fail_and_restart(device: WDFDEVICE) {
    // SAFETY: live device and IRQL <= DISPATCH_LEVEL (caller's contract).
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfDeviceSetFailed,
            device,
            _WDF_DEVICE_FAILED_ACTION::WdfDeviceFailedAttemptRestart
        );
    }
}
