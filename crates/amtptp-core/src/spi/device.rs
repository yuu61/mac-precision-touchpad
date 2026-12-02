//! Device identification: the SPI model table (`SPI_MODELS`: coordinate range and descriptor family of
//! every PID), `REPORT_TYPE`, and the `PrepareHardware` logic that fills the device configuration (C
//! `DEVICE_CONTEXT` fields `HidVendorID`, `HidProductID`, `HidVersionNumber`, `TrackpadInfo` and
//! `ReportType`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::hid::hidport::{HID_DEVICE_ATTRIBUTES_LEN, HidDeviceAttributes};

use crate::hid::status::{NtStatus, STATUS_NOT_FOUND, nt_success};

/// Apple's USB/SPI vendor ID (0x05AC), the `VendorId` of every config-table entry.
pub const APPLE_VENDOR_ID: u16 = 0x05ac;

/// `SPI_TRACKPAD_INFO` (Device.h): the coordinate range of one trackpad model.
///
/// C's input path read only `x_min` and `y_max` (spec §7.3). The port reads all four: each coordinate
/// is clamped to the span of its axis (SPI-B19, `input::build_report`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpiTrackpadInfo {
    /// `VendorId`.
    pub vendor_id: u16,
    /// `ProductId`.
    pub product_id: u16,
    /// `XMin`: subtracted from the raw X coordinate.
    pub x_min: i16,
    /// `XMax`: with `x_min`, the X span that X is clamped to.
    pub x_max: i16,
    /// `YMin`: with `y_max`, the Y span that Y is clamped to.
    pub y_min: i16,
    /// `YMax`: the raw Y coordinate is subtracted from it (Y is inverted).
    pub y_max: i16,
}

impl SpiTrackpadInfo {
    /// The all-zero value the KMDF-zeroed device context starts with.
    pub(crate) const ZERO: Self = Self {
        vendor_id: 0,
        product_id: 0,
        x_min: 0,
        x_max: 0,
        y_min: 0,
        y_max: 0,
    };
}

/// One SPI trackpad model: its coordinate range (with the PID) and its descriptor family. This is the
/// only place a PID is listed: identification ([`lookup_trackpad`]) and descriptor selection
/// ([`family_for_product`]) both read it, and the INF test in `xtask` checks that every SPI binding of the
/// INF resolves to an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpiModel {
    /// `SpiTrackpadConfigTable` entry: VID, PID and coordinate range.
    pub(crate) trackpad: SpiTrackpadInfo,
    /// The descriptor family (the C `HidProductID` switches of Hid.c).
    pub(crate) family: Family,
}

impl SpiModel {
    const fn apple(
        family: Family,
        product_id: u16,
        (x_min, x_max): (i16, i16),
        (y_min, y_max): (i16, i16),
    ) -> Self {
        Self {
            trackpad: SpiTrackpadInfo {
                vendor_id: APPLE_VENDOR_ID,
                product_id,
                x_min,
                x_max,
                y_min,
                y_max,
            },
            family,
        }
    }
}

/// Number of entries in [`SPI_MODELS`].
pub(crate) const SPI_MODEL_COUNT: usize = 9;

/// The SPI models: `SpiTrackpadConfigTable` (AppleDefinition.h:52-71, without its `{0}` terminator, in C
/// order) merged with the PID-to-family switches of Hid.c, which covered the same 9 PIDs.
///
/// PID 0x0280 is not an SPI trackpad: the INF binds it only to the USB KMDF driver.
pub(crate) static SPI_MODELS: [SpiModel; SPI_MODEL_COUNT] = [
    // MacBookPro11,1 / MacBookPro12,1
    SpiModel::apple(Family::F2, 0x0272, (-4750, 5280), (-150, 6730)),
    SpiModel::apple(Family::F2, 0x0273, (-4750, 5280), (-150, 6730)),
    // MacBook9
    SpiModel::apple(Family::F1, 0x0275, (-5087, 5579), (-128, 6089)),
    // MacBookPro14,1 / MacBookPro14,2
    SpiModel::apple(Family::F3a, 0x0276, (-6243, 6749), (-170, 7685)),
    SpiModel::apple(Family::F3a, 0x0277, (-6243, 6749), (-170, 7685)),
    // MacBookPro14,3
    SpiModel::apple(Family::F3b, 0x0278, (-7456, 7976), (-163, 9283)),
    // MacBook10
    SpiModel::apple(Family::F1, 0x0279, (-5087, 5579), (-128, 6089)),
    // MacBookAir7,2 fallback
    SpiModel::apple(Family::F1, 0x0290, (-5087, 5579), (-128, 6089)),
    SpiModel::apple(Family::F1, 0x0291, (-5087, 5579), (-128, 6089)),
];

