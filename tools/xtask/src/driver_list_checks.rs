//! Checks the places that have to name the drivers against `driver_list::DRIVERS`.
//!
//! The INF's `[SourceDisksFiles]` is checked in `package/tests.rs`.

use std::fs;
use std::path::PathBuf;

use crate::driver_list::DRIVERS;
use crate::drivers::{LIBRARIES, toml_value};
use crate::paths::repo_root;

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The strings of `text` quoted with `quote`, in order.
fn quoted(text: &str, quote: char) -> Vec<&str> {
    text.split(quote).skip(1).step_by(2).collect()
}

/// The text between `start` and the next `end` after it.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = text
        .split_once(start)
        .unwrap_or_else(|| panic!("no `{start}`"));
    rest.split_once(end)
        .unwrap_or_else(|| panic!("no `{end}` after `{start}`"))
        .0
}

/// The member directories of the driver workspace, in manifest order.
fn workspace_members() -> Vec<PathBuf> {
    let manifest = read("drivers/Cargo.toml");
    quoted(between(&manifest, "\nmembers = [", "]"), '"')
        .into_iter()
        .map(|member| repo_root().join("drivers").join(member))
        .collect()
}

/// The member directories of the drivers: the members before the libraries.
fn driver_members() -> Vec<PathBuf> {
    let mut members = workspace_members();
    members.truncate(DRIVERS.len());
    members
}

fn unquote(value: &str) -> &str {
    value.trim_matches('"')
}

/// The members are the listed drivers, then the listed libraries. Each driver names its package
/// and its `[lib]` (the binary) as listed, and each library its package.
#[test]
fn driver_workspace_members_are_the_listed_drivers() {
    let members = workspace_members();
    assert_eq!(members.len(), DRIVERS.len() + LIBRARIES.len());
    let (drivers, libraries) = members.split_at(DRIVERS.len());
    for (member, library) in libraries.iter().zip(LIBRARIES) {
        let path = member.join("Cargo.toml");
        let manifest = fs::read_to_string(&path).unwrap();
        let package = toml_value(&manifest, "package", "name").unwrap();
        assert_eq!(unquote(&package), library, "{}", path.display());
    }
    for (member, driver) in drivers.iter().zip(&DRIVERS) {
        let path = member.join("Cargo.toml");
        let manifest = fs::read_to_string(&path).unwrap();
        let ctx = path.display();
        let package = toml_value(&manifest, "package", "name").unwrap();
        assert_eq!(unquote(&package), driver.package, "{ctx}");
        let lib = toml_value(&manifest, "lib", "name").unwrap();
        assert_eq!(unquote(&lib), driver.binary, "{ctx}");
    }
}

/// `(name, id)` of the crate root's `define_provider!`.
fn trace_provider(lib_rs: &str) -> (String, String) {
    let call = between(lib_rs, "define_provider!(", ");");
    let strings = quoted(call, '"');
    assert_eq!(strings.len(), 2, "define_provider!({call});");
    assert!(call.contains("id(\""), "define_provider!({call});");
    (strings[0].to_owned(), strings[1].to_ascii_uppercase())
}

/// Each driver's trace provider is `<binary>TraceProvider`, and the WPR profile collects
/// exactly those providers and lists them in its header comment. Each provider asks for nonpaged
/// buffers: WPR's default paged buffers take no event from a kernel-mode provider.
#[test]
fn trace_providers_match_the_wpr_profile() {
    let profile = read("tools/tracing/AmtPtpDevice.wprp");
    let header = between(&profile, "<!--", "-->");
    let header_rows: Vec<Vec<&str>> = header
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|words| words.len() == 3)
        .collect();
    for (member, driver) in driver_members().iter().zip(&DRIVERS) {
        let lib_rs = fs::read_to_string(member.join("lib.rs")).unwrap();
        let (name, id) = trace_provider(&lib_rs);
        assert_eq!(name, format!("{}TraceProvider", driver.binary));
        let element = format!(
            "<EventProvider Id=\"EventProvider_{name}\" Name=\"{id}\" NonPagedMemory=\"true\" />"
        );
        assert!(profile.contains(&element), "WPR profile has no {element}");
        let reference = format!("<EventProviderId Value=\"EventProvider_{name}\" />");
        assert!(
            profile.contains(&reference),
            "WPR profile has no {reference}"
        );
        let row = [
            name.as_str(),
            id.as_str(),
            &format!("{}.sys", driver.binary),
        ];
        assert!(
            header_rows.iter().any(|words| words == &row),
            "WPR profile header does not list {row:?}"
        );
    }
    assert_eq!(profile.matches("<EventProvider ").count(), DRIVERS.len());
    assert_eq!(profile.matches("<EventProviderId ").count(), DRIVERS.len());
    assert_eq!(header_rows.len(), DRIVERS.len());
}

/// The CI scope script maps changed files to these packages.
#[test]
fn ci_scope_lists_the_drivers() {
    let script = read(".github/scripts/rust-ci-scope.ps1");
    let all = quoted(between(&script, "$AllKmPackages = @(", ")"), '\'');
    let packages: Vec<&str> = DRIVERS.iter().map(|driver| driver.package).collect();
    assert_eq!(all, packages);
    // The GPLv2 drivers that use `amtptp-usb-bt`: all but the MIT SPI driver.
    let usb_bt = quoted(between(&script, "$UsbBluetoothPackages = @(", ")"), '\'');
    let gpl: Vec<&str> = packages
        .into_iter()
        .filter(|package| *package != "amtptp-device-spi-km")
        .collect();
    assert_eq!(usb_bt, gpl);
}

/// The CI scope script's host packages are the host workspace's members, in order, so a new
/// member's tests and Clippy run in CI.
#[test]
fn ci_scope_lists_the_host_packages() {
    let manifest = read("Cargo.toml");
    let members: Vec<String> = quoted(between(&manifest, "\nmembers = [", "]"), '"')
        .into_iter()
        .map(|member| {
            let manifest = read(&format!("{member}/Cargo.toml"));
            let name = toml_value(&manifest, "package", "name").unwrap();
            unquote(&name).to_owned()
        })
        .collect();
    let script = read(".github/scripts/rust-ci-scope.ps1");
    let listed = quoted(between(&script, "$AllHostPackages = @(", ")"), '\'');
    assert_eq!(listed, members);
}

/// The README's driver table lists the binaries in package order.
#[test]
fn readme_lists_the_drivers() {
    let readme = read("README.md");
    let listed: Vec<&str> = readme
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once(".sys`"))
        .map(|(binary, _)| binary)
        .collect();
    let binaries: Vec<&str> = DRIVERS.iter().map(|driver| driver.binary).collect();
    assert_eq!(listed, binaries);
}
