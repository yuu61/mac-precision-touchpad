//! Feature reports of the PTP descriptors: device caps 0x07, HQA certification 0x08, input mode 0x04 and
//! selective reporting 0x06, and the `GET_FEATURE` and `SET_FEATURE` rules the three drivers share.
//!
//! Every report is (de)serialized explicitly, byte by byte. The C structs (`PTP_DEVICE_*_REPORT`) are only
//! used as byte layouts here; there are no packed or bitfield structs. (The C UMDF driver's user-mode-app
//! configuration report 0x09 went with that driver.)
//!
//! Conventions shared by all decoders in this module:
//! - Byte 0 (the report ID) is **not** checked. The C drivers never check it either: the KMDF drivers
//!   switch on `HID_XFER_PACKET::reportId`, and the former UMDF `UsbUm` took the ID of a SET from the output
//!   buffer length.
//! - A buffer that is too short for the bytes the decoder reads gives `None`. What a driver does in that
//!   case (the C code often reads past the end) is decided by its core crate.
//!
//! [`get_feature`] and [`decode_set_feature_packet`] are the `GET_FEATURE` and `SET_FEATURE` rules of
//! all three drivers. They read the request's `HID_XFER_PACKET` as plain values
//! ([`GetFeaturePacket`], [`SetFeaturePacket`]): the glue copies the first bytes of the report buffer
//! out and writes the reply's bytes in (`wdf_support::hid::XferPacket`), so no slice of the
//! `reportBufferLen` bytes the caller declares is built, and a NULL `reportBuffer` gets one rule
//! everywhere. A `GET_FEATURE` writes only the bytes of its report and leaves every other byte of
//! the buffer untouched.

use crate::domain::{FeatureChange, Reporting};
use crate::hid::bytes::concat;
use crate::hid::common::{
    PTP_BUTTON_TYPE_CLICK_PAD, PTP_COLLECTION_MOUSE, PTP_COLLECTION_WINDOWS,
    PTP_MAX_CONTACT_POINTS, REPORTID_DEVICE_CAPS, REPORTID_FUNCSWITCH, REPORTID_PTPHQA,
    REPORTID_REPORTMODE,
};
use crate::hid::status::{
    NtStatus, STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_SUPPORTED,
    STATUS_SUCCESS,
};

// ---------------------------------------------------------------------------------------------------
// 0x07 device capabilities
// ---------------------------------------------------------------------------------------------------

/// `sizeof(PTP_DEVICE_CAPS_FEATURE_REPORT)`: 3 bytes (ID, maximum contacts, button type). The GET
/// handlers of all four drivers reject a shorter report buffer with `STATUS_INVALID_BUFFER_SIZE`.
pub const DEVICE_CAPS_REPORT_LEN: usize = 3;

/// Feature report 0x07 (`PTP_DEVICE_CAPS_FEATURE_REPORT`): `[0x07, MaximumContactPoints, ButtonType]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceCapsReport {
    /// `MaximumContactPoints` (byte 1), usage Contact Count Maximum (0x55).
    pub(crate) max_contact_points: u8,
    /// `ButtonType` (byte 2), usage Pad Type (0x59).
    pub(crate) button_type: u8,
}

impl DeviceCapsReport {
    /// What all four drivers report: [`PTP_MAX_CONTACT_POINTS`] (5) contacts and
    /// [`PTP_BUTTON_TYPE_CLICK_PAD`] (0).
    pub(crate) const PTP: Self = Self {
        max_contact_points: PTP_MAX_CONTACT_POINTS,
        button_type: PTP_BUTTON_TYPE_CLICK_PAD,
    };

    /// Encodes the report, ID included.
    #[must_use]
    pub(crate) const fn to_bytes(self) -> [u8; DEVICE_CAPS_REPORT_LEN] {
        [
            REPORTID_DEVICE_CAPS,
            self.max_contact_points,
            self.button_type,
        ]
    }
}

