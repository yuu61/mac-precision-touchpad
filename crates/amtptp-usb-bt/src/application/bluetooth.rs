//! Bluetooth device state, power transitions and lower-read recovery policy.

mod power;

use core::sync::atomic::{AtomicBool, Ordering};

use amtptp_core::hid::feature::{SelectiveReportBits, SelectiveReportState};
use amtptp_core::hid::scan_time::ScanClock;
use amtptp_core::hid::status::NtStatus;

pub use power::{Power, PowerState, SwitchCaller, SwitchFinished, SwitchStart, SwitchTicket};

/// Failed lower reads in a row that are re-issued at once by the work item, as C did (not in C: C had
/// no limit). Past this, a failed read waits for the 3 s recovery timer instead, so a lower driver that
/// fails every read immediately (a dropped link) cannot keep a worker thread in a zero-delay loop.
///
/// The limit dates from the detour, when this filter read `HidBth` beside the Bluetooth device's own
/// HIDCLASS: `HidBth` then failed the read sent right after HIDCLASS took a multi-finger packet with
/// `STATUS_DEVICE_DATA_ERROR`, singly or in pairs between successful reads, and waiting 3 s for each
/// (as the first version of this fix did) froze input for 3 s (`docs/rust-port/hidfilter.md`,
/// "Competing reader on Bluetooth"). Since the filter reads the vendor collection, the hardware
/// measurement saw no failed read; the limit stays as a bound for transient failures.
pub const MAX_IMMEDIATE_READ_RETRIES: u32 = 8;

/// What the completion routine does with a finished lower read, decided before any upper request is
/// touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowerReadClass {
    /// The read failed (P3 fix of HF-B7). C ignored the status, so a failed read with `Information == 0`
    /// took the [`Self::Empty`] path, whose work item issued the next read at once: a lower driver that
    /// fails every read (a Bluetooth link going down, a cancelled read) made a zero-delay loop between
    /// the work item and the completion. The port still re-issues at once, but only for
    /// [`crate::bluetooth::config::MAX_IMMEDIATE_READ_RETRIES`] failures in a row; then it waits for the 3 s
    /// recovery timer, while the device is in D0.
    Failed {
        /// The completion status.
        status: NtStatus,
    },
    /// A successful read of 0 bytes: enqueue the recovery work item, which issues a new read at
    /// `PASSIVE_LEVEL` (as in C).
    Empty,
    /// `Information` is larger than the read's buffer ([`crate::bluetooth::REPORT_BUFFER_SIZE`]), so it is not a packet
    /// length: start the 3 s recovery timer, as for [`Self::Malformed`] (P3 fix of HF-B29: C took the low
    /// 32 bits sign-extended, which made some of these values small valid lengths and others huge ones).
    Oversize,
    /// The first byte is not the multitouch report ID ([`crate::bluetooth::bth::MULTITOUCH_REPORT_ID`]):
    /// another report of the trackpad, e.g. a mouse-mode report after the trackpad restarted, or its battery
    /// status (P3 fix of HF-B8: C parsed such a packet as finger data when its length happened to fit,
    /// and otherwise stalled input for 3 s as a malformed packet). The packet is dropped; the recovery
    /// work item sends the mode switch again and issues the next read.
    OtherReport {
        /// The packet's first byte (0 for an empty buffer).
        report_id: u8,
    },
    /// `len < InputHeaderSize` or `(len - InputHeaderSize) % InputFingerSize != 0` (the header has 4
    /// bytes and a finger record 9): start the 3 s recovery timer.
    Malformed,
    /// A parseable multitouch packet of `length` bytes (`4 + 9n`, n >= 0, at most
    /// [`crate::bluetooth::REPORT_BUFFER_SIZE`]).
    Report {
        /// `Information`: the packet length.
        length: usize,
    },
}

/// The device-state change a `SET_FEATURE` asks for. The input report honours `PtpInputOn` and the two
/// selective-reporting switches (HF-B20).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureChange {
    /// Nothing changes (input mode other than 0 or 3).
    None,
    /// `PtpInputOn` = `ptp_input_on` (mode 3 = TRUE, mode 0 = FALSE).
    InputMode {
        /// New `PtpInputOn`.
        ptp_input_on: bool,
    },
    /// `PtpReportTouch` = bit 0 (Surface Switch), `PtpReportButton` = bit 1 (Button Switch) of report
    /// byte 1.
    SelectiveReporting {
        /// New `PtpReportButton`.
        button_report: bool,
        /// New `PtpReportTouch`.
        surface_report: bool,
    },
}

