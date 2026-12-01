//! The framework driver object every driver creates in `DriverEntry`.

use wdk_sys::{
    NTSTATUS, PCUNICODE_STRING, PDRIVER_OBJECT, PFN_WDF_DRIVER_DEVICE_ADD,
    PFN_WDF_OBJECT_CONTEXT_CLEANUP, WDF_NO_HANDLE, WDFDRIVER, call_unsafe_wdf_function_binding,
};

use crate::init::{driver_config_init, object_attributes_init};

/// `WdfDriverCreate` with `device_add` as `EvtDriverDeviceAdd` and `cleanup` as the cleanup callback
/// of the driver object, which runs before the image unloads. The `WDFDRIVER` handle is not
/// returned (`WDF_NO_HANDLE`); a driver that needs it calls `WdfGetDriver`.
///
/// # Safety
/// `driver_object` and `registry_path` are the arguments the I/O manager passed to `DriverEntry`,
/// which calls this once, at `PASSIVE_LEVEL`.
pub unsafe fn create_driver(
    driver_object: PDRIVER_OBJECT,
    registry_path: PCUNICODE_STRING,
    device_add: PFN_WDF_DRIVER_DEVICE_ADD,
    cleanup: PFN_WDF_OBJECT_CONTEXT_CLEANUP,
) -> NTSTATUS {
    let mut attributes = object_attributes_init();
    attributes.EvtCleanupCallback = cleanup;
    let mut config = driver_config_init(device_add);
    // SAFETY: the I/O manager's arguments (caller's contract); `attributes` and `config` are
    // initialized; WDF_NO_HANDLE = do not return the WDFDRIVER handle.
    unsafe {
        call_unsafe_wdf_function_binding!(
            WdfDriverCreate,
            driver_object,
            registry_path,
            &raw mut attributes,
            &raw mut config,
            WDF_NO_HANDLE.cast::<WDFDRIVER>()
        )
    }
}