/// The bytes every driver returns for `GET_FEATURE` 0x07: `07 05 00`.
pub const DEVICE_CAPS_REPORT: [u8; DEVICE_CAPS_REPORT_LEN] = DeviceCapsReport::PTP.to_bytes();

// ---------------------------------------------------------------------------------------------------
// 0x08 HQA certification
// ---------------------------------------------------------------------------------------------------

/// Length of [`HQA_BLOB`].
pub(crate) const HQA_BLOB_LEN: usize = 256;
/// `sizeof(PTP_DEVICE_HQA_CERTIFICATION_REPORT)`: report ID plus the 256-byte blob. The GET handlers of all
/// four drivers reject a shorter report buffer with `STATUS_INVALID_BUFFER_SIZE`.
pub const HQA_REPORT_LEN: usize = 1 + HQA_BLOB_LEN;

/// `DEFAULT_PTP_HQA_BLOB`, the 256-byte PTP certification blob. Byte-identical in all four drivers'
/// headers (SHA-256 `b57b851d567808906f61a0122273da05c972140f1007355390aaf5dda8a072af`).
#[rustfmt::skip]
pub const HQA_BLOB: [u8; HQA_BLOB_LEN] = [
    0xfc, 0x28, 0xfe, 0x84, 0x40, 0xcb, 0x9a, 0x87, 0x0d, 0xbe, 0x57, 0x3c, 0xb6, 0x70, 0x09, 0x88,
    0x07, 0x97, 0x2d, 0x2b, 0xe3, 0x38, 0x34, 0xb6, 0x6c, 0xed, 0xb0, 0xf7, 0xe5, 0x9c, 0xf6, 0xc2,
    0x2e, 0x84, 0x1b, 0xe8, 0xb4, 0x51, 0x78, 0x43, 0x1f, 0x28, 0x4b, 0x7c, 0x2d, 0x53, 0xaf, 0xfc,
    0x47, 0x70, 0x1b, 0x59, 0x6f, 0x74, 0x43, 0xc4, 0xf3, 0x47, 0x18, 0x53, 0x1a, 0xa2, 0xa1, 0x71,
    0xc7, 0x95, 0x0e, 0x31, 0x55, 0x21, 0xd3, 0xb5, 0x1e, 0xe9, 0x0c, 0xba, 0xec, 0xb8, 0x89, 0x19,
    0x3e, 0xb3, 0xaf, 0x75, 0x81, 0x9d, 0x53, 0xb9, 0x41, 0x57, 0xf4, 0x6d, 0x39, 0x25, 0x29, 0x7c,
    0x87, 0xd9, 0xb4, 0x98, 0x45, 0x7d, 0xa7, 0x26, 0x9c, 0x65, 0x3b, 0x85, 0x68, 0x89, 0xd7, 0x3b,
    0xbd, 0xff, 0x14, 0x67, 0xf2, 0x2b, 0xf0, 0x2a, 0x41, 0x54, 0xf0, 0xfd, 0x2c, 0x66, 0x7c, 0xf8,
    0xc0, 0x8f, 0x33, 0x13, 0x03, 0xf1, 0xd3, 0xc1, 0x0b, 0x89, 0xd9, 0x1b, 0x62, 0xcd, 0x51, 0xb7,
    0x80, 0xb8, 0xaf, 0x3a, 0x10, 0xc1, 0x8a, 0x5b, 0xe8, 0x8a, 0x56, 0xf0, 0x8c, 0xaa, 0xfa, 0x35,
    0xe9, 0x42, 0xc4, 0xd8, 0x55, 0xc3, 0x38, 0xcc, 0x2b, 0x53, 0x5c, 0x69, 0x52, 0xd5, 0xc8, 0x73,
    0x02, 0x38, 0x7c, 0x73, 0xb6, 0x41, 0xe7, 0xff, 0x05, 0xd8, 0x2b, 0x79, 0x9a, 0xe2, 0x34, 0x60,
    0x8f, 0xa3, 0x32, 0x1f, 0x09, 0x78, 0x62, 0xbc, 0x80, 0xe3, 0x0f, 0xbd, 0x65, 0x20, 0x08, 0x13,
    0xc1, 0xe2, 0xee, 0x53, 0x2d, 0x86, 0x7e, 0xa7, 0x5a, 0xc5, 0xd3, 0x7d, 0x98, 0xbe, 0x31, 0x48,
    0x1f, 0xfb, 0xda, 0xaf, 0xa2, 0xa8, 0x6a, 0x89, 0xd6, 0xbf, 0xf2, 0xd3, 0x32, 0x2a, 0x9a, 0xe4,
    0xcf, 0x17, 0xb7, 0xb8, 0xf4, 0xe1, 0x33, 0x08, 0x24, 0x8b, 0xc4, 0x43, 0xa5, 0xe5, 0x24, 0xc2,
];

