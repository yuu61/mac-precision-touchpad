//! The synthetic HID identity the filter reports upward: report descriptor, HID descriptor and device
//! attributes (Hid.c:6-140, `StaticHidRegistry.h`).
//!
//! The filter has no string table: `IOCTL_HID_GET_STRING` is forwarded to the PDO (spec 5.4).

use amtptp_core::hid::common::DEVICE_VID;
use amtptp_core::hid::descriptor::{REPORT_DESCRIPTOR_U32_ID_LEN, report_descriptor_u32_id};
use amtptp_core::hid::hidport::{HID_DESCRIPTOR_LEN, HID_DESCRIPTOR_U32_ID, HidDeviceAttributes};

use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2_AXES;
use crate::infrastructure::magic_trackpad::HID_PID_MAGIC_TRACKPAD_2;

/// `DEVICE_VERSION` (HidCommon.h:43): the version number reported upward in `HID_DEVICE_ATTRIBUTES`.
pub const DEVICE_VERSION: u16 = 0x0100;

/// `PtpReportDescriptorMagicTrackpad2`: the touchpad TLC plus the Windows configuration TLC, 511 bytes
/// (no user-mode-app TLC). The axes are the Magic Trackpad 2's
/// ([`crate::bcm5974::config::MAGIC_TRACKPAD_2_AXES`], the values `MagicTrackpad2.h` hard-coded:
/// X 7612 / 1600, Y 5065 / 1149), as in the USB driver's descriptor for the same trackpad.
pub static REPORT_DESCRIPTOR: [u8; REPORT_DESCRIPTOR_U32_ID_LEN] =
    report_descriptor_u32_id(MAGIC_TRACKPAD_2_AXES);

/// `PtpDefaultHidDescriptorMagicTrackpad2`: `09 21 00 01 00 01 22 FF 01`.
pub static HID_DESCRIPTOR: [u8; HID_DESCRIPTOR_LEN] = HID_DESCRIPTOR_U32_ID;

const _: () = assert!(REPORT_DESCRIPTOR_U32_ID_LEN == 511);
// C copies `DescriptorList[0].wReportLength` bytes of the report descriptor; it equals its length.
const _: () = assert!(
    u16::from_le_bytes([HID_DESCRIPTOR_U32_ID[7], HID_DESCRIPTOR_U32_ID[8]]) as usize
        == REPORT_DESCRIPTOR_U32_ID_LEN
);

/// The HID descriptor for `IOCTL_HID_GET_DEVICE_DESCRIPTOR`: only product ID 0x0265 has one
/// (Hid.c:28-36). `None` means `STATUS_NOT_SUPPORTED`. The vendor ID is not checked.
#[must_use]
pub fn hid_descriptor_for(product_id: u16) -> Option<&'static [u8]> {
    match product_id {
        HID_PID_MAGIC_TRACKPAD_2 => Some(&HID_DESCRIPTOR),
        _ => None,
    }
}

/// The report descriptor for `IOCTL_HID_GET_REPORT_DESCRIPTOR`: only product ID 0x0265 has one
/// (Hid.c:113-120). `None` means `STATUS_NOT_SUPPORTED`.
#[must_use]
pub fn report_descriptor_for(product_id: u16) -> Option<&'static [u8]> {
    match product_id {
        HID_PID_MAGIC_TRACKPAD_2 => Some(&REPORT_DESCRIPTOR),
        _ => None,
    }
}

/// `IOCTL_HID_GET_DEVICE_ATTRIBUTES` (Hid.c:78-83): the fake vendor ID 0x8910, the **real** product
/// ID and version 0x0100, for any product ID. Write it with [`HidDeviceAttributes::write_to`], which
/// zeroes the reserved fields.
#[must_use]
pub const fn device_attributes(product_id: u16) -> HidDeviceAttributes {
    HidDeviceAttributes {
        vendor_id: DEVICE_VID,
        product_id,
        version_number: DEVICE_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity() {
        assert_eq!(
            HID_DESCRIPTOR,
            [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xFF, 0x01]
        );
        assert_eq!(REPORT_DESCRIPTOR[..6], [0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01]);
        assert_eq!(
            REPORT_DESCRIPTOR[505..],
            [0x95, 0x06, 0xB1, 0x03, 0xC0, 0xC0]
        );
        assert!(hid_descriptor_for(0x0266).is_none());
        assert!(report_descriptor_for(0).is_none());
        assert_eq!(
            device_attributes(0x0265).header_bytes(),
            [0x20, 0, 0, 0, 0x10, 0x89, 0x65, 0x02, 0x00, 0x01]
        );
    }

    /// Both drivers of the Magic Trackpad 2 report the same descriptor for it.
    #[test]
    fn same_descriptor_as_the_usb_driver() {
        use crate::usb::config::config_for_pid;
        use crate::usb::hid::report_descriptor_for;

        let usb = config_for_pid(HID_PID_MAGIC_TRACKPAD_2);
        assert_eq!(usb.identification, HID_PID_MAGIC_TRACKPAD_2);
        assert_eq!(report_descriptor_for(usb), &REPORT_DESCRIPTOR);
    }
}
