//! `cargo xtask install` and `cargo xtask uninstall`: put the driver package on the device nodes
//! with pnputil, and check where it went.
//!
//! `pnputil /add-driver <inf> /install` updates the present device nodes the INF matches and marks
//! the absent ones for reinstall (`CONFIGFLAG_REINSTALL`), so they take the best driver when they
//! next appear. With a Bluetooth Magic Trackpad 2 connected, the install restarts the BTHENUM node,
//! which removes its HID children for a few seconds. When a child disappears between pnputil's
//! enumeration and its install, pnputil skips it without the mark, and the child comes back with the
//! old driver. `setupapi.dev.log` showed this for Col01 in 4 of 9 double runs; each time the second
//! run installed it. So `install` checks every matching node after each run and runs pnputil again,
//! at most [`RUNS`] times in all.
//!
//! pnputil's text output is localized, so nothing here reads it. The decisions use exit codes, the
//! package's INF, and properties that Windows PowerShell reads (`Get-PnpDevice`,
//! `Get-PnpDeviceProperty`, `Get-WindowsDriver`, `Get-AuthenticodeSignature`; see `system.rs`).

mod system;
#[cfg(test)]
mod tests;

use core::time::Duration;
use std::fs;
use std::path::Path;

use crate::cli::{Arch, UninstallOpts, parse_driver_version};
use crate::inf::{self, DriverVer};
use crate::package::{PACKAGE, inx};
use crate::paths::package_arch_dir;
use crate::process;

/// `CONFIGFLAG_REINSTALL` (`regstr.h`): the node installs its best driver again when it next starts.
const CONFIGFLAG_REINSTALL: u32 = 0x20;

/// pnputil: no device was updated (none present, or each has a better driver).
const ERROR_NO_MORE_ITEMS: i32 = 259;
/// pnputil: done, and a reboot finishes it.
const ERROR_SUCCESS_REBOOT_REQUIRED: i32 = 3010;

/// The signer of the upstream C driver packages (WHCP attested). The Rust packages are signed by
/// whoever builds them.
const UPSTREAM_SIGNER: &str = "Microsoft Windows Hardware Compatibility Publisher";

/// pnputil runs of one `install`, at most.
pub const RUNS: u32 = 3;
/// After each pnputil run, the wait before the nodes are read.
const SETTLE: Duration = Duration::from_secs(2);
/// While a present node is still installing, read the nodes again after this, at most `POLLS` times.
/// A read takes about 5 s itself (`system.rs`).
const POLL: Duration = Duration::from_secs(1);
const POLLS: u32 = 10;

/// A device node that one of the INF's hardware IDs matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub instance_id: String,
    pub present: bool,
    pub config_flags: u32,
    /// `oemNN.inf`; empty without a driver.
    pub inf_path: String,
    /// `a.b.c.d`; empty without a driver.
    pub version: String,
    /// `yyyy-mm-dd`; empty without a driver.
    pub date: String,
    pub provider: String,
}

/// An `AmtPtpDevice.inf` package in the driver store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// `oemNN.inf`.
    pub published: String,
    pub version: String,
    /// `yyyy-mm-dd`.
    pub date: String,
    /// The simple name of the catalog's signer.
    pub signer: String,
}

/// What `install` and `uninstall` ask of the system, behind one seam so the host tests can drive
/// them without pnputil, devices or waiting.
pub trait Pnp {
    /// `pnputil /add-driver <inf> /install`: its exit code.
    fn add_driver(&mut self, inf: &Path) -> Result<i32, String>;
    /// `pnputil /delete-driver <published> /uninstall`: its exit code.
    fn delete_driver(&mut self, published: &str) -> Result<i32, String>;
    /// Every device node, present or not, with one of `hardware_ids`.
    fn nodes(&mut self, hardware_ids: &[String]) -> Result<Vec<Node>, String>;
    /// The `AmtPtpDevice.inf` packages in the driver store.
    fn packages(&mut self) -> Result<Vec<Package>, String>;
    fn wait(&mut self, time: Duration);
}

/// The package being installed, as a node's driver properties show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub version: [u16; 4],
    pub date: [u16; 3],
    pub provider: String,
}

impl Target {
    pub fn from_inf(text: &str) -> Result<Self, String> {
        let driver_ver = DriverVer::from_inf(text)?;
        Ok(Self {
            version: parse_driver_version(&driver_ver.version)?,
            date: driver_ver.ymd()?,
            provider: inf::provider(text).ok_or("no Provider in the INF")?,
        })
    }

