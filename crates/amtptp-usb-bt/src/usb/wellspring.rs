//! USB multitouch mode switching. Each device uses its own HID feature register.

use crate::wellspring::usb::UsbMsg;

use amtptp_core::hid::status::{NtStatus, STATUS_SUCCESS, nt_success};

use super::mode::AppliedMode;
use super::state::DeviceState;
use crate::usb::config::UsbModel;
use crate::wellspring::config::TrackpadType;

use crate::wellspring::usb::{MODE_SWITCH_TRANSFER_LEN as WELLSPRING_DATA_LEN, UsbSetupPacket};

/// The `GET_REPORT` setup packet for the given device.
#[must_use]
pub const fn wellspring_read_setup(cfg: &UsbModel) -> UsbSetupPacket {
    UsbMsg::for_type(cfg.profile.tp_type).read_setup()
}

/// The `SET_REPORT` setup packet for the given device.
#[must_use]
pub const fn wellspring_write_setup(cfg: &UsbModel) -> UsbSetupPacket {
    UsbMsg::for_type(cfg.profile.tp_type).write_setup()
}

/// Updates the mode byte in the data returned by `GET_REPORT`.
pub fn apply_mode_byte(cfg: &UsbModel, buf: &mut [u8; WELLSPRING_DATA_LEN], on: bool) {
    UsbMsg::for_type(cfg.profile.tp_type).apply_mode(buf, on);
}

/// A register update using the device's exclusively borrowed control buffer.
pub type ModeSwitch<'a> = dyn FnMut(UsbMsg, bool) -> NtStatus + 'a;

/// Runs the state check and any associated register updates under the device's mode lock.
pub trait ControlTransfer {
    /// Supplies a synchronous register operation at `PASSIVE_LEVEL` for the duration of the callback.
    fn serialized<R, F: FnOnce(&mut ModeSwitch<'_>) -> R>(&mut self, f: F) -> R;
}

/// The mode-retry timer (not in C).
pub trait ModeRetry {
    /// `WdfTimerStart` of the mode-retry timer with [`crate::usb::mode::MODE_RETRY_DUE_TIME`].
    fn start_mode_retry_timer(&mut self);
}

/// Switches the trackpad to raw frames (`on`) or mouse packets, and records the mode it is in now:
/// the requested one, or [`AppliedMode::Unknown`] when the switch failed. Type 3 has no mode
/// register and is always in raw mode. Call it inside [`ControlTransfer::serialized`].
pub fn set_wellspring_mode(state: &DeviceState, switch: &mut ModeSwitch<'_>, on: bool) -> NtStatus {
    let format = state.config().profile.tp_type;
    if format != TrackpadType::Type3 {
        let status = switch(UsbMsg::for_type(format), on);
        if !nt_success(status) {
            state.update_mode(|mode| mode.applied = AppliedMode::Unknown);
            return status;
        }
    }
    state.update_mode(|mode| {
        mode.applied = if on {
            AppliedMode::Raw
        } else {
            AppliedMode::Mouse
        };
    });
    STATUS_SUCCESS
}

/// What [`recover_mode`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    /// Nothing to recover any more: out of D0, mouse mode requested, or no mode register.
    Skipped,
    /// The trackpad was switched off and on again.
    Switched,
    /// The switch back to raw frames failed with this status.
    Failed(NtStatus),
}

/// Switches the trackpad off and on again, to get raw frames back. The requested mode and the power
/// state are checked under the lock, so a queued recovery cannot undo a mouse-mode request or send
/// a transfer after `D0Exit`.
pub fn recover_mode<T: ControlTransfer>(state: &DeviceState, io: &mut T) -> Recovered {
    io.serialized(|switch| {
        if !state.can_recover_mode() {
            return Recovered::Skipped;
        }
        let _off = set_wellspring_mode(state, switch, false);
        let on = set_wellspring_mode(state, switch, true);
        if nt_success(on) {
            Recovered::Switched
        } else {
            Recovered::Failed(on)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::config::FALLBACK_CONFIG;

    #[test]
    fn setup_packets_match_spec() {
        assert_eq!(
            wellspring_read_setup(&FALLBACK_CONFIG).to_bytes(),
            [0xa1, 0x01, 0x02, 0x03, 0x02, 0x00, 0x04, 0x00]
        );
        assert_eq!(
            wellspring_write_setup(&FALLBACK_CONFIG).to_bytes(),
            [0x21, 0x09, 0x02, 0x03, 0x02, 0x00, 0x04, 0x00]
        );
        assert!(wellspring_read_setup(&FALLBACK_CONFIG).is_device_to_host());
        assert!(!wellspring_write_setup(&FALLBACK_CONFIG).is_device_to_host());
    }

    #[test]
    fn mode_byte() {
        let mut buf = [0x02, 0x00, 0x33, 0x44];
        apply_mode_byte(&FALLBACK_CONFIG, &mut buf, true);
        assert_eq!(buf, [0x02, 0x01, 0x33, 0x44]);
        apply_mode_byte(&FALLBACK_CONFIG, &mut buf, false);
        assert_eq!(buf, [0x02, 0x00, 0x33, 0x44]);
    }
}