/// The `PrepareHardware` table lookup (Device.c:244-259): the first entry whose `VendorId` **and**
/// `ProductId` both match.
///
/// C walks the table until the `{0}` terminator. No real entry has `VendorId == 0`, so iterating the 9
/// entries gives the same result for every input, including `vendor_id == 0` (no match), without any
/// sentinel-based indexing.
#[must_use]
pub fn lookup_trackpad(vendor_id: u16, product_id: u16) -> Option<&'static SpiTrackpadInfo> {
    SPI_MODELS
        .iter()
        .map(|model| &model.trackpad)
        .find(|e| e.vendor_id == vendor_id && e.product_id == product_id)
}

/// The descriptor family of an SPI model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// Series 1: PIDs 0x0275, 0x0279, 0x0290, 0x0291 (MacBook9/10, MacBookAir7,2 fallback).
    F1,
    /// Series 2: PIDs 0x0272, 0x0273 (MacBookPro11,1/12,1).
    F2,
    /// Series 3, 13-inch: PIDs 0x0276, 0x0277 (MacBookPro14,1/14,2).
    F3a,
    /// Series 3, 15-inch: PID 0x0278 (MacBookPro14,3).
    F3b,
}

/// The `HidProductID` switch of `AmtPtpGetHidDescriptor` / `AmtPtpGetReportDescriptor` (Hid.c:147-282,
/// 403-475): the family of the model with this PID (`SPI_MODELS`), or `None` for the `default:`
/// branch. Like C, the vendor ID is not checked.
#[must_use]
pub fn family_for_product(product_id: u16) -> Option<Family> {
    SPI_MODELS
        .iter()
        .find(|model| model.trackpad.product_id == product_id)
        .map(|model| model.family)
}

/// `REPORT_TYPE` (Device.h:40-44), kept as the raw 32-bit enum value.
///
/// The driver only ever stores 0 or 1, but the value is raw so that any other value behaves like C:
/// `IOCTL_HID_GET_REPORT_DESCRIPTOR` answers `STATUS_NOT_FOUND`, while `IOCTL_HID_GET_DEVICE_DESCRIPTOR`
/// does not look at it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReportType(pub u32);

impl ReportType {
    /// `PrecisionTouchpad` (0): the Touch Pad descriptor. The zeroed context starts with it.
    pub(crate) const PRECISION_TOUCHPAD: Self = Self(0);
    /// `Touchscreen` (1): the Touch Screen descriptor variant.
    pub(crate) const TOUCHSCREEN: Self = Self(1);
    /// `InvalidReportType` (0x7fffffff): a sizing sentinel that is never stored.
    pub const INVALID: Self = Self(0x7fff_ffff);
}

/// The configuration `PrepareHardware` fills in: the C `DEVICE_CONTEXT` fields `HidVendorID`,
/// `HidProductID`, `HidVersionNumber`, `TrackpadInfo` and `ReportType`.
///
/// It is written only at `PASSIVE_LEVEL` in `PrepareHardware` and read by the IOCTL handlers and the read
/// completion routine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceConfig {
    /// `HidVendorID`: the real VID from the lower `IOCTL_HID_GET_DEVICE_ATTRIBUTES` (never read by C).
    pub hid_vendor_id: u16,
    /// `HidProductID`: the real PID; selects the descriptors and is reported in the attributes.
    pub hid_product_id: u16,
    /// `HidVersionNumber`: the real version, reported in the attributes.
    pub hid_version_number: u16,
    /// `TrackpadInfo`: the matched config-table entry (all zero until a match).
    pub trackpad_info: SpiTrackpadInfo,
    /// `ReportType`: which report-descriptor variant to return.
    pub report_type: ReportType,
}

