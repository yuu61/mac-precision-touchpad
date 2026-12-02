//! Input report 0x05 (`PTP_REPORT`) of `SpiKm`. The 50-byte report of `UsbKm` and `HidFilter` (9-byte
//! contacts, 32-bit contact IDs) is `amtptp_usb_bt::ptp::report`.
//!
//! - `SpiPtpReport`, 30 bytes, with 5-byte `SpiPtpContact`s (SpiKm):
//!   `[0]` 0x05; contact `i` at `1 + 5i`: flags (bit 0 Confidence, bit 1 Tip Switch, bits 2-4 `ContactID`,
//!   bits 5-7 padding), X u16 LE, Y u16 LE; `[26..28]` `ScanTime` u16 LE; `[28]` `ContactCount`;
//!   `[29]` `IsButtonClicked`.
//!
//! The bit positions follow MSVC, which allocates bitfields from the least significant bit.
//!
//! The encoders never normalize a value. `ContactCount` and `IsButtonClicked` are written as raw
//! bytes; the drivers bound `ContactCount` to the five slots, and a frame's button is a bool, written
//! as 0 or 1 (`SpiKm` takes bit 0 of the Apple `ClickOccurred` byte, where C copied the whole byte).
//! Padding bits and unused contact slots are always zero: the C drivers leave them as uninitialized
//! stack bytes, and the port zero-initializes them (policy P2).

mod spi;

pub(crate) use spi::SpiPtpReport;

use crate::hid::common::{
    PTP_CONTACT_CONFIDENCE_BIT, PTP_CONTACT_SLOTS, PTP_CONTACT_TIPSWITCH_BIT,
};

/// `sizeof(PTP_CONTACT)` in `SpiKm`: 5 bytes.
pub const SPI_PTP_CONTACT_LEN: usize = 5;
/// `sizeof(PTP_REPORT)` in `SpiKm`: 30 bytes.
pub const SPI_PTP_REPORT_LEN: usize = 1 + PTP_CONTACT_SLOTS * SPI_PTP_CONTACT_LEN + 2 + 1 + 1;

/// Offset of `ScanTime` in `SpiPtpReport`'s bytes.
pub const SPI_PTP_REPORT_SCAN_TIME_OFFSET: usize = 1 + PTP_CONTACT_SLOTS * SPI_PTP_CONTACT_LEN;

const _: () = assert!(SPI_PTP_REPORT_LEN == 30);
const _: () = assert!(SPI_PTP_REPORT_SCAN_TIME_OFFSET == 26);

/// Mask of the 3-bit SPI `ContactID` after shifting it down by [`SPI_CONTACT_ID_SHIFT`].
pub(crate) const SPI_CONTACT_ID_MASK: u8 = 0x07;
/// Bit position of the SPI `ContactID` in the contact's flag byte.
pub(crate) const SPI_CONTACT_ID_SHIFT: u32 = 2;

/// Flag byte with Confidence and Tip Switch, padding zero.
const fn flags(confidence: bool, tip_switch: bool) -> u8 {
    (if confidence {
        PTP_CONTACT_CONFIDENCE_BIT
    } else {
        0
    }) | (if tip_switch {
        PTP_CONTACT_TIPSWITCH_BIT
    } else {
        0
    })
}

#[cfg(test)]
mod tests {
    use super::spi::SpiPtpContact;
    use super::*;

    #[test]
    fn empty_report() {
        let b = SpiPtpReport::EMPTY.to_bytes();
        assert_eq!(b[0], 0x05);
        assert!(b[1..].iter().all(|&x| x == 0));
        assert_eq!(SpiPtpReport::default(), SpiPtpReport::EMPTY);
    }

    #[test]
    fn raw_count_and_button_are_not_normalized() {
        let s = SpiPtpReport {
            contact_count: 9,
            is_button_clicked: 0xFE,
            scan_time: 0x0102,
            ..SpiPtpReport::EMPTY
        };
        let b = s.to_bytes();
        assert_eq!(b[26..], [0x02, 0x01, 0x09, 0xFE]);
        assert_eq!(SpiPtpReport::from_bytes(&b), Some(s));
    }

    #[test]
    fn decode_rejects_short_or_wrong_id() {
        let s = SpiPtpReport::EMPTY.to_bytes();
        assert_eq!(SpiPtpReport::from_bytes(&s[..29]), None);
        let mut wrong = s;
        wrong[0] = 0x00;
        assert_eq!(SpiPtpReport::from_bytes(&wrong), None);
    }
    #[test]
    fn spi_contact_layout() {
        // spikm.md 7.4: Family 2 example, X=4850, Y=4730, tip, confidence, ID 0 -> `03 F2 12 7A 12`.
        let c = SpiPtpContact {
            confidence: true,
            tip_switch: true,
            contact_id: 0,
            x: 4850,
            y: 4730,
        };
        assert_eq!(c.to_bytes(), [0x03, 0xF2, 0x12, 0x7A, 0x12]);
        // Verification addendum: conf + tip + ID 4 = 0x13.
        let c4 = SpiPtpContact { contact_id: 4, ..c };
        assert_eq!(c4.to_bytes()[0], 0x13);
        assert_eq!(SpiPtpContact::from_bytes(c4.to_bytes()), c4);
        // ID truncated to 3 bits like the C bitfield; padding bits stay zero.
        let wide = SpiPtpContact {
            contact_id: 0xFD,
            ..SpiPtpContact::EMPTY
        };
        assert_eq!(wide.to_bytes()[0], 0x05 << 2);
        assert_eq!(SpiPtpContact::from_bytes(wide.to_bytes()).contact_id, 5);
        // Padding bits ignored on decode.
        assert_eq!(
            SpiPtpContact::from_bytes([0xE3, 0, 0, 0, 0]),
            SpiPtpContact {
                confidence: true,
                tip_switch: true,
                ..SpiPtpContact::EMPTY
            }
        );
    }

    #[test]
    fn spi_report_layout() {
        let mut r = SpiPtpReport {
            scan_time: 0,
            contact_count: 2,
            is_button_clicked: 1,
            ..SpiPtpReport::EMPTY
        };
        for (i, c) in r.contacts.iter_mut().take(2).enumerate() {
            *c = SpiPtpContact {
                confidence: true,
                tip_switch: true,
                contact_id: i as u8,
                x: 0x0102,
                y: 0x0304,
            };
        }
        let b = r.to_bytes();
        assert_eq!(
            b,
            [
                0x05, //
                0x03, 0x02, 0x01, 0x04, 0x03, //
                0x07, 0x02, 0x01, 0x04, 0x03, //
                0, 0, 0, 0, 0, //
                0, 0, 0, 0, 0, //
                0, 0, 0, 0, 0, //
                0x00, 0x00, 0x02, 0x01,
            ]
        );
        assert_eq!(SpiPtpReport::from_bytes(&b), Some(r));
    }
}
