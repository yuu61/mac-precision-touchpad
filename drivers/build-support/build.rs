//! Configures the KMDF link and embeds VERSIONINFO for the selected driver.

mod driver_list;
mod version;

/// Also the first step of the Bluetooth lower filter's own build script, which includes this file.
pub(crate) fn main() -> Result<(), Box<dyn core::error::Error>> {
    let package = env!("CARGO_PKG_NAME");
    let driver = driver_list::DRIVERS
        .iter()
        .find(|driver| driver.package == package)
        .ok_or_else(|| format!("unknown driver package {package}"))?;
    println!("cargo::rerun-if-changed=Cargo.toml");
    wdk_build::configure_wdk_binary_build()?;
    version::embed_driver_version(&format!("{}.sys", driver.binary), driver.description)
}
