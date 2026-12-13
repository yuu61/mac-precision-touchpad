//! HID minidriver data of `AmtPtpDeviceUsbKm`: the HID descriptor, the report descriptors, the
//! device attributes and the USB strings of `IOCTL_HID_GET_STRING`. The dispatchers
//! ([`crate::usb::dispatch`]) answer the requests with them.

use amtptp_core::hid::hidport::{
    HID_DESCRIPTOR_LEN, HID_DEVICE_ATTRIBUTES_LEN, HidDeviceAttributes,
};
use amtptp_core::hid::status::{NtStatus, STATUS_INVALID_DEVICE_STATE, STATUS_NOT_SUPPORTED};

use crate::hid_string::{StringReply, StringRequest};
use crate::ptp::descriptor::{HID_DESCRIPTOR_U32_ID, REPORT_DESCRIPTOR_U32_ID_LEN};
use crate::usb::config::{FALLBACK_CONFIG, T2_13_CONFIG, UsbModel};
use crate::usb::state::UsbDeviceIds;

/// Length of every `UsbKm` report descriptor: 511 bytes.
pub const REPORT_DESCRIPTOR_LEN: usize = REPORT_DESCRIPTOR_U32_ID_LEN;

/// Report descriptor for 15-inch / 16-inch and fallback T2 models (`20000 x 12000`), 511 bytes.
pub static REPORT_DESCRIPTOR: [u8; REPORT_DESCRIPTOR_LEN] = FALLBACK_CONFIG.descriptor;

/// Report descriptor for 13-inch T2 models (`0x027A`, `0x027B`, `12992 x 7855`), 511 bytes.
pub static REPORT_DESCRIPTOR_T2_13: [u8; REPORT_DESCRIPTOR_LEN] = T2_13_CONFIG.descriptor;

/// `AmtPtpT2DefaultHidDescriptor`: `09 21 00 01 00 01 22 ff 01`.
pub const HID_DESCRIPTOR: [u8; HID_DESCRIPTOR_LEN] = HID_DESCRIPTOR_U32_ID;

/// `DEVICE_VERSION` (include/Hid.h:14): the HID `VersionNumber`, a constant (not `bcdDevice`).
pub const DEVICE_VERSION: u16 = 0x0001;

/// Includes the first NUL terminator in a USB string returned to HIDCLASS.
#[must_use]
pub fn terminated_usb_string(units: &[u16], length: u16) -> Option<&[u16]> {
    let text = units.get(..=usize::from(length))?;
    let end = text.iter().position(|&unit| unit == 0)?;
    text.get(..=end)
}

/// The string descriptor indexes of the device descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbStringIndexes {
    /// `iManufacturer`.
    pub manufacturer: u8,
    /// `iProduct`.
    pub product: u8,
    /// `iSerialNumber`.
    pub serial_number: u8,
}

/// `IOCTL_HID_GET_STRING` (not in C, KM-X13), first step: the string descriptor to query for the
/// request's `Type3InputBuffer`, as its index in `indexes` and the language the request asks for.
///
/// # Errors
/// `STATUS_NOT_SUPPORTED` for another string ID ([`StringRequest::from_type3`]) or a string the
/// device does not have (index 0).
pub fn usb_string_descriptor(
    type3_input_buffer: usize,
    indexes: UsbStringIndexes,
) -> Result<(u8, u16), NtStatus> {
    let asked = StringRequest::from_type3(type3_input_buffer)?;
    match asked
        .string
        .pick(indexes.manufacturer, indexes.product, indexes.serial_number)
    {
        0 => Err(STATUS_NOT_SUPPORTED),
        index => Ok((index, asked.language)),
    }
}

/// Second step: the reply for what `WdfUsbTargetDeviceQueryString` wrote, `units` and its
/// `NumCharacters` `length`: the units before the first NUL in `units[..=length]`
/// ([`terminated_usb_string`]).
///
/// # Errors
/// `STATUS_INVALID_DEVICE_STATE` when there is no NUL there.
pub fn usb_string_reply(units: &[u16], length: u16) -> Result<StringReply, NtStatus> {
    let text = terminated_usb_string(units, length).ok_or(STATUS_INVALID_DEVICE_STATE)?;
    Ok(StringReply::new(
        text.split_last().map_or(text, |(_, rest)| rest),
    ))
}

/// Selects the report descriptor for the enumerated USB model.
#[must_use]
pub const fn report_descriptor_for(cfg: &UsbModel) -> &[u8; REPORT_DESCRIPTOR_LEN] {
    &cfg.descriptor
}

