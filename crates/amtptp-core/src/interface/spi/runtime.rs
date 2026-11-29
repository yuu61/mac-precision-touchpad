//! The state of an SPI trackpad that every callback reads without the pipeline lock: the reporting
//! clock and the PTP flags. Where the device is in its power cycle is under the lock
//! ([`crate::spi::session`]).

pub use crate::domain::ContactTracker;
use crate::hid::input::SPI_PTP_REPORT_LEN;
pub use crate::hid::read_tracker::{
    LowerReadOrigin, MAX_IN_FLIGHT_READS, PostSendAction, ReadTicket, ReadTracker, SuspendedReads,
};
use crate::hid::scan_time::ScanClock;

use crate::spi::device::SpiTrackpadInfo;
use crate::spi::feature::PtpSettings;
use crate::spi::input::{
    SpiPacket, check_declared_fingers, lower_read_length, report_bytes, valid_prefix,
};
use crate::spi::status::{NtStatus, STATUS_CANCELLED};

/// `WDF_TIMER_CONFIG.Period` of one-shot timers: 0.
pub const RECOVERY_TIMER_PERIOD: u32 = 0;
/// Completion status for every request `D0Exit` drains from `HidQueue` (Information 0).
pub const D0_EXIT_DRAIN_STATUS: NtStatus = STATUS_CANCELLED;

/// The reporting clock and the PTP flags of one SPI trackpad.
#[derive(Debug)]
pub struct DeviceRuntime {
    scan_clock: ScanClock,
    ptp: PtpSettings,
}

impl Default for DeviceRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceRuntime {
    /// The state at device creation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scan_clock: ScanClock::new(),
            ptp: PtpSettings::new(),
        }
    }

    /// Cached QPC frequency in ticks per second.
    pub fn qpc_frequency(&self) -> i64 {
        self.scan_clock.frequency()
    }

    /// Starts a new reporting session with the QPC frequency `frequency` (`D0Entry`, and whenever
    /// the device becomes configured).
    pub fn restart_clock(&self, frequency: i64) {
        self.scan_clock.restart(frequency);
    }

    /// The PTP flags (`PtpInputOn`, `PtpReportButton`, `PtpReportTouch`).
    pub const fn ptp_settings(&self) -> &PtpSettings {
        &self.ptp
    }

    /// Validates and decodes a completed lower read (`NT_SUCCESS(lower_status)` already verified by
    /// the caller) into a 30-byte SPI PTP report.
    ///
    /// # Errors
    /// Returns `STATUS_DEVICE_DATA_ERROR` if `information` is outside `46..=1024` or shorter than
    /// the declared finger count.
    pub fn complete_lower_read<F: FnOnce() -> i64>(
        &self,
        trackpad: &SpiTrackpadInfo,
        contacts: &mut ContactTracker,
        information: u64,
        buffer: &[u8],
        query_counter: F,
    ) -> Result<[u8; SPI_PTP_REPORT_LEN], NtStatus> {
        let length = lower_read_length(information)?;
        let packet = SpiPacket::new(valid_prefix(buffer, length));
        check_declared_fingers(&packet)?;
        let scan_time = self.scan_clock.sample(query_counter());
        Ok(report_bytes(
            &packet,
            trackpad,
            scan_time,
            self.ptp.effective_reporting(),
            contacts,
        ))
    }

    /// `SET_FEATURE` (see [`PtpSettings::set_feature`]).
    pub fn set_feature(
        &self,
        report_id: u8,
        report_buffer_len: u32,
        report: Option<&[u8]>,
    ) -> NtStatus {
        self.ptp.set_feature(report_id, report_buffer_len, report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_lower_buffer_reads_as_zero_packet() {
        use crate::hid::common::REPORTID_MULTITOUCH;
        use crate::hid::input::SpiPtpReport;
        use crate::spi::device::SPI_MODELS;
        use crate::spi::status::STATUS_DEVICE_DATA_ERROR;

        let rt = DeviceRuntime::new();
        let tp = SPI_MODELS[0].trackpad;
        let mut contacts = ContactTracker::new();

        let mut queried = false;
        let short = rt.complete_lower_read(&tp, &mut contacts, 45, &[], || {
            queried = true;
            7
        });
        assert_eq!(short, Err(STATUS_DEVICE_DATA_ERROR));
        assert!(!queried);
        assert_eq!(
            rt.complete_lower_read(&tp, &mut contacts, 46, &[], || 0),
            Err(STATUS_DEVICE_DATA_ERROR)
        );
        let report = rt.complete_lower_read(&tp, &mut contacts, 46, &[0; 46], || 0);
        assert_eq!(report, Ok(SpiPtpReport::EMPTY.to_bytes()));
        assert_eq!(
            report.ok().and_then(|bytes| bytes.first().copied()),
            Some(REPORTID_MULTITOUCH)
        );
    }
}
