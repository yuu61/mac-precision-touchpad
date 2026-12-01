//! What the host asks the input reports to carry: the input mode of `SET_FEATURE` 0x04 and the
//! selective-reporting switches of `SET_FEATURE` 0x06, kept the same way by the SPI, USB and
//! Bluetooth drivers.
//!
//! The reports are decoded by [`crate::hid::feature::decode_set_feature`]. USB applies the input mode
//! to the trackpad itself (it switches between mouse and raw frames), so it only keeps the switches
//! here; SPI and Bluetooth gate their input reports with [`ReportingState::effective`].

use core::sync::atomic::{AtomicU8, Ordering};

use super::Reporting;

/// The change a `SET_FEATURE` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureChange {
    /// Nothing changes: an input mode other than mouse (0) or PTP (3), or a report 0x06 without its
    /// switch byte.
    None,
    /// Input mode (0x04): `ptp_input_on` is true for PTP mode (3), false for mouse mode (0). This is
    /// `PtpInputOn` of the C drivers.
    InputMode {
        /// PTP mode (3) rather than mouse mode (0).
        ptp_input_on: bool,
    },
    /// Selective reporting (0x06): the Surface and Button Switches.
    SelectiveReporting(Reporting),
}

const SURFACE: u8 = 0x01;
const BUTTON: u8 = 0x02;
const INPUT_ON: u8 = 0x04;
const SWITCHES: u8 = SURFACE | BUTTON;

const fn encode(input_on: bool, switches: Reporting) -> u8 {
    (if input_on { INPUT_ON } else { 0 })
        | (if switches.surface { SURFACE } else { 0 })
        | (if switches.button { BUTTON } else { 0 })
}

const fn switches_of(byte: u8) -> Reporting {
    Reporting {
        surface: byte & SURFACE != 0,
        button: byte & BUTTON != 0,
    }
}

/// `PtpInputOn` and the two selective-reporting switches in one atomic byte, so that a reader always
/// sees the settings of whole `SET_FEATURE` requests. `SET_FEATURE` runs concurrently with the read
/// path (any IRQL up to `DISPATCH_LEVEL`); the accesses are `Relaxed`, like the plain loads and stores
/// of the C context fields they replace.
#[derive(Debug)]
pub struct ReportingState(AtomicU8);

impl Default for ReportingState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReportingState {
    /// The power-on settings: PTP mode and [`Reporting::POWER_ON`].
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self::with(true, Reporting::POWER_ON)
    }

    /// Settings restored from a copy (tests and the C-oracle replays).
    #[must_use]
    pub const fn with(input_on: bool, switches: Reporting) -> Self {
        Self(AtomicU8::new(encode(input_on, switches)))
    }

    /// Back to the power-on settings (`PrepareHardware`).
    pub fn reset(&self) {
        self.0
            .store(encode(true, Reporting::POWER_ON), Ordering::Relaxed);
    }

    /// `PtpInputOn`: PTP mode rather than mouse mode.
    pub fn input_on(&self) -> bool {
        self.0.load(Ordering::Relaxed) & INPUT_ON != 0
    }

    /// The switches of the last `SET_FEATURE` 0x06.
    pub fn switches(&self) -> Reporting {
        switches_of(self.0.load(Ordering::Relaxed))
    }

    /// What the input reports carry: the switches in PTP mode, nothing in mouse mode.
    pub fn effective(&self) -> Reporting {
        let byte = self.0.load(Ordering::Relaxed);
        if byte & INPUT_ON == 0 {
            Reporting::OFF
        } else {
            switches_of(byte)
        }
    }

    /// Applies a decoded `SET_FEATURE`.
    pub fn apply(&self, change: FeatureChange) {
        match change {
            FeatureChange::None => {}
            FeatureChange::InputMode { ptp_input_on: true } => {
                self.0.fetch_or(INPUT_ON, Ordering::Relaxed);
            }
            FeatureChange::InputMode {
                ptp_input_on: false,
            } => {
                self.0.fetch_and(!INPUT_ON, Ordering::Relaxed);
            }
            FeatureChange::SelectiveReporting(switches) => {
                let bits = encode(false, switches);
                let mut current = self.0.load(Ordering::Relaxed);
                loop {
                    match self.0.compare_exchange_weak(
                        current,
                        (current & !SWITCHES) | bits,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return,
                        Err(actual) => current = actual,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SURFACE_ONLY: Reporting = Reporting {
        surface: true,
        button: false,
    };

    #[test]
    fn starts_in_ptp_mode_with_both_switches_on() {
        let state = ReportingState::new();
        assert!(state.input_on());
        assert_eq!(state.switches(), Reporting::POWER_ON);
        assert_eq!(state.effective(), Reporting::POWER_ON);
    }

    #[test]
    fn mouse_mode_hides_the_switches_without_changing_them() {
        let state = ReportingState::new();
        state.apply(FeatureChange::SelectiveReporting(SURFACE_ONLY));
        state.apply(FeatureChange::InputMode {
            ptp_input_on: false,
        });
        assert_eq!(state.effective(), Reporting::OFF);
        assert_eq!(state.switches(), SURFACE_ONLY);
        state.apply(FeatureChange::InputMode { ptp_input_on: true });
        assert_eq!(state.effective(), SURFACE_ONLY);
    }

    #[test]
    fn switches_keep_the_input_mode_and_reset_restores_power_on() {
        let state = ReportingState::with(false, Reporting::POWER_ON);
        state.apply(FeatureChange::SelectiveReporting(Reporting::OFF));
        assert!(!state.input_on());
        state.apply(FeatureChange::None);
        assert_eq!(state.switches(), Reporting::OFF);
        state.reset();
        assert!(state.input_on());
        assert_eq!(state.effective(), Reporting::POWER_ON);
    }
}
