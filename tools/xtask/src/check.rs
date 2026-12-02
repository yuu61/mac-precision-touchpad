//! `cargo xtask check`: the checks of Rust CI, in one place.
//!
//! CI runs the same steps through this command (split across its jobs), so a
//! local `cargo xtask check` that passes covers what CI checks before packaging.

use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::cli::{Arch, CheckOpts, Step};
use crate::doc_checks::docs;
use crate::driver_list::DRIVERS;
use crate::drivers::{LIBRARIES, RUSTFLAGS_ENV, cargo_program, driver_cargo, driver_dir};
use crate::paths::repo_root;
use crate::process;

/// The longest Rust source file, in lines (comments, blank lines and tests count).
const MAX_LINES: usize = 600;

/// The MIT SPI driver must not link the GPLv2 crate.
const SPI_PACKAGE: &str = "amtptp-device-spi-km";
const GPL_CRATE: &str = "amtptp-usb-bt";

/// Whether `package` is a member of the driver workspace: a driver or a library they share.
fn in_driver_workspace(package: &str) -> bool {
    DRIVERS.iter().any(|driver| driver.package == package) || LIBRARIES.contains(&package)
}

/// Runs the selected steps, collecting the failures of every step.
pub fn check(opts: &CheckOpts) -> Result<(), String> {
    let (driver_packages, host_packages): (Vec<&str>, Vec<&str>) = opts
        .packages
        .iter()
        .map(String::as_str)
        .partition(|package| in_driver_workspace(package));
    let mut failed = Vec::new();
    for &step in &opts.steps {
        println!("xtask: === check {}", step.name());
        let result = match step {
            Step::Lines => lines(),
            Step::Fmt => fmt(),
            Step::SpiDeps => spi_deps(&opts.arches),
            Step::Docs => docs(),
            Step::Host if opts.packages.is_empty() || !host_packages.is_empty() => {
                host(&host_packages)
            }
            Step::Drivers if opts.packages.is_empty() || !driver_packages.is_empty() => {
                drivers(&opts.arches, &driver_packages)
            }
            Step::Host | Step::Drivers => {
                println!("xtask: skipped: no package of this workspace was listed");
                Ok(())
            }
        };
        if let Err(e) = result {
            eprintln!("xtask: {e}");
            failed.push(step.name());
        }
    }
    if failed.is_empty() {
        println!("xtask: all checks passed");
        Ok(())
    } else {
        Err(format!("failed: {}", failed.join(", ")))
    }
}

/// Number of lines as an editor counts them: a final line without a newline
/// still counts, a final newline does not start another line.
fn line_count(bytes: &[u8]) -> usize {
    bytes.split_inclusive(|&b| b == b'\n').count()
}

/// The files that git tracks or would add (not ignored) and that exist, matching `pathspecs` (all
/// files if empty), relative to the repository root with `/` separators.
pub fn git_files(pathspecs: &[&str]) -> Result<Vec<String>, String> {
    let root = repo_root();
    let output = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(pathspecs)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("could not run git ls-files: {e}"))?;
    if !output.status.success() {
        return Err(format!("git ls-files failed ({})", output.status));
    }
    Ok(output
        .stdout
        .split(|&b| b == 0)
        .filter(|n| !n.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        // Git still lists files deleted from the working tree until the deletion is staged.
        .filter(|name| root.join(name).is_file())
        .collect())
}

/// Every Rust file git tracks or would add (not ignored) has at most `MAX_LINES` lines.
fn lines() -> Result<(), String> {
    let root = repo_root();
    let mut checked = 0_usize;
    let mut too_long = Vec::new();
    for name in git_files(&["*.rs"])? {
        let path = root.join(&name);
        let bytes = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        checked += 1;
        let lines = line_count(&bytes);
        if lines > MAX_LINES {
            too_long.push(format!("{name}: {lines} lines"));
        }
    }
    if too_long.is_empty() {
        println!("xtask: {checked} Rust files, none over {MAX_LINES} lines");
        Ok(())
    } else {
        for file in &too_long {
            eprintln!("xtask: {file}");
        }
        Err(format!(
            "{} Rust source file(s) exceed the {MAX_LINES}-line limit",
            too_long.len()
        ))
    }
}

/// `cargo fmt --check` in both workspaces.
fn fmt() -> Result<(), String> {
    let mut result = Ok(());
    for dir in [repo_root(), driver_dir()] {
        let mut cmd = Command::new(cargo_program());
        cmd.current_dir(&dir)
            .args(["fmt", "--all", "--", "--check"]);
        if let Err(e) = process::run(&mut cmd, "cargo fmt --check") {
            eprintln!("xtask: {e}");
            result = Err(
                "rustfmt would change some files; run `cargo fmt --all` in the \
                          repository root and in drivers"
                    .to_owned(),
            );
        }
    }
    result
}

