//! Telling the vendor collection's device interface apart by its symbolic link.
//!
//! HIDCLASS numbers a device's top-level collections in descriptor order. The Magic Trackpad 2's
//! own SDP descriptor has two (`Col01`, `Col02`), and [`super::augment_sdp_attribute_list`] appends
//! [`super::VENDOR_TLC`] after them, so the collection the filter reads from is always `Col03`. Its
//! interface link names the Bluetooth HID service, the trackpad's IDs and that collection number.

/// Apple's Bluetooth SIG company identifier: the trackpad's vendor ID over Bluetooth (its ID source
/// is the Bluetooth SIG, 0x0001).
pub const APPLE_BLUETOOTH_VENDOR_ID: u16 = 0x004C;

/// The number HIDCLASS gives [`super::VENDOR_TLC`]: after the device's two own collections.
pub const VENDOR_COLLECTION_NUMBER: u8 = 3;

/// The parts of the vendor collection's link that identify it (compared ASCII case-insensitively):
/// the Bluetooth HID service UUID (0x1124), the Magic Trackpad 2's product ID (0x0265) with collection
/// [`VENDOR_COLLECTION_NUMBER`], and its vendor ID with the Bluetooth SIG as the ID source (0x0001).
const LINK_MARKERS: [&[u8]; 3] = [b"{00001124-", b"_pid&0265&col03#", b"vid&0001004c"];

/// Whether `link` (UTF-16, the symbolic link of a `GUID_DEVINTERFACE_HID` interface) is the vendor
/// collection of a Bluetooth Magic Trackpad 2: it contains every marker, ignoring ASCII case.
#[must_use]
pub fn is_vendor_collection_link(link: &[u16]) -> bool {
    LINK_MARKERS.iter().all(|marker| {
        link.windows(marker.len()).any(|window| {
            window.iter().zip(marker.iter()).all(|(&unit, &byte)| {
                u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte))
            })
        })
    })
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;
    use std::vec::Vec;

    use super::*;
    use crate::infrastructure::bcm5974::config::MAGIC_TRACKPAD_2_PID;

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// A link as Windows forms it for a Bluetooth HID collection.
    const COL03: &str = r"\??\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0001004c_PID&0265&Col03#8&1fef159b&2&0002#{4d1e55b2-f16f-11cf-88cb-001111000030}";

    #[test]
    fn markers_follow_the_identity_constants() {
        assert_eq!(
            LINK_MARKERS[1],
            format!("_pid&{MAGIC_TRACKPAD_2_PID:04x}&col{VENDOR_COLLECTION_NUMBER:02}#").as_bytes()
        );
        assert_eq!(
            LINK_MARKERS[2],
            format!("vid&0001{APPLE_BLUETOOTH_VENDOR_ID:04x}").as_bytes()
        );
    }

    #[test]
    fn only_the_vendor_collection_of_the_trackpad_matches() {
        assert!(is_vendor_collection_link(&utf16(COL03)));
        assert!(is_vendor_collection_link(&utf16(&COL03.to_uppercase())));
        assert!(!is_vendor_collection_link(&utf16(
            &COL03.replace("Col03", "Col01")
        )));
        assert!(!is_vendor_collection_link(&utf16(
            &COL03.replace("PID&0265", "PID&0267")
        )));
        assert!(!is_vendor_collection_link(&utf16(
            &COL03.replace("00001124-", "00001200-")
        )));
        assert!(!is_vendor_collection_link(&[]));
        // A unit outside ASCII never matches a marker byte.
        let mut wide = utf16(COL03);
        if let Some(unit) = wide.iter_mut().find(|unit| **unit == u16::from(b'C')) {
            *unit = 0x0143;
        }
        assert!(!is_vendor_collection_link(&wide));
    }
}