    fn version_text(&self) -> String {
        let [a, b, c, d] = self.version;
        format!("{a}.{b}.{c}.{d}")
    }
}

/// Where a node stands after a pnputil run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Runs the package's version.
    Updated,
    /// Absent and marked for reinstall: takes the best driver when it next appears.
    Pending,
    /// Present and marked for reinstall: Plug and Play is installing it.
    Installing,
    /// Neither: pnputil skipped it.
    Missed,
    /// Runs a newer driver of the package's provider (by date, then version), which outranks it.
    Outranked,
}

impl State {
    const fn name(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Pending => "pending",
            Self::Installing => "installing",
            Self::Missed => "missed",
            Self::Outranked => "outranked",
        }
    }
}

/// `[year, month, day]` of `yyyy-mm-dd`.
fn iso_date(date: &str) -> Option<[u16; 3]> {
    let mut parts = date.split('-').map(str::parse::<u16>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(y)), Some(Ok(m)), Some(Ok(d)), None) => Some([y, m, d]),
        _ => None,
    }
}

pub fn classify(node: &Node, target: &Target) -> State {
    let version = parse_driver_version(&node.version).ok();
    if version == Some(target.version) {
        return State::Updated;
    }
    if node.provider == target.provider
        && let (Some(version), Some(date)) = (version, iso_date(&node.date))
        && (date, version) > (target.date, target.version)
    {
        return State::Outranked;
    }
    match (node.present, node.config_flags & CONFIGFLAG_REINSTALL != 0) {
        (false, true) => State::Pending,
        (true, true) => State::Installing,
        _ => State::Missed,
    }
}

/// The result of a successful install.
#[derive(Debug, PartialEq, Eq)]
pub struct Installed {
    pub runs: u32,
    pub reboot: bool,
    pub updated: usize,
    pub pending: usize,
}

/// The `install` command: the signed package of the host architecture.
pub fn install() -> Result<(), String> {
    let inf = package_arch_dir(Arch::host())
        .join(PACKAGE)
        .join(format!("{PACKAGE}.inf"));
    process::require_file(
        &inf,
        " (build and sign it first: cargo xtask package --release --driver-version <a.b.c.d> --sign ...)",
    )?;
    let text =
        fs::read_to_string(&inf).map_err(|e| format!("cannot read {}: {e}", inf.display()))?;
    let target = Target::from_inf(&text)?;
    let ids = inf::hardware_ids(&text);
    system::require_elevated()?;
    let installed = install_with(&mut system::System, &inf, &target, &ids)?;
    let version = target.version_text();
    if installed.updated + installed.pending == 0 {
        println!(
            "xtask: no device node matches the INF yet; {version} is in the driver store and \
             installs when a device appears"
        );
    } else {
        println!(
            "xtask: {version} is the driver of {} device node(s), present or not; {} absent node(s) \
             take it when they next appear ({} pnputil run(s))",
            installed.updated, installed.pending, installed.runs
        );
    }
    if installed.reboot {
        println!("xtask: pnputil asks for a reboot to finish the install");
    }
    Ok(())
}

/// Run pnputil until no node is missed, at most [`RUNS`] times.
pub fn install_with<P: Pnp>(
    pnp: &mut P,
    inf: &Path,
    target: &Target,
    hardware_ids: &[String],
) -> Result<Installed, String> {
    let version = target.version_text();
    let mut reboot = false;
    let mut missed = Vec::new();
    for run in 1..=RUNS {
        match pnp.add_driver(inf)? {
            0 | ERROR_NO_MORE_ITEMS => {}
            ERROR_SUCCESS_REBOOT_REQUIRED => reboot = true,
            code => return Err(format!("pnputil /add-driver failed (exit code {code})")),
        }
        pnp.wait(SETTLE);
        let mut nodes = pnp.nodes(hardware_ids)?;
        let mut polls = 0;
        while polls < POLLS
            && nodes
                .iter()
                .any(|n| classify(n, target) == State::Installing)
        {
            pnp.wait(POLL);
            nodes = pnp.nodes(hardware_ids)?;
            polls += 1;
        }
        println!("xtask: device nodes after pnputil run {run} (package {version}):");
        for node in &nodes {
            println!(
                "  {:<10} {:<7} flags 0x{:02x}  {:<11} {:<16} {}",
                classify(node, target).name(),
                if node.present { "present" } else { "absent" },
                node.config_flags,
                node.inf_path,
                node.version,
                node.instance_id
            );
        }
        let outranked = with_state(&nodes, target, &[State::Outranked]);
        if !outranked.is_empty() {
            return Err(format!(
                "a newer driver of {} outranks {version} on {}; give the package a higher \
                 version with `cargo xtask package --driver-version <a.b.c.d>`",
                target.provider,
                outranked.join(", ")
            ));
        }
        missed = with_state(&nodes, target, &[State::Missed, State::Installing]);
        if missed.is_empty() {
            let count = |state| {
                nodes
                    .iter()
                    .filter(|n| classify(n, target) == state)
                    .count()
            };
            return Ok(Installed {
                runs: run,
                reboot,
                updated: count(State::Updated),
                pending: count(State::Pending),
            });
        }
        if run < RUNS {
            println!(
                "xtask: {} device node(s) missed {version}; running pnputil again",
                missed.len()
            );
        }
    }
    Err(format!(
        "after {RUNS} pnputil runs, these device nodes still miss {version}: {}",
        missed.join(", ")
    ))
}