/// Feature report 0x08: the report ID followed by the 256-byte [`HQA_BLOB`].
pub const HQA_REPORT: [u8; HQA_REPORT_LEN] = concat(&[REPORTID_PTPHQA], &HQA_BLOB);

// ---------------------------------------------------------------------------------------------------
// 0x04 input mode
// ---------------------------------------------------------------------------------------------------

/// `sizeof(PTP_DEVICE_INPUT_MODE_REPORT)`: 2 bytes (ID, mode).
pub const INPUT_MODE_REPORT_LEN: usize = 2;
/// Offset of the `Mode` byte in feature report 0x04.
pub const INPUT_MODE_OFFSET: usize = 1;

// ---------------------------------------------------------------------------------------------------
// 0x06 selective reporting (function switch)
// ---------------------------------------------------------------------------------------------------

/// Length of feature report 0x06 as the descriptor defines it: ID plus one byte with two 1-bit switches
/// and 6 padding bits. This is also `sizeof(PTP_DEVICE_SELECTIVE_REPORT_MODE_REPORT)` in `UsbUm` and `HidFilter`.
pub const SELECTIVE_REPORT_LEN: usize = 2;
/// Offset of the switch byte in feature report 0x06 as the descriptor defines it. Every driver reads it
/// here.
pub(crate) const SELECTIVE_REPORT_BITS_OFFSET: usize = 1;
/// `sizeof(PTP_DEVICE_SELECTIVE_REPORT_MODE_REPORT)` in the C `UsbKm` and `SpiKm`: their struct had an extra
/// `DeviceMode` byte at offset 1 that is not in the descriptor, so they read the switches from byte 2,
/// outside the 2-byte report (spec A7.2). The port reads byte 1 everywhere.
pub const SELECTIVE_REPORT_DEVICE_MODE_STRUCT_LEN: usize = 3;

/// Decodes the switch byte of feature report 0x06: bit 0 is the Surface Switch (Digitizers usage 0x57,
/// the first usage in the descriptor), bit 1 the Button Switch (usage 0x58); bits 2-7 are padding and
/// ignored.
///
/// The C drivers named the bits the other way round (`ButtonReport` for bit 0, UM-B14); `UsbUm` applied
/// them swapped, `UsbKm` ignored the report, and `SpiKm` read the wrong byte. All drivers now decode the
/// report with this function and start from [`Reporting::POWER_ON`].
#[must_use]
pub const fn switches_from_byte(byte: u8) -> Reporting {
    Reporting {
        surface: byte & 0x01 != 0,
        button: byte & 0x02 != 0,
    }
}

/// Decodes the switch byte at `SELECTIVE_REPORT_BITS_OFFSET`. Returns `None` if `report` is shorter
/// than 2 bytes. Byte 0 is not checked.
#[must_use]
pub const fn switches_from_report(report: &[u8]) -> Option<Reporting> {
    match report.first_chunk::<SELECTIVE_REPORT_LEN>() {
        Some(&[_, byte]) => Some(switches_from_byte(byte)),
        None => None,
    }
}

// ---------------------------------------------------------------------------------------------------
// GET_FEATURE and SET_FEATURE
// ---------------------------------------------------------------------------------------------------

