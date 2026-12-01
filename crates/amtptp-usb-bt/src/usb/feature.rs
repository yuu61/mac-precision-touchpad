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
//! exactly like the C. The closure returns `None` for a NULL `UserBuffer`; otherwise a packet whose
//! `report_buffer` is the `(reportBuffer, reportBufferLen)` slice, or an empty slice when `reportBuffer` is
//! NULL (spec B16: the C writes through a NULL `reportBuffer`; treating it as zero-length gives
//! `STATUS_INVALID_BUFFER_SIZE` for GET and "mode 0" for SET 0x04, the result C produces whenever it does
//! not crash).
//!
//! Neither handler ever sets `Information`: every completion has `Information = 0`, even on success
//! (spec B13, preserved).

use amtptp_core::domain::FeatureChange;
use amtptp_core::hid::feature::{self, ShortInputMode, get_feature_report};
use amtptp_core::hid::hidport::{
    XferPacket as SetFeaturePacket, XferPacketMut as GetFeaturePacket, check_xfer_length,
};
use amtptp_core::hid::status::{
    Completion, NtStatus, STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS,
};

use crate::usb::mode::AppliedMode;
use crate::usb::state::DeviceState;
use crate::usb::wellspring::{ControlTransfer, set_wellspring_mode};

/// `AmtPtpReportFeatures`: [`get_feature_report`], the rule the three drivers share.
///
/// - 0x07 (device caps): `reportBufferLen < 3` → `STATUS_INVALID_BUFFER_SIZE`; else writes `07 05 00`
///   to bytes 0..3 → success.
/// - 0x08 (HQA): `reportBufferLen < 257` → `STATUS_INVALID_BUFFER_SIZE`; otherwise writes the report ID
///   and 256-byte certification blob.
/// - any other ID → `STATUS_NOT_SUPPORTED`.
///
/// `output_buffer_length` is `Parameters.DeviceIoControl.OutputBufferLength`; `packet` is called only when
/// it is at least [`amtptp_core::hid::hidport::HID_XFER_PACKET_LEN`].
pub fn get_feature<'a, F: FnOnce() -> Option<GetFeaturePacket<'a>>>(
    output_buffer_length: usize,
    packet: F,
) -> Completion {
    if let Err(status) = check_xfer_length(output_buffer_length) {
        return Completion::status(status);
    }
    let Some(packet) = packet() else {
        return Completion::status(STATUS_INVALID_DEVICE_REQUEST);
    };
    Completion::status(get_feature_report(packet.report_id, packet.report_buffer))
}

/// Decodes `SET_FEATURE` for `report_id` with `report` (the `reportBufferLen` bytes at
/// `reportBuffer`): [`feature::decode_set_feature`] with the USB rule for a short report 0x04, which
/// fails with `STATUS_INVALID_BUFFER_SIZE` (the C reads `reportBuffer[1]` with no length check, spec
/// B14). Report 0x06 is read from byte 1 of the 2-byte report; the C read it from `reportBuffer[2]`
/// through a 3-byte struct, only traced it and ignored it (spec B15).
///
/// # Errors
/// `STATUS_NOT_SUPPORTED` for an ID other than 0x04 and 0x06, `STATUS_INVALID_BUFFER_SIZE` for a report
/// 0x04 without its mode byte.
pub const fn decode_set_feature(report_id: u8, report: &[u8]) -> Result<FeatureChange, NtStatus> {
    feature::decode_set_feature(report_id, report, ShortInputMode::Rejected)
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
///   - out of D0, 0 and 3 only record the request and succeed, with no transfer (audit R4, not in
///     C): the trackpad is not powered, and `D0Entry` switches it to raw frames;
///   - any other value → `STATUS_SUCCESS` with no action.
/// - 0x06 (selective reporting) → `STATUS_SUCCESS`; `PtpReportTouch` = Surface Switch (bit 0) and
///   `PtpReportButton` = Button Switch (bit 1) of byte 1. A report without byte 1 changes nothing.
/// - any other ID → `STATUS_NOT_SUPPORTED`.
///
/// Must run at `PASSIVE_LEVEL` (synchronous control transfers). `input_buffer_length` is
/// `Parameters.DeviceIoControl.InputBufferLength`; `packet` is called only when it is at least
/// [`amtptp_core::hid::hidport::HID_XFER_PACKET_LEN`].
pub fn set_feature<'a, T: ControlTransfer + ?Sized, F: FnOnce() -> Option<SetFeaturePacket<'a>>>(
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
    match decode_set_feature(packet.report_id, packet.report_buffer) {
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
/// sends raw frames, or surface reports are off. The glue then forgets the tracked contacts.
#[must_use]
pub fn contacts_stale(state: &DeviceState) -> bool {
    !state.mode().delivers_frames() || !state.reporting().surface
}

#[cfg(test)]
mod tests {
    use super::*;
    use amtptp_core::domain::Reporting;
    use amtptp_core::hid::feature::HQA_REPORT;
    use amtptp_core::hid::status::{
        STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_BUFFER_SIZE, STATUS_NOT_SUPPORTED,
    };

    #[test]
    fn get_feature_checks_in_c_order() {
        let mut called = false;
        let c = get_feature(15, || {
            called = true;
            None
        });
        assert_eq!(c, Completion::status(STATUS_BUFFER_TOO_SMALL));
        assert!(!called);
        assert_eq!(
            get_feature(16, || None),
            Completion::status(STATUS_INVALID_DEVICE_REQUEST)
        );
    }

    #[test]
    fn get_feature_reports() {
        let mut buf = [0xa5_u8; 4];
        let c = get_feature(16, || {
            Some(GetFeaturePacket {
                report_id: 0x07,
                report_buffer: &mut buf,
            })
        });
        assert_eq!(c, Completion::status(STATUS_SUCCESS));
        assert_eq!(buf, [0x07, 0x05, 0x00, 0xa5]);

        let mut hqa = [0xa5_u8; 257];
        let c = get_feature(16, || {
            Some(GetFeaturePacket {
                report_id: 0x08,
                report_buffer: &mut hqa,
            })
        });
        assert_eq!(c, Completion::status(STATUS_SUCCESS));
        assert_eq!(hqa, HQA_REPORT);

        // NULL reportBuffer (B16): treated as zero-length.
        let c = get_feature(16, || {
            Some(GetFeaturePacket {
                report_id: 0x07,
                report_buffer: &mut [],
            })
        });
        assert_eq!(c, Completion::status(STATUS_INVALID_BUFFER_SIZE));

        let mut other = [0_u8; 8];
        let c = get_feature(64, || {
            Some(GetFeaturePacket {
                report_id: 0x55,
                report_buffer: &mut other,
            })
        });
        assert_eq!(c, Completion::status(STATUS_NOT_SUPPORTED));
    }

    #[test]
    fn short_input_mode_is_rejected() {
        assert_eq!(
            decode_set_feature(0x04, &[0x04, 0x03]),
            Ok(FeatureChange::InputMode { ptp_input_on: true })
        );
        assert_eq!(
            decode_set_feature(0x04, &[0x04]),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
        assert_eq!(
            decode_set_feature(0x04, &[]),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
        assert_eq!(decode_set_feature(0x06, &[0x06]), Ok(FeatureChange::None));
        assert_eq!(
            decode_set_feature(0x06, &[0x06, 0x01]),
            Ok(FeatureChange::SelectiveReporting(Reporting {
                surface: true,
                button: false
            }))
        );
        assert_eq!(
            decode_set_feature(0x09, &[0x09, 0]),
            Err(STATUS_NOT_SUPPORTED)
        );
    }
}