fn with_state(nodes: &[Node], target: &Target, states: &[State]) -> Vec<String> {
    nodes
        .iter()
        .filter(|n| states.contains(&classify(n, target)))
        .map(|n| n.instance_id.clone())
        .collect()
}

/// The `uninstall` command.
pub fn uninstall(opts: &UninstallOpts) -> Result<(), String> {
    let text =
        fs::read_to_string(inx()).map_err(|e| format!("cannot read the INF template: {e}"))?;
    let ids = inf::hardware_ids(&text);
    system::require_elevated()?;
    uninstall_with(&mut system::System, &ids, opts.all)
}

fn is_upstream(package: &Package) -> bool {
    package.signer == UPSTREAM_SIGNER
}

/// The packages to delete, in order, and the ones kept. Packages no node uses go first: deleting
/// them reinstalls nothing. Then the ones in use, oldest first: a node falls back to the best
/// package left, so the node on the newest package is reinstalled only once, at the end.
pub fn plan_uninstall<'a>(
    packages: &'a [Package],
    nodes: &[Node],
    all: bool,
) -> (Vec<&'a Package>, Vec<&'a Package>) {
    let (kept, mut delete): (Vec<&Package>, Vec<&Package>) =
        packages.iter().partition(|p| !all && is_upstream(p));
    delete.sort_by_key(|p| {
        let in_use = nodes
            .iter()
            .any(|n| n.inf_path.eq_ignore_ascii_case(&p.published));
        (
            in_use,
            iso_date(&p.date),
            parse_driver_version(&p.version).ok(),
        )
    });
    (delete, kept)
}

pub fn uninstall_with<P: Pnp>(
    pnp: &mut P,
    hardware_ids: &[String],
    all: bool,
) -> Result<(), String> {
    let packages = pnp.packages()?;
    let nodes = pnp.nodes(hardware_ids)?;
    let (delete, kept) = plan_uninstall(&packages, &nodes, all);
    for package in &kept {
        println!(
            "xtask: keeping {} ({}, {}): the upstream C driver, signed by {}; `--all` deletes it too",
            package.published, package.version, package.date, package.signer
        );
    }
    if delete.is_empty() {
        println!("xtask: no AmtPtpDevice package to delete");
    }
    let mut reboot = false;
    for package in &delete {
        match pnp.delete_driver(&package.published)? {
            0 => {}
            ERROR_SUCCESS_REBOOT_REQUIRED => reboot = true,
            code => {
                return Err(format!(
                    "pnputil /delete-driver {} /uninstall failed (exit code {code})",
                    package.published
                ));
            }
        }
    }
    println!("xtask: device nodes now:");
    for node in pnp.nodes(hardware_ids)? {
        println!(
            "  {:<7} {:<13} {:<16} {:<24} {}",
            if node.present { "present" } else { "absent" },
            if node.inf_path.is_empty() {
                "(no driver)"
            } else {
                &node.inf_path
            },
            node.version,
            node.provider,
            node.instance_id
        );
    }
    let left: Vec<String> = pnp
        .packages()?
        .into_iter()
        .filter(|p| all || !is_upstream(p))
        .map(|p| format!("{} ({})", p.published, p.version))
        .collect();
    if !left.is_empty() {
        return Err(format!("still in the driver store: {}", left.join(", ")));
    }
    if reboot {
        println!("xtask: pnputil asks for a reboot to finish the uninstall");
    }
    Ok(())
}