/// The report `GET_FEATURE` returns for `report_id`: the device capabilities (0x07,
/// [`DEVICE_CAPS_REPORT`]) or the certification blob (0x08, [`HQA_REPORT`]). Every other ID is `None`,
/// which the drivers answer with `STATUS_NOT_SUPPORTED`.
#[must_use]
pub(crate) const fn feature_report(report_id: u8) -> Option<&'static [u8]> {
    match report_id {
        REPORTID_DEVICE_CAPS => Some(&DEVICE_CAPS_REPORT),
        REPORTID_PTPHQA => Some(&HQA_REPORT),
        _ => None,
    }
}

/// The most bytes a `SET_FEATURE` decodes from the start of `reportBuffer`: the report ID and byte 1
/// (the mode of 0x04, the switches of 0x06). The glue copies `min(reportBufferLen,
/// SET_FEATURE_READ_LEN)` bytes into [`SetFeaturePacket::report`] and reads nothing else.
pub const SET_FEATURE_READ_LEN: usize = SELECTIVE_REPORT_BITS_OFFSET + 1;
const _: () = assert!(INPUT_MODE_OFFSET < SET_FEATURE_READ_LEN);

/// What the `GET_FEATURE` rule reads of a request's `HID_XFER_PACKET`: the report ID, `reportBufferLen`
/// and whether `reportBuffer` is NULL. The glue writes the reply ([`GetFeatureReply::write`]) to the
/// start of `reportBuffer`; no slice of `reportBufferLen` bytes is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetFeaturePacket {
    /// `reportId`.
    pub report_id: u8,
    /// `reportBufferLen`, as the caller declared it.
    pub report_buffer_len: u32,
    /// `reportBuffer` is not NULL.
    pub report_buffer_present: bool,
}

/// What the `SET_FEATURE` rule reads of a request's `HID_XFER_PACKET`: the report ID,
/// `reportBufferLen` and the first bytes of `reportBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetFeaturePacket {
    /// `reportId`.
    pub report_id: u8,
    /// `reportBufferLen`, as the caller declared it.
    pub report_buffer_len: u32,
    /// The first `min(reportBufferLen, SET_FEATURE_READ_LEN)` bytes of `reportBuffer`, later bytes 0;
    /// `None` when `reportBuffer` is NULL.
    pub report: Option<[u8; SET_FEATURE_READ_LEN]>,
}

impl SetFeaturePacket {
    /// A packet whose `reportBuffer` holds `report`: `reportBufferLen` is its length.
    #[must_use]
    pub fn from_report(report_id: u8, report: &[u8]) -> Self {
        let mut prefix = [0; SET_FEATURE_READ_LEN];
        for (dst, src) in prefix.iter_mut().zip(report) {
            *dst = *src;
        }
        Self {
            report_id,
            report_buffer_len: u32::try_from(report.len()).unwrap_or(u32::MAX),
            report: Some(prefix),
        }
    }

    /// The bytes a `SET_FEATURE` decodes: the first `min(reportBufferLen, SET_FEATURE_READ_LEN)` bytes
    /// of the report, none when `reportBuffer` is NULL.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        let Some(report) = &self.report else {
            return &[];
        };
        let len = usize::try_from(self.report_buffer_len)
            .unwrap_or(usize::MAX)
            .min(SET_FEATURE_READ_LEN);
        report.get(..len).unwrap_or_default()
    }
}

/// The rule for a NULL `reportBuffer` (KM-B16, SPI-X1 and the Bluetooth filter's), one for
/// `GET_FEATURE` and `SET_FEATURE` on every transport: a request that writes or reads a byte of the
/// report inside `reportBufferLen` fails with `STATUS_INVALID_DEVICE_REQUEST`, the status of a NULL
/// `UserBuffer` (C wrote or read through NULL there). A request that touches no such byte is decided
/// as if the report buffer were empty. No recorded C run has a NULL `reportBuffer`.
const fn null_report_buffer(present: bool, touches_report: bool) -> Result<(), NtStatus> {
    if !present && touches_report {
        Err(STATUS_INVALID_DEVICE_REQUEST)
    } else {
        Ok(())
    }
}

