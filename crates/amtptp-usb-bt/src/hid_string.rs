//! `IOCTL_HID_GET_STRING`, answered by the USB driver and the Bluetooth filter (not in C: `UsbKm`
//! completed it with `STATUS_NOT_SUPPORTED`, and `HidFilter` forwarded it through the detour).
//!
//! HIDCLASS puts the string ID in the low 16 bits of `Type3InputBuffer` and the language ID in the
//! next 16 ([`StringRequest`]). Only the manufacturer, product and serial-number strings are
//! answered; another ID gets `STATUS_NOT_SUPPORTED`. The reply is the string and its NUL in UTF-16LE,
//! and `Information` is its length in bytes ([`StringReply`]).

use amtptp_core::hid::hidport::{
    HID_STRING_ID_IMANUFACTURER, HID_STRING_ID_IPRODUCT, HID_STRING_ID_ISERIALNUMBER,
};
use amtptp_core::hid::status::{NtStatus, STATUS_NOT_SUPPORTED};

/// Longest string kept, in UTF-16 units without its NUL (a USB string descriptor holds 126).
pub const MAX_STRING_UNITS: usize = 127;

/// Length of the longest reply: [`MAX_STRING_UNITS`] and the NUL, in bytes.
const MAX_REPLY_LEN: usize = (MAX_STRING_UNITS + 1) * 2;

/// A string that `IOCTL_HID_GET_STRING` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidString {
    /// `HID_STRING_ID_IMANUFACTURER`.
    Manufacturer,
    /// `HID_STRING_ID_IPRODUCT`.
    Product,
    /// `HID_STRING_ID_ISERIALNUMBER`.
    SerialNumber,
}

impl HidString {
    /// The one of `manufacturer`, `product` and `serial_number` that is this string.
    pub fn pick<T>(self, manufacturer: T, product: T, serial_number: T) -> T {
        match self {
            Self::Manufacturer => manufacturer,
            Self::Product => product,
            Self::SerialNumber => serial_number,
        }
    }
}

/// What an `IOCTL_HID_GET_STRING` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringRequest {
    /// The string.
    pub string: HidString,
    /// The language ID (the USB driver asks the device for it; the Bluetooth filter has one
    /// string of each kind and ignores it).
    pub language: u16,
}

impl StringRequest {
    /// Decodes the request's `Type3InputBuffer`: the string ID in bits 0-15, the language ID in
    /// bits 16-31.
    ///
    /// # Errors
    /// `STATUS_NOT_SUPPORTED` for a string ID other than the three `HID_STRING_ID_*`.
    pub const fn from_type3(value: usize) -> Result<Self, NtStatus> {
        let string = match (value & 0xFFFF) as u16 {
            HID_STRING_ID_IMANUFACTURER => HidString::Manufacturer,
            HID_STRING_ID_IPRODUCT => HidString::Product,
            HID_STRING_ID_ISERIALNUMBER => HidString::SerialNumber,
            _ => return Err(STATUS_NOT_SUPPORTED),
        };
        Ok(Self {
            string,
            language: ((value >> 16) & 0xFFFF) as u16,
        })
    }
}

/// A UTF-16 string without its NUL, at most [`MAX_STRING_UNITS`] units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Utf16 {
    units: [u16; MAX_STRING_UNITS],
    len: usize,
}

impl Utf16 {
    /// The empty string.
    pub const EMPTY: Self = Self {
        units: [0; MAX_STRING_UNITS],
        len: 0,
    };

    /// The string a string IOCTL wrote into `units`, which were zeroed before: the units before the
    /// first NUL, or all of them.
    ///
    /// The bytes the IOCTL returned are not used: the Bluetooth class driver completes
    /// `IOCTL_HID_GET_*_STRING` with `Information` 0 and the string in the buffer (hardware,
    /// 2026-12-13).
    #[must_use]
    pub fn from_buffer(units: &[u16; MAX_STRING_UNITS]) -> Self {
        Self {
            units: *units,
            len: units
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(MAX_STRING_UNITS),
        }
    }

    /// The units of the string.
    #[must_use]
    pub fn as_slice(&self) -> &[u16] {
        self.units.get(..self.len).unwrap_or_default()
    }
}

/// The manufacturer, product and serial-number strings of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HidStrings {
    /// The manufacturer string.
    pub manufacturer: Utf16,
    /// The product string.
    pub product: Utf16,
    /// The serial-number string.
    pub serial_number: Utf16,
}

