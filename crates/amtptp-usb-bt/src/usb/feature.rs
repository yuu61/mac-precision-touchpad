//! `IOCTL_HID_GET_FEATURE` (`AmtPtpReportFeatures`, Hid.c:287-418) and `IOCTL_HID_SET_FEATURE`
//! (`AmtPtpSetFeatures`, Hid.c:420-559).
//!
//! hidclass sends both as internal IOCTLs with `Irp->UserBuffer` pointing at a `HID_XFER_PACKET`
//! (`{PUCHAR reportBuffer; ULONG reportBufferLen; UCHAR reportId}`, 16 bytes on x64/ARM64) and no MDL, so
//! the C bypasses WDF buffer retrieval. The handlers check, in this order:
//!
//! 1. the request's `OutputBufferLength` (GET) / `InputBufferLength` (SET) is at least 16, else
//!    `STATUS_BUFFER_TOO_SMALL`;
//! 2. `Irp->UserBuffer` is not NULL, else `STATUS_INVALID_DEVICE_REQUEST`;
//! 3. `switch (reportId)`.
//!
//! The packet is passed as a closure so that the glue dereferences `Irp->UserBuffer` only after check 1,
//! exactly like the C. The closure returns `None` for a NULL `UserBuffer`; otherwise the packet's values
//! ([`GetFeaturePacket`], or [`SetFeaturePacket`] with the first bytes of the report the glue copied).
//! The rules are the three drivers' ([`amtptp_core::hid::feature`]), NULL `reportBuffer` included
//! (KM-B16: C wrote or read through it).
//!
//! A `GET_FEATURE` that succeeds completes with `Information` = the report's length (3 or 257).
//! `SET_FEATURE` and every failure complete with `Information = 0`, as in C (KM-B13; C also left the
//! GET at 0, and so did the port until 2026-12-13).

use amtptp_core::domain::FeatureChange;
use amtptp_core::hid::feature::{
    GetFeaturePacket, SetFeaturePacket, decode_set_feature_packet, get_feature as feature_reply,
};
use amtptp_core::hid::hidport::check_xfer_length;
use amtptp_core::hid::status::{
    Completion, STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS, nt_success,
};

use crate::usb::mode::AppliedMode;
use crate::usb::reader::{ReaderIo, reset_contacts};
use crate::usb::state::DeviceState;
use crate::usb::wellspring::{ControlTransfer, set_wellspring_mode};

/// `AmtPtpReportFeatures`: [`amtptp_core::hid::feature::get_feature`], the rule the three drivers
/// share.
///
/// - 0x07 (device caps): `reportBufferLen < 3` → `STATUS_INVALID_BUFFER_SIZE`; else writes `07 05 00`
///   to bytes 0..3 → success, `Information` 3.
/// - 0x08 (HQA): `reportBufferLen < 257` → `STATUS_INVALID_BUFFER_SIZE`; otherwise writes the report ID
///   and 256-byte certification blob → success, `Information` 257.
/// - a NULL `reportBuffer` that would be written → `STATUS_INVALID_DEVICE_REQUEST`.
/// - any other ID → `STATUS_NOT_SUPPORTED`.
///
/// `output_buffer_length` is `Parameters.DeviceIoControl.OutputBufferLength`; `packet` is called only when
/// it is at least [`amtptp_core::hid::hidport::HID_XFER_PACKET_LEN`], and `write` only for a reply, with
/// the bytes to write to the start of `reportBuffer`. `write` returns whether it wrote them; a request
/// whose report could not be written fails with `STATUS_INVALID_DEVICE_REQUEST` (not reachable: the rule
/// replies only for a report buffer that is there and holds the report).
pub fn get_feature<F: FnOnce() -> Option<GetFeaturePacket>, W: FnOnce(&'static [u8]) -> bool>(
    output_buffer_length: usize,
    packet: F,
    write: W,
) -> Completion {
    if let Err(status) = check_xfer_length(output_buffer_length) {
        return Completion::status(status);
    }
    let Some(packet) = packet() else {
        return Completion::status(STATUS_INVALID_DEVICE_REQUEST);
    };
    let reply = feature_reply(packet);
    if !nt_success(reply.status) {
        Completion::status(reply.status)
    } else if write(reply.write) {
        Completion::success(reply.write.len())
    } else {
        Completion::status(STATUS_INVALID_DEVICE_REQUEST)
    }
}

