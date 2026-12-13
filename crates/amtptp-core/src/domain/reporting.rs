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
    use crate::hid::feature::{SetFeaturePacket, decode_set_feature_packet};
    use crate::hid::status::{
        NtStatus, STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST, STATUS_NOT_SUPPORTED,
        STATUS_SUCCESS,
    };

    /// A `SET_FEATURE` as the drivers apply it: the packet decoded, then the change applied.
    fn set(
        s: &ReportingState,
        report_id: u8,
        report_buffer_len: u32,
        report: Option<&[u8]>,
    ) -> NtStatus {
        let report = report.map(|bytes| {
            let mut prefix = [0; 2];
            for (dst, src) in prefix.iter_mut().zip(bytes) {
                *dst = *src;
            }
            prefix
        });
        let packet = SetFeaturePacket {
            report_id,
            report_buffer_len,
            report,
        };
        match decode_set_feature_packet(&packet) {
            Ok(change) => {
                s.apply(change);
                STATUS_SUCCESS
            }
            Err(status) => status,
        }
    }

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

    #[test]
    fn null_report_buffer_paths() {
        // P2: C would dereference NULL here.
        let s = ReportingState::new();
        assert_eq!(set(&s, 4, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set(&s, 6, 2, None), STATUS_INVALID_DEVICE_REQUEST);
        assert_eq!(set(&s, 9, 2, None), STATUS_NOT_SUPPORTED);
        // Nothing inside reportBufferLen is read.
        assert_eq!(set(&s, 6, 1, None), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::POWER_ON);
        assert_eq!(set(&s, 4, 0, None), STATUS_INVALID_BUFFER_SIZE);
        assert!(s.input_on());
    }

    #[test]
    fn selective_reporting_reads_byte_one() {
        let s = ReportingState::new();
        for byte in 0..4_u8 {
            assert_eq!(set(&s, 6, 2, Some(&[6, byte])), STATUS_SUCCESS);
            assert_eq!(
                s.switches(),
                Reporting {
                    surface: byte & 1 != 0,
                    button: byte & 2 != 0,
                }
            );
        }
        // A byte the glue did not copy reads as 0.
        assert_eq!(set(&s, 6, 2, Some(&[6])), STATUS_SUCCESS);
        assert_eq!(s.switches(), Reporting::OFF);
        s.reset();
        assert_eq!(s.switches(), Reporting::POWER_ON);
    }

    #[test]
    fn short_mode_report_fails_and_mode_gates_reporting() {
        let s = ReportingState::new();
        assert_eq!(s.effective(), Reporting::POWER_ON);
        // reportBufferLen 1: byte 1 is past the report. The request fails and changes nothing.
        assert_eq!(set(&s, 4, 1, Some(&[4, 3])), STATUS_INVALID_BUFFER_SIZE);
        assert!(s.input_on());
        assert_eq!(set(&s, 4, 2, Some(&[4, 0])), STATUS_SUCCESS);
        assert!(!s.input_on());
        assert_eq!(s.effective(), Reporting::OFF);
        assert_eq!(set(&s, 4, 2, Some(&[4, 3])), STATUS_SUCCESS);
        assert!(s.input_on());
        assert_eq!(s.effective(), Reporting::POWER_ON);
    }
}