impl HidStrings {
    /// The string `string`.
    #[must_use]
    pub fn get(&self, string: HidString) -> &Utf16 {
        string.pick(&self.manufacturer, &self.product, &self.serial_number)
    }
}

/// The reply to an `IOCTL_HID_GET_STRING`: the string and its NUL in UTF-16LE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringReply {
    bytes: [u8; MAX_REPLY_LEN],
    len: usize,
}

impl StringReply {
    /// The reply for `text` (its units past [`MAX_STRING_UNITS`] are dropped).
    #[must_use]
    pub fn new(text: &[u16]) -> Self {
        let text = text.get(..MAX_STRING_UNITS).unwrap_or(text);
        let mut bytes = [0; MAX_REPLY_LEN];
        let (pairs, _) = bytes.as_chunks_mut::<2>();
        for (pair, unit) in pairs.iter_mut().zip(text) {
            *pair = unit.to_le_bytes();
        }
        Self {
            bytes,
            len: (text.len() + 1) * 2,
        }
    }

    /// The bytes to copy to the output buffer; `Information` is their length.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENGLISH: usize = 0x0409 << 16;

    #[test]
    fn the_request_is_the_string_id_and_the_language() {
        let request = |string| {
            Ok(StringRequest {
                string,
                language: 0x0409,
            })
        };
        assert_eq!(
            StringRequest::from_type3(ENGLISH | 0x0E),
            request(HidString::Manufacturer)
        );
        assert_eq!(
            StringRequest::from_type3(ENGLISH | 0x0F),
            request(HidString::Product)
        );
        assert_eq!(
            StringRequest::from_type3(ENGLISH | 0x10),
            request(HidString::SerialNumber)
        );
        assert_eq!(
            StringRequest::from_type3(0x0F),
            Ok(StringRequest {
                string: HidString::Product,
                language: 0
            })
        );
        // Bits 32 and up are not part of the request.
        assert_eq!(
            StringRequest::from_type3((1 << 32) | (0x0411 << 16) | 0x10),
            Ok(StringRequest {
                string: HidString::SerialNumber,
                language: 0x0411
            })
        );
        for other in [0, 1, 0x0D, 0x11, 0xFFFF] {
            assert_eq!(
                StringRequest::from_type3(ENGLISH | other),
                Err(STATUS_NOT_SUPPORTED),
                "{other:#x}"
            );
        }
    }

    #[test]
    fn a_reply_is_the_string_and_its_nul_in_utf16le() {
        let text: [u16; 3] = [u16::from(b'A'), 0x00E9, 0x3042];
        assert_eq!(
            StringReply::new(&text).as_bytes(),
            [0x41, 0, 0xE9, 0, 0x42, 0x30, 0, 0]
        );
        assert_eq!(StringReply::new(&[]).as_bytes(), [0, 0], "a lone NUL");
        let long = [u16::from(b'x'); MAX_STRING_UNITS + 5];
        let reply = StringReply::new(&long);
        assert_eq!(reply.as_bytes().len(), MAX_REPLY_LEN);
        assert_eq!(reply.as_bytes()[MAX_REPLY_LEN - 2..], [0, 0]);
    }

    #[test]
    fn a_buffer_holds_the_string_up_to_its_first_nul() {
        let mut units = [0; MAX_STRING_UNITS];
        assert_eq!(Utf16::from_buffer(&units).as_slice(), []);
        units[..3].copy_from_slice(&[1, 2, 3]);
        units[4] = 5;
        assert_eq!(Utf16::from_buffer(&units).as_slice(), [1, 2, 3]);
        let full = [7; MAX_STRING_UNITS];
        assert_eq!(Utf16::from_buffer(&full).as_slice(), full);
    }

    #[test]
    fn each_id_picks_its_string() {
        let one = |unit| {
            let mut units = [0; MAX_STRING_UNITS];
            units[0] = unit;
            Utf16::from_buffer(&units)
        };
        let strings = HidStrings {
            manufacturer: one(1),
            product: one(2),
            serial_number: one(3),
        };
        assert_eq!(strings.get(HidString::Manufacturer).as_slice(), [1]);
        assert_eq!(strings.get(HidString::Product).as_slice(), [2]);
        assert_eq!(strings.get(HidString::SerialNumber).as_slice(), [3]);
    }
}