/// What a `GET_FEATURE` does to the caller's report buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetFeatureReply {
    /// The completion status.
    pub status: NtStatus,
    /// The bytes to write to the start of `reportBuffer`, and the `Information` of the completion;
    /// empty when nothing is written. Every other byte of the caller's buffer stays untouched.
    pub write: &'static [u8],
}

/// `GET_FEATURE` (the shared rule of the three drivers): the report of `feature_report` (device caps
/// 0x07, `07 05 00`; certification 0x08, the report ID and the 256-byte blob), in this order:
///
/// 1. another ID: `STATUS_NOT_SUPPORTED`;
/// 2. `reportBufferLen` shorter than the report: `STATUS_INVALID_BUFFER_SIZE`;
/// 3. a NULL `reportBuffer`: `STATUS_INVALID_DEVICE_REQUEST` (`null_report_buffer`);
/// 4. success: the report is written, and the request completes with `Information` = its length (3
///    or 257), as the HID minidriver contract asks. The C drivers left it 0 (KM-B13, SPI-B4, HF-B21).
#[must_use]
pub fn get_feature(packet: GetFeaturePacket) -> GetFeatureReply {
    let failed = |status| GetFeatureReply { status, write: &[] };
    let Some(report) = feature_report(packet.report_id) else {
        return failed(STATUS_NOT_SUPPORTED);
    };
    // `reportBufferLen < ReportSize` with ULONG vs size_t: compare in u64 (lossless widening).
    if u64::from(packet.report_buffer_len) < report.len() as u64 {
        return failed(STATUS_INVALID_BUFFER_SIZE);
    }
    if let Err(status) = null_report_buffer(packet.report_buffer_present, true) {
        return failed(status);
    }
    GetFeatureReply {
        status: STATUS_SUCCESS,
        write: report,
    }
}

/// `SET_FEATURE` (the shared rule of the three drivers): the change of [`decode_set_feature`] for the
/// packet's report, in this order:
///
/// 1. another ID than 0x04 and 0x06: `STATUS_NOT_SUPPORTED`;
/// 2. a NULL `reportBuffer` with byte 1 inside `reportBufferLen`: `STATUS_INVALID_DEVICE_REQUEST`
///    (`null_report_buffer`);
/// 3. [`decode_set_feature`] of the first `min(reportBufferLen, 2)` bytes: a report 0x04 without byte
///    1 fails with `STATUS_INVALID_BUFFER_SIZE`, a report 0x06 without it changes nothing.
///
/// `reportBufferLen` is not otherwise checked, as in C.
///
/// # Errors
/// The statuses above.
pub fn decode_set_feature_packet(packet: &SetFeaturePacket) -> Result<FeatureChange, NtStatus> {
    if packet.report_id != REPORTID_REPORTMODE && packet.report_id != REPORTID_FUNCSWITCH {
        return Err(STATUS_NOT_SUPPORTED);
    }
    let reads_byte_1 = u64::from(packet.report_buffer_len) > INPUT_MODE_OFFSET as u64;
    null_report_buffer(packet.report.is_some(), reads_byte_1)?;
    decode_set_feature(packet.report_id, packet.bytes())
}