impl DeviceConfig {
    /// The zero-filled state KMDF gives a new device context.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hid_vendor_id: 0,
            hid_product_id: 0,
            hid_version_number: 0,
            trackpad_info: SpiTrackpadInfo::ZERO,
            report_type: ReportType::PRECISION_TOUCHPAD,
        }
    }

    /// `PrepareHardware` steps 1-3 (Device.c:210-265), after the synchronous lower
    /// `IOCTL_HID_GET_DEVICE_ATTRIBUTES` returned `lower_status` and filled `lower_attributes` (a
    /// zero-initialized 32-byte `HID_DEVICE_ATTRIBUTES`).
    ///
    /// - `!NT_SUCCESS(lower_status)` (warnings such as `STATUS_BUFFER_OVERFLOW` included): returns that
    ///   status and changes nothing.
    /// - Otherwise stores `HidVendorID`, `HidProductID` and `HidVersionNumber` **before** the lookup (so they
    ///   hold the lower values even on failure), then copies the matching table entry into
    ///   `trackpad_info`. No match returns `STATUS_NOT_FOUND` and leaves `trackpad_info` as it was.
    ///
    /// On `Err` the glue returns the status from `EvtDevicePrepareHardware` **without** touching the registry.
    ///
    /// # Errors
    /// Returns a failed `lower_status` or `STATUS_NOT_FOUND` for unsupported hardware.
    pub fn identify(
        &mut self,
        lower_status: NtStatus,
        lower_attributes: &[u8; HID_DEVICE_ATTRIBUTES_LEN],
    ) -> Result<(), NtStatus> {
        if !nt_success(lower_status) {
            return Err(lower_status);
        }
        let Some(attrs) = HidDeviceAttributes::from_bytes(lower_attributes) else {
            // Unreachable: the array is exactly HID_DEVICE_ATTRIBUTES_LEN bytes.
            return Err(STATUS_NOT_FOUND);
        };
        self.hid_vendor_id = attrs.vendor_id;
        self.hid_product_id = attrs.product_id;
        self.hid_version_number = attrs.version_number;
        match lookup_trackpad(attrs.vendor_id, attrs.product_id) {
            Some(info) => {
                self.trackpad_info = *info;
                Ok(())
            }
            None => Err(STATUS_NOT_FOUND),
        }
    }

    /// `PrepareHardware` step 4 (Device.c:268-303): applies the `DesiredReportType` value, if one was read
    /// (see [`desired_report_type_value`]).
    ///
    /// `Some(0)` selects `ReportType::PRECISION_TOUCHPAD`, `Some(1)` `ReportType::TOUCHSCREEN`; any
    /// other value, and `None` (missing key/value, or a value larger than 4 bytes), leaves `report_type`
    /// unchanged. That keeps the previous value on a re-start of the same device (preserved behavior).
    /// `PrepareHardware` then returns `STATUS_SUCCESS` regardless.
    pub const fn apply_desired_report_type(&mut self, value: Option<u32>) {
        match value {
            Some(0) => self.report_type = ReportType::PRECISION_TOUCHPAD,
            Some(1) => self.report_type = ReportType::TOUCHSCREEN,
            // C: Status = STATUS_INVALID_PARAMETER, then discarded.
            _ => {}
        }
    }
}

