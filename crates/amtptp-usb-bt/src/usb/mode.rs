//! The trackpad's report mode as the driver tracks it: which mode the host asked for, which one the
//! trackpad is in, and whether the device is in D0 (audit R4). Not in C, which kept only
//! `IsWellspringModeOn` and sent its mode switches whatever the power state.
//!
//! The three are one word ([`ModeState`]), read at any IRQL and changed under the mode lock, with one
//! exception: the reader completion, which runs at `DISPATCH_LEVEL`, records that a frame proved an
//! unknown mode raw. Every change is a compare-and-swap. Otherwise the reader only claims a mode
//! recovery ([`RecoveryClaim`]).

/// What the trackpad was last switched to, as far as the driver knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliedMode {
    /// Mouse packets: the power-on mode, after `D0Exit`, and after `SET_FEATURE` 0x04 mode 0.
    Mouse,
    /// Raw multitouch frames (`IsWellspringModeOn`).
    Raw,
    /// A mode switch failed, so the trackpad may be in either mode. Its packets tell: a frame proves
    /// raw mode (the reader then records [`AppliedMode::Raw`]), and a mouse packet starts a mode
    /// recovery.
    Unknown,
}

/// The requested and the applied mode, and whether the device is in D0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeState {
    /// From `D0Entry` to `D0Exit`. Only then is a mode switch sent: a `SET_FEATURE` 0x04 outside D0
    /// records the request, and `D0Entry` switches the trackpad to raw frames as it always does.
    pub in_d0: bool,
    /// The host wants raw frames: `D0Entry`, and `SET_FEATURE` 0x04 mode 3 (mode 0 clears it).
    pub raw_requested: bool,
    /// What the trackpad was last switched to.
    pub applied: AppliedMode,
}

impl ModeState {
    /// A device just created: out of D0, nothing requested, in mouse mode.
    pub(crate) const INITIAL: Self = Self {
        in_d0: false,
        raw_requested: false,
        applied: AppliedMode::Mouse,
    };

    const IN_D0: u8 = 1;
    const RAW_REQUESTED: u8 = 2;
    const APPLIED_SHIFT: u8 = 2;

    /// The state as one byte.
    #[must_use]
    pub(crate) const fn to_bits(self) -> u8 {
        let applied = match self.applied {
            AppliedMode::Mouse => 0,
            AppliedMode::Raw => 1,
            AppliedMode::Unknown => 2,
        };
        (if self.in_d0 { Self::IN_D0 } else { 0 })
            | (if self.raw_requested {
                Self::RAW_REQUESTED
            } else {
                0
            })
            | (applied << Self::APPLIED_SHIFT)
    }

    /// The state of a byte made by [`Self::to_bits`].
    #[must_use]
    pub(crate) const fn from_bits(bits: u8) -> Self {
        Self {
            in_d0: bits & Self::IN_D0 != 0,
            raw_requested: bits & Self::RAW_REQUESTED != 0,
            applied: match bits >> Self::APPLIED_SHIFT {
                0 => AppliedMode::Mouse,
                1 => AppliedMode::Raw,
                _ => AppliedMode::Unknown,
            },
        }
    }

    /// Whether the reader hands frames to the host: raw frames are requested, and the trackpad is
    /// not known to be in mouse mode.
    #[must_use]
    pub(crate) const fn delivers_frames(self) -> bool {
        self.raw_requested && !matches!(self.applied, AppliedMode::Mouse)
    }

    /// Whether the switch to raw frames is still owed: in D0, raw requested, and the last switch to
    /// raw failed (or was undone by a failed recovery).
    #[must_use]
    pub const fn owes_raw_switch(self) -> bool {
        self.in_d0 && self.raw_requested && !matches!(self.applied, AppliedMode::Raw)
    }
}

/// Mode recoveries in a row, without a valid frame in between, before the device is failed
/// (`WdfDeviceSetFailed(AttemptRestart)`). Not in C, which recovered on every mouse packet.
///
/// A recovery switches the trackpad off and on again, which itself may leave a mouse packet or two
/// in flight, so the budget allows a few more than one.
pub const MAX_MODE_RECOVERIES: u32 = 5;

/// Due time of the mode-retry timer: 1 s, relative, in 100 ns units (not in C). Started when the
/// switch to raw frames of `D0Entry` or of a mode recovery fails.
pub const MODE_RETRY_DUE_TIME: i64 = -10_000_000;

/// The answer to `crate::usb::state::DeviceState::claim_mode_recovery`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryClaim {
    /// The caller queues the mode-recovery work item.
    Queue,
    /// A recovery is queued or running already, or the budget is spent and the device failed.
    Pending,
    /// [`MAX_MODE_RECOVERIES`] recoveries in a row did not bring a frame: the caller fails the
    /// device. No recovery is claimed again until `D0Entry`.
    Exhausted,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_round_trip() {
        for in_d0 in [false, true] {
            for raw_requested in [false, true] {
                for applied in [AppliedMode::Mouse, AppliedMode::Raw, AppliedMode::Unknown] {
                    let mode = ModeState {
                        in_d0,
                        raw_requested,
                        applied,
                    };
                    assert_eq!(ModeState::from_bits(mode.to_bits()), mode);
                }
            }
        }
        assert_eq!(ModeState::INITIAL.to_bits(), 0);
    }

    #[test]
    fn frames_are_delivered_unless_mouse_mode_is_known() {
        let raw = |applied| ModeState {
            in_d0: true,
            raw_requested: true,
            applied,
        };
        assert!(raw(AppliedMode::Raw).delivers_frames());
        assert!(raw(AppliedMode::Unknown).delivers_frames());
        assert!(!raw(AppliedMode::Mouse).delivers_frames());
        let mouse = ModeState {
            raw_requested: false,
            ..raw(AppliedMode::Unknown)
        };
        assert!(!mouse.delivers_frames());
    }

    #[test]
    fn the_raw_switch_is_owed_only_in_d0() {
        let owed = ModeState {
            in_d0: true,
            raw_requested: true,
            applied: AppliedMode::Unknown,
        };
        assert!(owed.owes_raw_switch());
        assert!(
            !ModeState {
                in_d0: false,
                ..owed
            }
            .owes_raw_switch()
        );
        assert!(
            !ModeState {
                applied: AppliedMode::Raw,
                ..owed
            }
            .owes_raw_switch()
        );
        assert!(
            !ModeState {
                raw_requested: false,
                ..owed
            }
            .owes_raw_switch()
        );
    }
}

#[cfg(test)]
mod interleavings;