/// Decodes `SET_FEATURE` for `report_id` with `report` (the `reportBufferLen` bytes at `reportBuffer`).
///
/// - 0x04 (input mode): byte 1 is the mode; 0 is mouse mode, 3 PTP mode, every other value changes
///   nothing. A report without byte 1 fails with `STATUS_INVALID_BUFFER_SIZE` on every transport: the C
///   drivers read past the report there, and USB already failed it.
/// - 0x06 (selective reporting): the switch byte ([`switches_from_report`]); a report without it
///   changes nothing (P3 fix: C read past the report).
///
/// # Errors
/// `STATUS_NOT_SUPPORTED` for every other ID, and `STATUS_INVALID_BUFFER_SIZE` for a report 0x04 without
/// byte 1.
pub const fn decode_set_feature(report_id: u8, report: &[u8]) -> Result<FeatureChange, NtStatus> {
    match report_id {
        REPORTID_REPORTMODE => {
            let Some(&[_, mode]) = report.first_chunk::<INPUT_MODE_REPORT_LEN>() else {
                return Err(STATUS_INVALID_BUFFER_SIZE);
            };
            Ok(match mode {
                PTP_COLLECTION_MOUSE => FeatureChange::InputMode {
                    ptp_input_on: false,
                },
                PTP_COLLECTION_WINDOWS => FeatureChange::InputMode { ptp_input_on: true },
                _ => FeatureChange::None,
            })
        }
        REPORTID_FUNCSWITCH => Ok(match switches_from_report(report) {
            Some(switches) => FeatureChange::SelectiveReporting(switches),
            None => FeatureChange::None,
        }),
        _ => Err(STATUS_NOT_SUPPORTED),
    }
}