/// The [`DeviceConfig`] as it lives in the device context.
///
/// `PrepareHardware` writes the configuration at `PASSIVE_LEVEL`, and it runs again on every restart of the
/// same WDFDEVICE (stop/start, rebalance). The IOCTL handlers and the lower-read completion routine read
/// it at up to `DISPATCH_LEVEL`. They are not quiesced while `PrepareHardware` runs, because the default queue
/// is not power-managed and `D0Exit` does not cancel in-flight lower reads. C used plain fields, which is a
/// data race (SPI-B15).
///
/// The identity (vendor ID, product ID, version) and the matched model are one 64-bit word, so a
/// reader never sees the product ID of one start with the coordinate range of another. The range is
/// not stored: it is the model's row of `SPI_MODELS`, found again by its index. The report type is
/// a second atomic: it comes from the registry, independently of the device's identity. Readers take
/// one [`load`](Self::load) snapshot per request.
///
/// `Relaxed` ordering is enough: each word only needs to be untorn, and the PnP start IRP completing
/// before hidclass sends its first IOCTL already orders the first write before every read.
#[derive(Debug, Default)]
pub struct SharedDeviceConfig {
    /// `VID | PID << 16 | version << 32 | model << 48`, the model being the index into
    /// `SPI_MODELS` or [`NO_MODEL`].
    identity: AtomicU64,
    report_type: AtomicU32,
}

/// The model byte of a configuration with no matched model (`TrackpadInfo` all zero).
const NO_MODEL: u64 = 0xFF;

impl SharedDeviceConfig {
    /// The zero-filled state of a new device context ([`DeviceConfig::new`]).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            identity: AtomicU64::new(NO_MODEL << 48),
            report_type: AtomicU32::new(ReportType::PRECISION_TOUCHPAD.0),
        }
    }

    /// A snapshot of the configuration: the identity and its model from one atomic read.
    pub fn load(&self) -> DeviceConfig {
        let identity = self.identity.load(Ordering::Relaxed);
        DeviceConfig {
            hid_vendor_id: identity as u16,
            hid_product_id: (identity >> 16) as u16,
            hid_version_number: (identity >> 32) as u16,
            trackpad_info: model_info(identity),
            report_type: ReportType(self.report_type.load(Ordering::Relaxed)),
        }
    }

    /// `TrackpadInfo` only (what the lower-read completion routine reads).
    pub fn trackpad_info(&self) -> SpiTrackpadInfo {
        model_info(self.identity.load(Ordering::Relaxed))
    }

    /// Stores `config`. Only `PrepareHardware` calls this. A `trackpad_info` that is not a row of
    /// `SPI_MODELS` (which only a test can build: [`DeviceConfig::identify`] copies rows) is stored
    /// as no model, all zero.
    pub fn store(&self, config: &DeviceConfig) {
        let model = SPI_MODELS
            .iter()
            .position(|model| model.trackpad == config.trackpad_info)
            .map_or(NO_MODEL, |index| index as u64);
        let identity = u64::from(config.hid_vendor_id)
            | (u64::from(config.hid_product_id) << 16)
            | (u64::from(config.hid_version_number) << 32)
            | (model << 48);
        self.identity.store(identity, Ordering::Relaxed);
        self.report_type
            .store(config.report_type.0, Ordering::Relaxed);
    }
}

/// The `TrackpadInfo` of the model byte of an identity word: its row of [`SPI_MODELS`], or all zero.
fn model_info(identity: u64) -> SpiTrackpadInfo {
    SPI_MODELS
        .get(((identity >> 48) & 0xFF) as usize)
        .map_or(SpiTrackpadInfo::ZERO, |model| model.trackpad)
}

// The model byte holds every index and NO_MODEL.
const _: () = assert!(SPI_MODEL_COUNT < NO_MODEL as usize);

/// Name of the registry value read from the driver's `Parameters` key (driver-wide, not per device).
pub const DESIRED_REPORT_TYPE_VALUE_NAME: &str = "DesiredReportType";
/// `ValueLength` passed to `WdfRegistryQueryValue`: `sizeof(ULONG)`.
pub const DESIRED_REPORT_TYPE_VALUE_LEN: usize = 4;
/// `KEY_READ` (0x20019), the access mask for `WdfDriverOpenParametersRegistryKey`.
pub const PARAMETERS_KEY_ACCESS: u32 = 0x0002_0019;