/// The `HID_DEVICE_ATTRIBUTES` the driver reports: the cached USB `idVendor` (0x05AC on real hardware,
/// not the 0x8910 the other drivers use), the real `idProduct`, and `VersionNumber` [`DEVICE_VERSION`].
#[must_use]
pub const fn device_attributes(ids: UsbDeviceIds) -> HidDeviceAttributes {
    HidDeviceAttributes {
        vendor_id: ids.vendor_id,
        product_id: ids.product_id,
        version_number: DEVICE_VERSION,
    }
}

const _: () = assert!(REPORT_DESCRIPTOR_LEN == 511);
const _: () = assert!(HID_DEVICE_ATTRIBUTES_LEN == 32);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::config::config_for_pid;

    #[test]
    fn usb_string_length_includes_one_terminator() {
        assert_eq!(
            terminated_usb_string(&[65, 66, 0], 2),
            Some(&[65, 66, 0][..])
        );
        assert_eq!(
            terminated_usb_string(&[65, 0, 66, 0], 3),
            Some(&[65, 0][..])
        );
        assert_eq!(terminated_usb_string(&[0], 0), Some(&[0][..]));
        assert_eq!(terminated_usb_string(&[65], 1), None);
    }

    const INDEXES: UsbStringIndexes = UsbStringIndexes {
        manufacturer: 1,
        product: 2,
        serial_number: 3,
    };

    /// The string ID picks the descriptor's index, in the request's language; another ID, or a
    /// string the device does not have, is not supported.
    #[test]
    fn get_string_queries_the_index_of_the_id() {
        let english = 0x0409 << 16;
        assert_eq!(
            usb_string_descriptor(english | 0x0E, INDEXES),
            Ok((1, 0x0409))
        );
        assert_eq!(
            usb_string_descriptor(english | 0x0F, INDEXES),
            Ok((2, 0x0409))
        );
        assert_eq!(usb_string_descriptor(0x0411_0010, INDEXES), Ok((3, 0x0411)));
        assert_eq!(
            usb_string_descriptor(english | 0x11, INDEXES),
            Err(STATUS_NOT_SUPPORTED)
        );
        let no_serial = UsbStringIndexes {
            serial_number: 0,
            ..INDEXES
        };
        assert_eq!(
            usb_string_descriptor(english | 0x10, no_serial),
            Err(STATUS_NOT_SUPPORTED)
        );
    }

    /// The reply is what the device returned up to its first NUL, with one NUL, in UTF-16LE.
    #[test]
    fn get_string_replies_with_one_nul() {
        let reply = |units: &[u16], length| usb_string_reply(units, length);
        assert_eq!(
            reply(&[65, 66, 0, 0], 2).unwrap().as_bytes(),
            [65, 0, 66, 0, 0, 0]
        );
        assert_eq!(reply(&[65, 0, 66, 0], 3).unwrap().as_bytes(), [65, 0, 0, 0]);
        assert_eq!(reply(&[0], 0).unwrap().as_bytes(), [0, 0]);
        assert_eq!(reply(&[65, 66], 1), Err(STATUS_INVALID_DEVICE_STATE));
    }

    #[test]
    fn hid_descriptor_bytes_and_per_model_report_descriptors() {
        assert_eq!(
            HID_DESCRIPTOR,
            [0x09, 0x21, 0x00, 0x01, 0x00, 0x01, 0x22, 0xff, 0x01]
        );
        assert_eq!(
            report_descriptor_for(config_for_pid(0x027a)),
            &REPORT_DESCRIPTOR_T2_13
        );
        assert_eq!(
            report_descriptor_for(config_for_pid(0x027b)),
            &REPORT_DESCRIPTOR_T2_13
        );
        assert_eq!(
            report_descriptor_for(config_for_pid(0x027c)),
            &REPORT_DESCRIPTOR
        );
        assert_eq!(
            report_descriptor_for(config_for_pid(0xffff)),
            &REPORT_DESCRIPTOR
        );
    }

    #[test]
    fn attributes_zero_reserved() {
        let ids = UsbDeviceIds {
            vendor_id: 0x05ac,
            product_id: 0x027a,
            bcd_device: 0x0100,
        };
        let out = device_attributes(ids).to_bytes();
        assert_eq!(
            out[..10],
            [0x20, 0, 0, 0, 0xac, 0x05, 0x7a, 0x02, 0x01, 0x00]
        );
        assert_eq!(out[10..32], [0; 22]);
    }
}