/// `AmtPtpSetFeatures`.
///
/// - 0x04 (input mode):
///   - `reportBufferLen < 2` → `STATUS_INVALID_BUFFER_SIZE`;
///   - 0 (`PTP_COLLECTION_MOUSE`) → unless the trackpad is in mouse mode already, call
///     [`set_wellspring_mode`] to disable raw frames and return its failure status; otherwise (or
///     on success) `STATUS_SUCCESS`;
///   - 3 (`PTP_COLLECTION_WINDOWS`) → unless the trackpad sends raw frames already, call
///     [`set_wellspring_mode`] to enable them and return its failure status; otherwise (or on
///     success) `STATUS_SUCCESS`;
///   - out of D0, 0 and 3 only record the request and succeed, with no transfer (KM-X10, not in
///     C): the trackpad is not powered, and `D0Entry` switches it to raw frames;
///   - any other value → `STATUS_SUCCESS` with no action.
/// - 0x06 (selective reporting) → `STATUS_SUCCESS`; `PtpReportTouch` = Surface Switch (bit 0) and
///   `PtpReportButton` = Button Switch (bit 1) of byte 1. A report without byte 1 changes nothing.
/// - any other ID → `STATUS_NOT_SUPPORTED`.
/// - 0x04 or 0x06 with a NULL `reportBuffer` and `reportBufferLen >= 2` → `STATUS_INVALID_DEVICE_REQUEST`
///   with no transfer (KM-B16, checked after the ID).
///
/// Then, whatever the outcome and once the mode lock is released, the tracked contacts are
/// forgotten if the host's are stale: the trackpad no longer sends raw frames, or surface reports
/// are off.
///
/// Must run at `PASSIVE_LEVEL` (synchronous control transfers). `input_buffer_length` is
/// `Parameters.DeviceIoControl.InputBufferLength`; `packet` is called only when it is at least
/// [`amtptp_core::hid::hidport::HID_XFER_PACKET_LEN`].
pub fn set_feature<
    T: ControlTransfer + ?Sized,
    R: ReaderIo,
    F: FnOnce() -> Option<SetFeaturePacket>,
>(
    input_buffer_length: usize,
    packet: F,
    state: &DeviceState,
    io: &mut T,
    reader: &mut R,
) -> Completion {
    let completion = apply_set_feature(input_buffer_length, packet, state, io);
    if contacts_stale(state) {
        reset_contacts(reader);
    }
    completion
}

/// [`set_feature`] up to the contacts.
fn apply_set_feature<T: ControlTransfer + ?Sized, F: FnOnce() -> Option<SetFeaturePacket>>(
    input_buffer_length: usize,
    packet: F,
    state: &DeviceState,
    io: &mut T,
) -> Completion {
    if let Err(status) = check_xfer_length(input_buffer_length) {
        return Completion::status(status);
    }
    let Some(packet) = packet() else {
        return Completion::status(STATUS_INVALID_DEVICE_REQUEST);
    };
    match decode_set_feature_packet(&packet) {
        // The check of the mode flag and the switch are one serialized step, so a concurrent
        // D0Entry/D0Exit cannot run between them.
        Ok(FeatureChange::InputMode { ptp_input_on }) => io.serialized(|io| {
            let before = state.mode();
            state.update_mode(|mode| mode.raw_requested = ptp_input_on);
            let target = if ptp_input_on {
                AppliedMode::Raw
            } else {
                AppliedMode::Mouse
            };
            if !before.in_d0 || before.applied == target {
                Completion::status(STATUS_SUCCESS)
            } else {
                Completion::status(set_wellspring_mode(state, io, ptp_input_on))
            }
        }),
        Ok(FeatureChange::SelectiveReporting(switches)) => {
            state.set_reporting(switches);
            Completion::status(STATUS_SUCCESS)
        }
        Ok(FeatureChange::None) => Completion::status(STATUS_SUCCESS),
        Err(status) => Completion::status(status),
    }
}