/// A plain copy of every [`DeviceState`] field, for tracing and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceSnapshot {
    /// `DeviceConfigured`.
    pub device_configured: bool,
    /// The data source is open: the glue has opened the vendor collection (`Col03`) that HIDCLASS
    /// delivers the multitouch reports on. It replaces C's `IsHidIoDetourCompleted` and
    /// `HidIoTarget != NULL` (the HIDCLASS detour is gone, `bth`).
    pub source_open: bool,
    /// `PtpInputOn`: written by `SET_FEATURE` 0x04 (`0x03` = TRUE, `0x00` = FALSE); gates PTP input
    /// reporting via [`DeviceState::effective_reporting`].
    pub ptp_input_on: bool,
    /// `PtpReportTouch`: the Surface Switch of `SET_FEATURE` 0x06; the input report honours it (P3 fix of
    /// HF-B20: C never read it).
    pub ptp_report_touch: bool,
    /// `PtpReportButton`: the Button Switch of `SET_FEATURE` 0x06; the input report honours it.
    pub ptp_report_button: bool,
    /// Cached QPC frequency in ticks per second.
    pub qpc_frequency: i64,
}

/// The non-handle fields of the C `DEVICE_CONTEXT` (spec 3.1) that are not constants, shared by
/// every callback.
///
/// The filter is installed only on the Bluetooth Magic Trackpad 2, so its `VendorID`, `ProductID`,
/// `VersionNumber` and the input layout (`InputHeaderSize` .. `Y`) are constants
/// ([`crate::infrastructure::magic_trackpad`]); C kept them here and wrote them at start.
///
/// The C driver reads and writes these fields without any lock from the parallel default queue, the
/// lower-read completion routine, the passive timer, the work item and the PnP/power callbacks. To keep
/// that behaviour without data races (port policy P2), every field is an atomic accessed with `Relaxed`
/// ordering, which is what the plain C loads and stores amount to. Put one `DeviceState` in the WDF
/// device context (initialize it with [`DeviceState::new`], which equals KMDF's zero-filled context).
///
/// `DeviceConfigured` shares one atomic word with whether the device is in D0, whether its data
/// source is open, the mode-switch claim and an epoch (not in C; see [`power`]).
///
/// The glue keeps the WDF handles (queues, timer, work item, lookaside list, I/O target) itself, and the
/// tracker of the lower reads in flight behind its own lock.
#[derive(Debug)]
pub struct DeviceState {
    /// The power word ([`power`]).
    power: PowerState,
    ptp_input_on: AtomicBool,
    reporting: SelectiveReportState,
    scan_clock: ScanClock,
}

impl Default for DeviceState {
    fn default() -> Self {
        Self::new()
    }
}

/// Work requested by the input state machine after a current-epoch read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadAction {
    /// Drop the completion while stopped.
    Drop,
    /// Reissue from the passive work item.
    Retry,
    /// Back off after repeated failures or malformed input.
    ArmTimer,
    /// Deliver a validated report of the given length.
    Deliver(usize),
}

impl DeviceState {
    /// Applies a classified read event and returns the work for the driver.
    pub fn on_read(&self, class: LowerReadClass) -> ReadAction {
        if !matches!(class, LowerReadClass::Failed { .. }) {
            self.power.note_read_completion();
        }
        match class {
            LowerReadClass::Failed { .. }
                if self.power.note_read_failure() <= MAX_IMMEDIATE_READ_RETRIES =>
            {
                ReadAction::Retry
            }
            LowerReadClass::Failed { .. } if !self.in_d0() => ReadAction::Drop,
            LowerReadClass::Failed { .. }
            | LowerReadClass::Oversize
            | LowerReadClass::Malformed => ReadAction::ArmTimer,
            LowerReadClass::Empty => ReadAction::Retry,
            LowerReadClass::OtherReport { .. } => {
                self.power.request_mode_switch();
                ReadAction::Retry
            }
            LowerReadClass::Report { length } => ReadAction::Deliver(length),
        }
    }

    /// Samples the current reporting session clock.
    pub fn sample_scan_time(&self, counter: i64) -> u16 {
        self.scan_clock.sample(counter)
    }