/// The SPI driver's normal and build dependencies, per target, exclude the GPLv2 crate.
fn spi_deps(arches: &[Arch]) -> Result<(), String> {
    for &arch in arches {
        let mut cmd = Command::new(cargo_program());
        cmd.current_dir(driver_dir())
            .args([
                "tree",
                "--locked",
                "--target",
                arch.triple(),
                "-p",
                SPI_PACKAGE,
            ])
            .args([
                "--edges",
                "normal,build",
                "--prefix",
                "none",
                "--color",
                "never",
            ])
            .stderr(Stdio::inherit());
        let output = cmd
            .output()
            .map_err(|e| format!("could not run cargo tree: {e}"))?;
        if !output.status.success() {
            return Err(format!("cargo tree failed ({})", output.status));
        }
        let tree = String::from_utf8_lossy(&output.stdout);
        if tree
            .lines()
            .any(|line| line.starts_with(&format!("{GPL_CRATE} v")))
        {
            return Err(format!(
                "the MIT SPI driver depends on the GPLv2 {GPL_CRATE} crate ({})",
                arch.triple()
            ));
        }
        println!(
            "xtask: {SPI_PACKAGE} does not depend on {GPL_CRATE} ({})",
            arch.triple()
        );
    }
    Ok(())
}

/// `--workspace`, or `-p` for each listed package.
fn package_args(cmd: &mut Command, packages: &[&str]) {
    if packages.is_empty() {
        cmd.arg("--workspace");
    }
    for package in packages {
        cmd.args(["-p", package]);
    }
}

/// Tests, then strict Clippy, in the host workspace.
fn host(packages: &[&str]) -> Result<(), String> {
    let root = repo_root();
    let mut test = Command::new(cargo_program());
    test.current_dir(&root).args(["test", "--locked"]);
    package_args(&mut test, packages);
    let tested = process::run(&mut test, "cargo test (host workspace)");

    let mut clippy = Command::new(cargo_program());
    // These variables would replace the lint flags of `.cargo/config.toml`.
    for var in RUSTFLAGS_ENV {
        clippy.env_remove(var);
    }
    clippy
        .current_dir(&root)
        .args(["clippy", "--locked", "--all-targets", "--all-features"]);
    package_args(&mut clippy, packages);
    clippy.args(["--", "-D", "warnings"]);
    let linted = process::run(&mut clippy, "cargo clippy (host workspace)");
    tested.and(linted)
}

/// Strict Clippy in the driver workspace, per target. `cargo clippy` only lints
/// workspace members, so Clippy runs as the rustc wrapper of `cargo check`
/// to also lint the path dependencies in the build graph: the host crates in their
/// driver configuration.
///
/// With `--target`, Cargo applies `build.rustflags` (the strict lint groups and
/// `-Dwarnings`) to target artifacts only, so build scripts would get Clippy's
/// defaults alone. The host's own architecture is therefore checked without
/// `--target`, which also lints the shared driver build script strictly.
fn drivers(arches: &[Arch], packages: &[&str]) -> Result<(), String> {
    let clippy_driver =
        Path::new(&cargo_program()).with_file_name(format!("clippy-driver{EXE_SUFFIX}"));
    process::require_file(
        &clippy_driver,
        " (next to cargo; install the clippy component of this toolchain)",
    )?;
    let mut result = Ok(());
    for &arch in arches {
        let mut cmd = driver_cargo();
        cmd.env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env("RUSTC_WRAPPER", &clippy_driver)
            .args(["check", "--locked", "--all-features"]);
        if !(cfg!(windows) && arch == Arch::host()) {
            cmd.args(["--target", arch.triple()]);
        }
        package_args(&mut cmd, packages);
        cmd.args(["--config", r#"build.rustflags=["-Dwarnings"]"#]);
        let what = format!("Clippy (drivers, {})", arch.name());
        if let Err(e) = process::run(&mut cmd, &what) {
            eprintln!("xtask: {e}");
            result = Err(format!("{what} failed"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_lines_like_an_editor() {
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"a"), 1);
        assert_eq!(line_count(b"a\n"), 1);
        assert_eq!(line_count(b"a\nb"), 2);
        assert_eq!(line_count(b"a\r\nb\r\n"), 2);
        assert_eq!(line_count(b"\n\n"), 2);
    }

    /// `-p wdf-support` runs the driver workspace's Clippy, not the host's tests.
    #[test]
    fn routes_packages_to_their_workspace() {
        for driver in &DRIVERS {
            assert!(in_driver_workspace(driver.package), "{}", driver.package);
        }
        assert!(in_driver_workspace("wdf-support"));
        for host in ["amtptp-core", "amtptp-usb-bt", "xtask"] {
            assert!(!in_driver_workspace(host), "{host}");
        }
    }
}
