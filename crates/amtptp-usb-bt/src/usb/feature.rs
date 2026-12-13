//! What `IOCTL_HID_SET_FEATURE` (`AmtPtpSetFeatures`, Hid.c:420-559) changes on the USB device.
//!
//! The request itself is the three drivers' shared handler
//! ([`amtptp_core::io::requests::set_feature`]), run by the passive-level dispatcher
//! ([`crate::usb::dispatch::dispatch_passive_ioctl`]): the IOCTL buffer length, then
//! `Irp->UserBuffer`, then the packet's rules ([`amtptp_core::hid::feature`], NULL `reportBuffer`
//! included: KM-B16, C wrote or read through it). `GET_FEATURE` is the shared handler alone.

use amtptp_core::domain::FeatureChange;
use amtptp_core::hid::status::{NtStatus, STATUS_SUCCESS};

use crate::usb::mode::AppliedMode;
use crate::usb::state::DeviceState;
use crate::usb::wellspring::{ControlTransfer, set_wellspring_mode};

/// The change of a `SET_FEATURE` that decoded (`AmtPtpSetFeatures`; the decoding fails a report
/// 0x04 without byte 1 with `STATUS_INVALID_BUFFER_SIZE` and another ID with
/// `STATUS_NOT_SUPPORTED`):
///
/// - 0x04 (input mode):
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
///
/// Must run at `PASSIVE_LEVEL` (synchronous control transfers). The check of the mode flag and the
/// switch are one serialized step, so a concurrent `D0Entry`/`D0Exit` cannot run between them.
pub(crate) fn apply_feature_change<T: ControlTransfer + ?Sized>(
    state: &DeviceState,
    io: &mut T,
    change: FeatureChange,
) -> NtStatus {
    match change {
        FeatureChange::InputMode { ptp_input_on } => io.serialized(|io| {
            let before = state.mode();
            state.update_mode(|mode| mode.raw_requested = ptp_input_on);
            let target = if ptp_input_on {
                AppliedMode::Raw
            } else {
                AppliedMode::Mouse
            };
            if !before.in_d0 || before.applied == target {
                STATUS_SUCCESS
            } else {
                set_wellspring_mode(state, io, ptp_input_on)
            }
        }),
        FeatureChange::SelectiveReporting(switches) => {
            state.set_reporting(switches);
            STATUS_SUCCESS
        }
        FeatureChange::None => STATUS_SUCCESS,
    }
}

/// Whether the contacts the host last saw are stale after a `SET_FEATURE`: the trackpad no longer
/// sends raw frames, or surface reports are off.
pub(crate) fn contacts_stale(state: &DeviceState) -> bool {
    !state.mode().delivers_frames() || !state.reporting().surface
}
