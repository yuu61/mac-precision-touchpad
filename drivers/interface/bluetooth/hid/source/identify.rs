//! Telling the trackpad's vendor collection apart and reading its strings.

use core::ffi::c_void;
use core::ptr::null_mut;

use amtptp_core::hid::ioctl::{
    IOCTL_HID_GET_MANUFACTURER_STRING, IOCTL_HID_GET_PRODUCT_STRING,
    IOCTL_HID_GET_SERIALNUMBER_STRING,
};
use tracelogging as tlg;
use wdf_support::init::{memory_descriptor_init_buffer, sync_send_options};
use wdf_support::ntstatus::NT_SUCCESS;
use wdk_sys::ntddk::IoGetDevicePropertyData;
use wdk_sys::{
    DEVPROPKEY, DEVPROPTYPE, GUID, PDEVICE_OBJECT, ULONG, ULONG_PTR, WDFDEVICE, WDFIOTARGET,
    call_unsafe_wdf_function_binding,
};

use amtptp_usb_bt::bluetooth::io::source::MAX_LINK_UNITS;

use crate::context::{MAX_STRING_UNITS, SourceStrings, Utf16};
use crate::{KW_DEVICE, PROVIDER};

/// `DEVPKEY_Device_Parent` {4340a6c5-93fa-4706-972c-7b648008a5a7}, 8 (devpkey.h).
static DEVPKEY_DEVICE_PARENT: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID {
        Data1: 0x4340_A6C5,
        Data2: 0x93FA,
        Data3: 0x4706,
        Data4: [0x97, 0x2C, 0x7B, 0x64, 0x80, 0x08, 0xA5, 0xA7],
    },
    pid: 8,
};

/// `LOCALE_NEUTRAL`.
const LOCALE_NEUTRAL: ULONG = 0;

/// The parts of the vendor collection's symbolic link that identify it (compared ASCII
/// case-insensitively): the Bluetooth HID service, the Magic Trackpad 2, collection 3.
const LINK_MARKERS: [&[u8]; 3] = [b"{00001124-", b"_pid&0265&col03#", b"vid&0001004c"];

/// Whether `link` (UTF-16) contains every [`LINK_MARKERS`] entry, ignoring ASCII case.
pub(super) fn is_vendor_collection(link: &[u16]) -> bool {
    LINK_MARKERS.iter().all(|marker| {
        link.windows(marker.len()).any(|window| {
            window.iter().zip(marker.iter()).all(|(&unit, &byte)| {
                u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte))
            })
        })
    })
}

/// Whether the target's collection and this device have the same parent device node (the same
/// Bluetooth HID device). A PDO that cannot be found counts as the same: the link already names the
/// Magic Trackpad 2's collection 3.
///
/// # Safety
/// `PASSIVE_LEVEL`; our live device and an open target.
pub(super) unsafe fn same_trackpad(device: WDFDEVICE, target: WDFIOTARGET) -> bool {
    // SAFETY: our live device and open target.
    let (ours, theirs) = unsafe {
        (
            call_unsafe_wdf_function_binding!(WdfDeviceWdmGetPhysicalDevice, device),
            call_unsafe_wdf_function_binding!(WdfIoTargetWdmGetTargetPhysicalDevice, target),
        )
    };
    if ours.is_null() || theirs.is_null() {
        return true;
    }
    let mut a = [0_u16; MAX_LINK_UNITS];
    let mut b = [0_u16; MAX_LINK_UNITS];
    // SAFETY: PASSIVE_LEVEL; live PDOs; buffers of the given sizes.
    match unsafe { (parent_of(ours, &mut a), parent_of(theirs, &mut b)) } {
        (Some(x), Some(y)) => a.get(..x) == b.get(..y),
        _ => true,
    }
}

/// `DEVPKEY_Device_Parent` of `pdo` into `buffer`; the number of UTF-16 units written.
///
/// # Safety
/// `PASSIVE_LEVEL`; `pdo` is a live PDO.
unsafe fn parent_of(pdo: PDEVICE_OBJECT, buffer: &mut [u16; MAX_LINK_UNITS]) -> Option<usize> {
    let mut required: ULONG = 0;
    let mut kind: DEVPROPTYPE = 0;
    // SAFETY: PASSIVE_LEVEL; live PDO; the buffer holds MAX_LINK_UNITS * 2 bytes.
    let status = unsafe {
        IoGetDevicePropertyData(
            pdo,
            &raw const DEVPKEY_DEVICE_PARENT,
            LOCALE_NEUTRAL,
            0,
            (MAX_LINK_UNITS * 2) as ULONG,
            buffer.as_mut_ptr().cast::<c_void>(),
            &raw mut required,
            &raw mut kind,
        )
    };
    NT_SUCCESS(status).then(|| (required as usize / 2).min(MAX_LINK_UNITS))
}

/// Reads the manufacturer, product and serial-number strings of the open target.
///
/// # Safety
/// `PASSIVE_LEVEL`; an open target.
pub(super) unsafe fn read_strings(target: WDFIOTARGET) -> SourceStrings {
    // SAFETY: forwarded.
    let read = |code| unsafe { read_string(target, code) };
    SourceStrings {
        known: true,
        manufacturer: read(IOCTL_HID_GET_MANUFACTURER_STRING),
        product: read(IOCTL_HID_GET_PRODUCT_STRING),
        serial_number: read(IOCTL_HID_GET_SERIALNUMBER_STRING),
    }
}

/// One string IOCTL (`METHOD_OUT_DIRECT`, a NUL-terminated UTF-16 string); empty on failure.
///
/// # Safety
/// `PASSIVE_LEVEL`; an open target.
unsafe fn read_string(target: WDFIOTARGET, code: ULONG) -> Utf16 {
    let mut out = Utf16::EMPTY;
    let mut descriptor = memory_descriptor_init_buffer(
        out.units.as_mut_ptr().cast::<c_void>(),
        (MAX_STRING_UNITS * 2) as ULONG,
    );
    let mut options = sync_send_options(0);
    let mut returned: ULONG_PTR = 0;
    // SAFETY: PASSIVE_LEVEL; open target; the descriptor covers `out.units`, which outlives the
    // synchronous call (on a timeout the framework waits for the cancelled request).
    let status = unsafe {
        call_unsafe_wdf_function_binding!(
            WdfIoTargetSendIoctlSynchronously,
            target,
            null_mut(),
            code,
            null_mut(),
            &raw mut descriptor,
            &raw mut options,
            &raw mut returned
        )
    };
    if NT_SUCCESS(status) {
        let units = (returned as usize / 2).min(MAX_STRING_UNITS);
        out.len = out
            .units
            .get(..units)
            .and_then(|u| u.iter().position(|&c| c == 0))
            .unwrap_or(units);
    } else {
        tlg::write_event!(
            PROVIDER,
            "SourceStringFailed",
            level(Warning),
            keyword(KW_DEVICE),
            u32_hex("IoControlCode", &code),
            win_ntstatus("Status", &status)
        );
    }
    out
}