/// Whether the contacts the host last saw are stale after a `SET_FEATURE`: the trackpad no longer
/// sends raw frames, or surface reports are off.
fn contacts_stale(state: &DeviceState) -> bool {
    !state.mode().delivers_frames() || !state.reporting().surface
}

#[cfg(test)]
mod tests {
    use super::*;

    use amtptp_core::hid::feature::HQA_REPORT;
    use amtptp_core::hid::status::{
        STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_BUFFER_SIZE, STATUS_NOT_SUPPORTED,
    };

    /// `get_feature` on a report buffer of `buf.len()` bytes, declared as `report_buffer_len`.
    fn get_into(report_id: u8, report_buffer_len: u32, buf: &mut [u8]) -> Completion {
        let packet = GetFeaturePacket {
            report_id,
            report_buffer_len,
            report_buffer_present: true,
        };
        get_feature(
            16,
            || Some(packet),
            |report| {
                assert!(report.len() <= report_buffer_len as usize);
                buf[..report.len()].copy_from_slice(report);
                true
            },
        )
    }

    #[test]
    fn get_feature_checks_in_c_order() {
        let (mut called, mut wrote) = (false, false);
        let c = get_feature(
            15,
            || {
                called = true;
                None
            },
            |_| {
                wrote = true;
                true
            },
        );
        assert_eq!(c, Completion::status(STATUS_BUFFER_TOO_SMALL));
        assert!(!called);
        let c = get_feature(
            16,
            || None,
            |_| {
                wrote = true;
                true
            },
        );
        assert_eq!(c, Completion::status(STATUS_INVALID_DEVICE_REQUEST));
        assert!(!wrote);
    }

    #[test]
    fn get_feature_reports() {
        let mut buf = [0xa5_u8; 4];
        assert_eq!(get_into(0x07, 4, &mut buf), Completion::success(3));
        assert_eq!(buf, [0x07, 0x05, 0x00, 0xa5]);

        let mut hqa = [0xa5_u8; 257];
        assert_eq!(get_into(0x08, 257, &mut hqa), Completion::success(257));
        assert_eq!(hqa, HQA_REPORT);

        let mut short = [0xa5_u8; 2];
        assert_eq!(
            get_into(0x07, 2, &mut short),
            Completion::status(STATUS_INVALID_BUFFER_SIZE)
        );
        assert_eq!(short, [0xa5; 2]);

        let mut other = [0_u8; 8];
        assert_eq!(
            get_into(0x55, 8, &mut other),
            Completion::status(STATUS_NOT_SUPPORTED)
        );
    }

    #[test]
    fn a_null_report_buffer_is_not_written() {
        // KM-B16: the length decides first, then the NULL buffer fails where it would be written.
        let null = |report_id, report_buffer_len| GetFeaturePacket {
            report_id,
            report_buffer_len,
            report_buffer_present: false,
        };
        let mut wrote = false;
        for (report_buffer_len, status) in [
            (3, STATUS_INVALID_DEVICE_REQUEST),
            (0, STATUS_INVALID_BUFFER_SIZE),
        ] {
            let c = get_feature(
                16,
                || Some(null(0x07, report_buffer_len)),
                |_| {
                    wrote = true;
                    true
                },
            );
            assert_eq!(c, Completion::status(status));
        }
        assert!(!wrote);
    }

    #[test]
    fn a_report_that_could_not_be_written_fails() {
        let packet = GetFeaturePacket {
            report_id: 0x07,
            report_buffer_len: 3,
            report_buffer_present: true,
        };
        assert_eq!(
            get_feature(16, || Some(packet), |_| false),
            Completion::status(STATUS_INVALID_DEVICE_REQUEST)
        );
    }
}