// C struct sizes measured by the C harness (crosscut spec A3; fixtures `sizeof` lines).
const _: () = assert!(DEVICE_CAPS_REPORT_LEN == 3);
const _: () = assert!(HQA_REPORT_LEN == 257);
const _: () = assert!(INPUT_MODE_REPORT_LEN == 2);
const _: () = assert!(SELECTIVE_REPORT_LEN == 2);
const _: () = assert!(SELECTIVE_REPORT_DEVICE_MODE_STRUCT_LEN == 3);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_caps_bytes() {
        assert_eq!(DEVICE_CAPS_REPORT, [0x07, 0x05, 0x00]);
    }

    #[test]
    fn hqa_blob_ends() {
        assert_eq!(HQA_BLOB[..4], [0xfc, 0x28, 0xfe, 0x84]);
        assert_eq!(HQA_BLOB[252..], [0xa5, 0xe5, 0x24, 0xc2]);
        assert_eq!(HQA_REPORT[0], 0x08);
        assert_eq!(HQA_REPORT[1..], HQA_BLOB);
    }

    #[test]
    fn switch_byte() {
        for byte in 0..=u8::MAX {
            let switches = switches_from_byte(byte);
            assert_eq!(switches.surface, byte & 1 == 1);
            assert_eq!(switches.button, byte & 2 == 2);
        }
        // `06 03` -> both on; `06 01` -> surface only (usage 0x57 is bit 0); `06 02` -> button only.
        assert_eq!(
            switches_from_report(&[0x06, 0x03]),
            Some(Reporting::POWER_ON)
        );
        let surface_only = Reporting {
            surface: true,
            button: false,
        };
        let button_only = Reporting {
            surface: false,
            button: true,
        };
        assert_eq!(switches_from_report(&[0x06, 0x01]), Some(surface_only));
        assert_eq!(switches_from_report(&[0x06, 0x02]), Some(button_only));
        assert_eq!(switches_from_report(&[0x06]), None);
    }

    fn get(report_id: u8, report_buffer_len: u32, report_buffer_present: bool) -> GetFeatureReply {
        get_feature(GetFeaturePacket {
            report_id,
            report_buffer_len,
            report_buffer_present,
        })
    }

    fn failed(status: NtStatus) -> GetFeatureReply {
        GetFeatureReply { status, write: &[] }
    }

    #[test]
    fn get_feature_replies_with_the_whole_report() {
        let caps = GetFeatureReply {
            status: STATUS_SUCCESS,
            write: &DEVICE_CAPS_REPORT,
        };
        assert_eq!(get(7, 3, true), caps);
        assert_eq!(get(7, 4, true), caps);
        assert_eq!(get(7, 2, true), failed(STATUS_INVALID_BUFFER_SIZE));
        assert_eq!(get(8, 257, true).write, HQA_REPORT);
        assert_eq!(get(8, 256, true), failed(STATUS_INVALID_BUFFER_SIZE));
        for id in [4_u8, 6, 9] {
            assert_eq!(get(id, 8, true), failed(STATUS_NOT_SUPPORTED));
            assert_eq!(feature_report(id), None);
        }
    }

    #[test]
    fn a_null_report_buffer_fails_only_where_a_byte_is_touched() {
        // GET: the ID, then the length, then NULL.
        assert_eq!(get(7, 3, false), failed(STATUS_INVALID_DEVICE_REQUEST));
        assert_eq!(get(8, 257, false), failed(STATUS_INVALID_DEVICE_REQUEST));
        assert_eq!(get(7, 2, false), failed(STATUS_INVALID_BUFFER_SIZE));
        assert_eq!(get(9, 8, false), failed(STATUS_NOT_SUPPORTED));
        // SET: the ID, then NULL when byte 1 is inside the report, then the decode.
        let null = |report_id, report_buffer_len| SetFeaturePacket {
            report_id,
            report_buffer_len,
            report: None,
        };
        for id in [4_u8, 6] {
            assert_eq!(
                decode_set_feature_packet(&null(id, 2)),
                Err(STATUS_INVALID_DEVICE_REQUEST)
            );
        }
        assert_eq!(
            decode_set_feature_packet(&null(4, 1)),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
        assert_eq!(
            decode_set_feature_packet(&null(6, 1)),
            Ok(FeatureChange::None)
        );
        assert_eq!(
            decode_set_feature_packet(&null(9, 2)),
            Err(STATUS_NOT_SUPPORTED)
        );
    }

    #[test]
    fn a_set_decodes_the_bytes_inside_the_report() {
        let ptp = Ok(FeatureChange::InputMode { ptp_input_on: true });
        assert_eq!(
            decode_set_feature_packet(&SetFeaturePacket::from_report(4, &[4, 3])),
            ptp
        );
        assert_eq!(
            decode_set_feature_packet(&SetFeaturePacket::from_report(4, &[4, 3, 9, 9])),
            ptp
        );
        // Byte 1 past `reportBufferLen` is not read, though the copy holds it.
        let short = SetFeaturePacket {
            report_id: 4,
            report_buffer_len: 1,
            report: Some([4, 3]),
        };
        assert_eq!(short.bytes(), [4]);
        assert_eq!(
            decode_set_feature_packet(&short),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
        let switches = SetFeaturePacket::from_report(6, &[6, 1]);
        assert_eq!(switches.bytes(), [6, 1]);
        assert_eq!(
            decode_set_feature_packet(&switches),
            Ok(FeatureChange::SelectiveReporting(Reporting {
                surface: true,
                button: false
            }))
        );
        let packet = SetFeaturePacket::from_report(6, &[6, 2, 7]);
        assert_eq!((packet.report_buffer_len, packet.report), (3, Some([6, 2])));
    }

    #[test]
    fn set_feature_decoding() {
        let ptp = Ok(FeatureChange::InputMode { ptp_input_on: true });
        let mouse = Ok(FeatureChange::InputMode {
            ptp_input_on: false,
        });
        let button_only = Reporting {
            surface: false,
            button: true,
        };
        {
            assert_eq!(decode_set_feature(4, &[4, 3]), ptp);
            assert_eq!(decode_set_feature(4, &[4, 0, 9]), mouse);
            assert_eq!(decode_set_feature(4, &[4, 5]), Ok(FeatureChange::None));
            assert_eq!(
                decode_set_feature(6, &[6, 2]),
                Ok(FeatureChange::SelectiveReporting(button_only))
            );
            assert_eq!(decode_set_feature(6, &[6]), Ok(FeatureChange::None));
            for id in [7_u8, 8, 9] {
                assert_eq!(decode_set_feature(id, &[id, 0]), Err(STATUS_NOT_SUPPORTED));
            }
        }
        for short in [&[4_u8][..], &[]] {
            assert_eq!(
                decode_set_feature(4, short),
                Err(STATUS_INVALID_BUFFER_SIZE)
            );
        }
    }
}