/// Interprets the `WdfRegistryQueryValue(key, "DesiredReportType", 4, &value, ...)` result.
///
/// `data` must be the 4-byte value buffer **zero-initialized before the query** (SPI-B24, P2: C left it
/// uninitialized, so a 1-3 byte value had garbage upper bytes). The value type and returned length are not
/// checked, as in C, so any value of up to 4 bytes is accepted. Returns `None` when the query failed
/// (`!NT_SUCCESS`, e.g. missing value or `STATUS_BUFFER_OVERFLOW` for a larger value). When the key could
/// not be opened, [`crate::spi::io::prepare_hardware`] passes `None` to
/// [`DeviceConfig::apply_desired_report_type`] directly.
#[must_use]
pub const fn desired_report_type_value(
    query_status: NtStatus,
    data: [u8; DESIRED_REPORT_TYPE_VALUE_LEN],
) -> Option<u32> {
    if nt_success(query_status) {
        Some(u32::from_le_bytes(data))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The C `HidProductID` switch, kept as the oracle of [`family_for_product`].
    const fn c_family_switch(product_id: u16) -> Option<Family> {
        match product_id {
            0x0275 | 0x0279 | 0x0290 | 0x0291 => Some(Family::F1),
            0x0272 | 0x0273 => Some(Family::F2),
            0x0276 | 0x0277 => Some(Family::F3a),
            0x0278 => Some(Family::F3b),
            _ => None,
        }
    }

    #[test]
    fn model_table_reproduces_the_c_family_switch() {
        for pid in 0..=u16::MAX {
            assert_eq!(family_for_product(pid), c_family_switch(pid), "{pid:04x}");
            // The table and the switch covered the same PIDs.
            assert_eq!(
                lookup_trackpad(APPLE_VENDOR_ID, pid).is_some(),
                c_family_switch(pid).is_some(),
                "{pid:04x}"
            );
        }
    }

    #[test]
    fn table_matches_spec_section_8() {
        let pids: [u16; 9] = [
            0x0272, 0x0273, 0x0275, 0x0276, 0x0277, 0x0278, 0x0279, 0x0290, 0x0291,
        ];
        for (model, pid) in SPI_MODELS.iter().zip(pids) {
            assert_eq!(model.trackpad.vendor_id, APPLE_VENDOR_ID);
            assert_eq!(model.trackpad.product_id, pid);
            assert_eq!(family_for_product(pid), Some(model.family));
        }
        assert_eq!(lookup_trackpad(0x05ac, 0x0280), None);
        assert_eq!(lookup_trackpad(0, 0), None);
        assert_eq!(family_for_product(0x0280), None);
    }

    #[test]
    fn identify_stores_ids_before_lookup() {
        let mut cfg = DeviceConfig::new();
        let mut attrs = [0_u8; 32];
        attrs[..10].copy_from_slice(&[0x20, 0, 0, 0, 0xac, 0x05, 0x80, 0x02, 0x02, 0x01]);
        assert_eq!(cfg.identify(0, &attrs), Err(STATUS_NOT_FOUND));
        assert_eq!(cfg.hid_product_id, 0x0280);
        assert_eq!(cfg.hid_version_number, 0x0102);
        assert_eq!(cfg.trackpad_info, SpiTrackpadInfo::ZERO);
    }

    #[test]
    fn shared_config_round_trips_every_field() {
        let shared = SharedDeviceConfig::new();
        assert_eq!(shared.load(), DeviceConfig::new());
        let cfg = DeviceConfig {
            hid_vendor_id: 0x05ac,
            hid_product_id: 0x0278,
            hid_version_number: 0x0102,
            trackpad_info: *lookup_trackpad(APPLE_VENDOR_ID, 0x0278).expect("0278"),
            report_type: ReportType::TOUCHSCREEN,
        };
        shared.store(&cfg);
        assert_eq!(shared.load(), cfg);
        assert_eq!(shared.trackpad_info(), cfg.trackpad_info);
        // A failed re-identification keeps the earlier model next to the new product ID.
        let stale = DeviceConfig {
            hid_product_id: 0x9999,
            hid_version_number: 0xffff,
            ..cfg
        };
        shared.store(&stale);
        assert_eq!(shared.load(), stale);
        // A raw report type other than 0/1 survives the round trip (it selects no report descriptor).
        let odd = DeviceConfig {
            report_type: ReportType::INVALID,
            ..cfg
        };
        shared.store(&odd);
        assert_eq!(shared.load().report_type, ReportType::INVALID);
    }
}