    /// All fields zero / FALSE except `ptp_input_on` and the two selective-reporting switches, which
    /// start on (`true` / [`SelectiveReportBits::POWER_ON`]) so PTP reports flow as soon as the
    /// multitouch mode switch completes unless the host explicitly switches to mouse mode (`0x04 = 0`)
    /// or disables switches (`0x06`).
    #[must_use]
    pub const fn new() -> Self {
        Self::with(&DeviceSnapshot {
            device_configured: false,
            source_open: false,
            ptp_input_on: true,
            ptp_report_touch: SelectiveReportBits::POWER_ON.surface_report,
            ptp_report_button: SelectiveReportBits::POWER_ON.button_report,
            qpc_frequency: 0,
        })
    }

    /// Initializes device state from a snapshot and starts a fresh reporting clock. The device is not in
    /// D0 (call `d0_entry`).
    #[must_use]
    pub const fn with(s: &DeviceSnapshot) -> Self {
        Self {
            power: PowerState::new(s.device_configured, s.source_open),
            ptp_input_on: AtomicBool::new(s.ptp_input_on),
            reporting: SelectiveReportState::new(SelectiveReportBits {
                surface_report: s.ptp_report_touch,
                button_report: s.ptp_report_button,
            }),
            scan_clock: ScanClock::with_frequency(s.qpc_frequency),
        }
    }

    /// Where the device is in its power and source cycles, and the mode-switch claim ([`power`]).
    pub const fn power(&self) -> &PowerState {
        &self.power
    }

    /// `DeviceConfigured`: the mode switch is done and upper reads may trigger lower reads.
    pub fn device_configured(&self) -> bool {
        self.power.load().configured()
    }

    /// Whether the device is in D0 (between `d0_entry` and `d0_exit`).
    pub fn in_d0(&self) -> bool {
        self.power.load().in_d0()
    }

    /// Whether the data source is open.
    pub fn source_open(&self) -> bool {
        self.power.load().source_open()
    }

    /// Reads every field (each with its own relaxed load).
    pub fn snapshot(&self) -> DeviceSnapshot {
        let reporting = self.reporting.load();
        DeviceSnapshot {
            device_configured: self.device_configured(),
            source_open: self.source_open(),
            ptp_input_on: self.ptp_input_on.load(Ordering::Relaxed),
            ptp_report_touch: reporting.surface_report,
            ptp_report_button: reporting.button_report,
            qpc_frequency: self.qpc_frequency(),
        }
    }

    /// Cached QPC frequency in ticks per second.
    pub fn qpc_frequency(&self) -> i64 {
        self.scan_clock.frequency()
    }

    /// Caches the QPC frequency and starts a new input-reporting session.
    pub fn set_qpc_frequency(&self, value: i64) {
        self.scan_clock.restart(value);
    }

    /// The selective-reporting switches configured by `SET_FEATURE` 0x06.
    pub fn selective_reporting(&self) -> SelectiveReportBits {
        self.reporting.load()
    }

    /// Effective input gates combining `ptp_input_on` (`SET_FEATURE` 0x04) with
    /// [`Self::selective_reporting`] (`SET_FEATURE` 0x06).
    pub fn effective_reporting(&self) -> SelectiveReportBits {
        if self.ptp_input_on.load(Ordering::Relaxed) {
            self.selective_reporting()
        } else {
            SelectiveReportBits {
                surface_report: false,
                button_report: false,
            }
        }
    }

    /// Back to power-on enabled state (`ptp_input_on = true` and [`SelectiveReportBits::POWER_ON`];
    /// `PrepareHardware`).
    pub fn reset_selective_reporting(&self) {
        self.ptp_input_on.store(true, Ordering::Relaxed);
        self.apply_feature_change(FeatureChange::SelectiveReporting {
            button_report: SelectiveReportBits::POWER_ON.button_report,
            surface_report: SelectiveReportBits::POWER_ON.surface_report,
        });
    }

    /// Applies a decoded `SET_FEATURE` ([`crate::bluetooth::decode_set_feature`]).
    pub fn apply_feature_change(&self, change: FeatureChange) {
        match change {
            FeatureChange::None => {}
            FeatureChange::InputMode { ptp_input_on } => {
                self.ptp_input_on.store(ptp_input_on, Ordering::Relaxed);
            }
            FeatureChange::SelectiveReporting {
                button_report,
                surface_report,
            } => {
                self.reporting.store(SelectiveReportBits {
                    surface_report,
                    button_report,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;
