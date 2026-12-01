//! The four KMDF drivers of the driver package.
//!
//! This is the one list of the drivers. The driver build script includes it to
//! name the binary in VERSIONINFO, and xtask includes it (`#[path]`) to package,
//! lint and check the drivers. xtask's tests check the other places that have to
//! name the drivers against it: the driver workspace members, the INF's
//! `[SourceDisksFiles]`, the CI scope script, the trace providers and the README.

/// One KMDF driver.
pub struct Driver {
    /// Cargo package name in the driver workspace.
    pub package: &'static str,
    /// Binary base name. Cargo builds `<binary>.dll`, the package ships
    /// `<binary>.sys`, and the trace provider is `<binary>TraceProvider`.
    pub binary: &'static str,
    /// VERSIONINFO `FileDescription`.
    pub description: &'static str,
}

/// The drivers in package order.
pub const DRIVERS: [Driver; 4] = [
    Driver {
        package: "amtptp-device-usb-km",
        binary: "AmtPtpDeviceUsbKm",
        description: "Apple Precision Touchpad Kernel Mode Driver",
    },
    Driver {
        package: "amtptp-device-spi-km",
        binary: "AmtPtpDeviceSpiKm",
        description: "Apple Precision Touchpad SPI Kernel Mode Driver",
    },
    Driver {
        package: "amtptp-hid-filter",
        binary: "AmtPtpHidFilter",
        description: "Apple Precision Touchpad HID Filter Driver",
    },
    Driver {
        package: "amtptp-bth-filter",
        binary: "AmtPtpBthFilter",
        description: "Apple Precision Touchpad Bluetooth Filter Driver",
    },
];
