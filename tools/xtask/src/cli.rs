//! Command-line parsing (hand-written: std only).

pub const USAGE: &str = "\
Usage: cargo xtask <command> [options]

Commands:
  build      Build the driver workspace drivers (KMDF).
  package    Set the version, build, then assemble, verify, catalog and optionally sign
             the driver package (packaging/AmtPtpDevice.inx, all four drivers)
             under target/package/<arch>/AmtPtpDevice/, or without --sign under
             target/package/<arch>/unsigned/AmtPtpDevice/.
  check      Run the checks of Rust CI: the file length limit, rustfmt, the SPI
             driver's dependency graph, the documents and rustdoc, the host tests
             and strict Clippy in the host and KMDF workspaces (including the
             shared driver support crates).
  install    Install the signed package of target/package/<host arch>/AmtPtpDevice/ with
             `pnputil /add-driver /install`, then check each device node the INF matches,
             present or not: it must run the package's version, or be absent and marked to
             reinstall when it next appears. Runs pnputil again for a node it skipped, at
             most 3 times in all. Needs an elevated terminal.
  uninstall  Delete every AmtPtpDevice package from the driver store (the ones in use
             last) and show what each device node runs afterwards. Keeps the upstream C
             packages (signed by Microsoft) unless --all is given. Needs an elevated
             terminal.
  help       Show this text.

Options (build, package):
  --arch x64|arm64|all        Target architecture(s). Default: the host architecture.
  --release                   Use the release profile (default: dev/debug).

Options (check):
  [step...]                   Run only these steps: lines, fmt, spi-deps, docs, host, drivers.
                              Default: all. Steps always run in that order, and a failing
                              step does not stop the later ones.
  --arch x64|arm64|all        Targets of spi-deps and drivers. Default: all (as in CI).
  --package, -p <name>        Limit host and drivers to these Cargo packages (repeatable). A
                              step with none of its workspace's packages listed is skipped.

Options (uninstall):
  --all                       Also delete the upstream C driver packages.

Options (package only):
  --driver-version a.b.c.d    Version for the INF and driver binaries (each part 0-65535).
                              Default: current local time h.m.s.ms, sampled once by stampinf.
  --sign <args...>            Sign with signtool. EVERYTHING after --sign is passed to
                              `signtool sign` verbatim (so --sign must come last), e.g.
                              --sign /sha1 <thumbprint> /tr http://timestamp.digicert.com /td sha256
                              (certificate in the certificate store). /fd sha256 is added when
                              the arguments contain no /fd. A /p <password> value is hidden in
                              xtask's output, but it is still on the process command lines and
                              in shell history; prefer /sha1.
                              Default: unsigned. xtask never creates certificates.

Environment:
  WDKContentRoot, MicrosoftKitRoot (+ WDKKitVersion), Version_Number
                              The kit wdk-build compiles the drivers against (set by an eWDK
                              prompt). xtask takes the packaging tools from the same kit:
                              root = WDKContentRoot, else MicrosoftKitRoot\\Windows Kits\\
                              <WDKKitVersion|10.0>, else registry KitsRoot10, else
                              C:\\Program Files (x86)\\Windows Kits\\10; version =
                              Version_Number, else the highest 10.* in bin\\ with stampinf.exe.
  WDK_ROOT, WDK_VERSION       xtask-only overrides of that root and version (e.g.
                              C:\\Program Files (x86)\\Windows Kits\\10, 10.0.28000.0). They pick
                              stampinf, Inf2Cat, InfVerif and signtool only, NOT the kit the
                              driver binaries are compiled against. Version_Number is ignored
                              when WDK_ROOT is set.
  LIBCLANG_PATH               Passed to the driver builds; set to C:\\Program Files\\LLVM\\bin
                              when unset and that directory exists.
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X64,
    Arm64,
}

impl Arch {
    pub const ALL: [Self; 2] = [Self::X64, Self::Arm64];

    /// Name used on the command line and in `target/package/<arch>`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }

    pub const fn triple(self) -> &'static str {
        match self {
            Self::X64 => "x86_64-pc-windows-msvc",
            Self::Arm64 => "aarch64-pc-windows-msvc",
        }
    }

    /// Value for `stampinf -a` (replaces `$ARCH$`, e.g. `NTamd64.10.0...19044`).
    pub const fn stampinf_arch(self) -> &'static str {
        match self {
            Self::X64 => "amd64",
            Self::Arm64 => "arm64",
        }
    }

    /// Catalog OS IDs for Windows 10 21H2 and later. `Inf2Cat` uses `10_VB`
    /// for the Windows 10 build family that includes 19044. The models
    /// decoration enforces the exact build floor. x64 also covers Server 2022
    /// (`ServerFE`) and 2025. ARM64 is client only.
    pub const fn inf2cat_os(self) -> &'static str {
        match self {
            Self::X64 => "10_VB_X64,ServerFE_X64,10_CO_X64,10_NI_X64,10_GE_X64,Server2025_X64",
            Self::Arm64 => "10_VB_ARM64,10_CO_ARM64,10_NI_ARM64,10_GE_ARM64",
        }
    }

    /// The architecture xtask itself runs on (default for `--arch`).
    pub const fn host() -> Self {
        if cfg!(target_arch = "aarch64") {
            Self::Arm64
        } else {
            Self::X64
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuildOpts {
    pub arches: Vec<Arch>,
    pub release: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PackageOpts {
    pub arches: Vec<Arch>,
    pub release: bool,
    /// `None` = stampinf `-v *`.
    pub driver_version: Option<String>,
    /// `Some(args)` = sign with `signtool sign <args>`.
    pub sign: Option<Vec<String>>,
}

/// One step of `cargo xtask check`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Rust files have at most 600 lines.
    Lines,
    /// `cargo fmt --check` in both workspaces.
    Fmt,
    /// The MIT SPI driver does not depend on the GPLv2 `amtptp-usb-bt` crate.
    SpiDeps,
    /// The documents' links, anchors and crate paths, and the host workspace's rustdoc.
    Docs,
    /// Tests and Clippy in the host workspace.
    Host,
    /// Clippy in the driver workspace, per target.
    Drivers,
}

impl Step {
    /// Every step, in the order `check` runs them.
    pub const ALL: [Self; 6] = [
        Self::Lines,
        Self::Fmt,
        Self::SpiDeps,
        Self::Docs,
        Self::Host,
        Self::Drivers,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Fmt => "fmt",
            Self::SpiDeps => "spi-deps",
            Self::Docs => "docs",
            Self::Host => "host",
            Self::Drivers => "drivers",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckOpts {
    pub steps: Vec<Step>,
    pub arches: Vec<Arch>,
    /// Empty = every package of each workspace.
    pub packages: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct UninstallOpts {
    /// Also delete the upstream C packages.
    pub all: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Build(BuildOpts),
    Package(PackageOpts),
    Check(CheckOpts),
    Install,
    Uninstall(UninstallOpts),
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    match cmd.as_str() {
        "help" | "-h" | "--help" => Ok(Command::Help),
        "build" => {
            let o = parse_options(rest, false)?;
            Ok(Command::Build(BuildOpts {
                arches: o.arches,
                release: o.release,
            }))
        }
        "package" => {
            let o = parse_options(rest, true)?;
            Ok(Command::Package(PackageOpts {
                arches: o.arches,
                release: o.release,
                driver_version: o.driver_version,
                sign: o.sign,
            }))
        }
        "check" => parse_check(rest).map(Command::Check),
        "install" => match rest {
            [] => Ok(Command::Install),
            [arg, ..] => Err(format!("unknown option `{arg}` for `install`")),
        },
        "uninstall" => match rest
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [] => Ok(Command::Uninstall(UninstallOpts { all: false })),
            ["--all"] => Ok(Command::Uninstall(UninstallOpts { all: true })),
            _ => Err(format!(
                "unknown options `{}` for `uninstall` (expected nothing or --all)",
                rest.join(" ")
            )),
        },
        other => Err(format!(
            "unknown command `{other}` (expected build, package, check, install, uninstall or help;              run `cargo xtask help`)"
        )),
    }
}

fn parse_arches(value: &str) -> Result<Vec<Arch>, String> {
    match value.to_ascii_lowercase().as_str() {
        "x64" | "amd64" | "x86_64" => Ok(vec![Arch::X64]),
        "arm64" | "aarch64" => Ok(vec![Arch::Arm64]),
        "all" => Ok(Arch::ALL.to_vec()),
        v => Err(format!("unknown --arch `{v}` (expected x64, arm64 or all)")),
    }
}

fn parse_check(args: &[String]) -> Result<CheckOpts, String> {
    let mut steps = Vec::new();
    let mut arches = Arch::ALL.to_vec();
    let mut packages = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v)),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .or_else(|| args.next().map(String::as_str))
                .ok_or_else(|| format!("`{name}` needs a value"))
        };
        match name {
            "--arch" => arches = parse_arches(value()?)?,
            "--package" | "-p" => packages.push(value()?.to_owned()),
            step => {
                let step = Step::ALL
                    .into_iter()
                    .find(|s| s.name() == step)
                    .ok_or_else(|| {
                        format!(
                            "unknown step or option `{arg}` for `check` (run `cargo xtask help`)"
                        )
                    })?;
                if !steps.contains(&step) {
                    steps.push(step);
                }
            }
        }
    }
    if steps.is_empty() {
        steps = Step::ALL.to_vec();
    } else {
        steps.sort_by_key(|step| Step::ALL.iter().position(|s| s == step));
    }
    Ok(CheckOpts {
        steps,
        arches,
        packages,
    })
}

struct Options {
    arches: Vec<Arch>,
    release: bool,
    driver_version: Option<String>,
    sign: Option<Vec<String>>,
}

fn parse_options(args: &[String], package: bool) -> Result<Options, String> {
    let mut o = Options {
        arches: vec![Arch::host()],
        release: false,
        driver_version: None,
        sign: None,
    };
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        // Accept both `--opt value` and `--opt=value`.
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = |what: &str| -> Result<String, String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            let v = args
                .get(i)
                .ok_or_else(|| format!("`{name}` needs a value ({what})"))?;
            i += 1;
            Ok(v.clone())
        };
        match name {
            "--release" if inline.is_none() => o.release = true,
            "--arch" => o.arches = parse_arches(&value("x64, arm64 or all")?)?,
            "--driver-version" if package => {
                let v = value("a.b.c.d")?;
                parse_driver_version(&v)?;
                o.driver_version = Some(v);
            }
            "--sign" if package => {
                if inline.is_some() {
                    return Err(
                        "use `--sign <signtool args...>` (everything after --sign goes to signtool)"
                            .into(),
                    );
                }
                let rest: Vec<String> = args.get(i..).unwrap_or_default().to_vec();
                if rest.is_empty() {
                    return Err(
                        "`--sign` needs signtool arguments after it, e.g. `--sign /sha1 <thumbprint>` \
                         or `--sign /f cert.pfx`"
                            .into(),
                    );
                }
                o.sign = Some(rest);
                break;
            }
            _ => {
                return Err(format!(
                    "unknown option `{arg}` for `{}` (run `cargo xtask help`)",
                    if package { "package" } else { "build" }
                ));
            }
        }
    }
    Ok(o)
}

/// Parse the four 16-bit components of a Windows driver version.
pub fn parse_driver_version(v: &str) -> Result<[u16; 4], String> {
    let invalid = || {
        format!("invalid driver version `{v}`: expected a.b.c.d with each part a number 0-65535")
    };
    let mut parts = v.split('.');
    let mut version = [0; 4];
    for part in &mut version {
        let value = parts.next().ok_or_else(&invalid)?;
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        *part = value.parse().map_err(|e| format!("{} ({e})", invalid()))?;
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn no_args_is_help() {
        assert_eq!(parse(&[]).unwrap(), Command::Help);
    }

    #[test]
    fn build_defaults_to_host_debug() {
        assert_eq!(
            parse(&s(&["build"])).unwrap(),
            Command::Build(BuildOpts {
                arches: vec![Arch::host()],
                release: false
            })
        );
    }

    #[test]
    fn package_full() {
        let c = parse(&s(&[
            "package",
            "--arch=all",
            "--release",
            "--driver-version",
            "1.2.3.65535",
            "--sign",
            "/f",
            "a.pfx",
            "--release",
        ]))
        .unwrap();
        assert_eq!(
            c,
            Command::Package(PackageOpts {
                arches: vec![Arch::X64, Arch::Arm64],
                release: true,
                driver_version: Some("1.2.3.65535".into()),
                sign: Some(s(&["/f", "a.pfx", "--release"])),
            })
        );
    }

    #[test]
    fn rejects_bad_input() {
        parse(&s(&["build", "--inf", "universal"])).unwrap_err();
        // There is one INF; the old selector is gone.
        parse(&s(&["package", "--inf", "universal"])).unwrap_err();
        parse(&s(&["build", "--arch", "x86"])).unwrap_err();
        parse(&s(&["build", "--arch"])).unwrap_err();
        parse(&s(&["package", "--sign"])).unwrap_err();
        parse(&s(&["package", "--bogus"])).unwrap_err();
        parse(&s(&["check", "--release"])).unwrap_err();
        parse(&s(&["check", "--arch", "x86"])).unwrap_err();
        parse(&s(&["check", "--package"])).unwrap_err();
        parse(&s(&["check", "clippy"])).unwrap_err();
        parse(&s(&["test"])).unwrap_err();
        parse(&s(&["install", "--arch", "x64"])).unwrap_err();
        parse(&s(&["uninstall", "--all", "--all"])).unwrap_err();
        parse(&s(&["uninstall", "--force"])).unwrap_err();
        assert_eq!(parse(&s(&["install"])).unwrap(), Command::Install);
        assert_eq!(
            parse(&s(&["uninstall", "--all"])).unwrap(),
            Command::Uninstall(UninstallOpts { all: true })
        );
        parse(&s(&["frobnicate"])).unwrap_err();
    }

    #[test]
    fn check_defaults_to_every_step_and_target() {
        assert_eq!(
            parse(&s(&["check"])).unwrap(),
            Command::Check(CheckOpts {
                steps: Step::ALL.to_vec(),
                arches: Arch::ALL.to_vec(),
                packages: Vec::new(),
            })
        );
    }

    #[test]
    fn check_steps_run_in_fixed_order() {
        assert_eq!(
            parse(&s(&[
                "check",
                "drivers",
                "--arch=x64",
                "lines",
                "-p",
                "amtptp-hid-filter",
                "drivers",
                "--package",
                "amtptp-bth-filter",
            ]))
            .unwrap(),
            Command::Check(CheckOpts {
                steps: vec![Step::Lines, Step::Drivers],
                arches: vec![Arch::X64],
                packages: s(&["amtptp-hid-filter", "amtptp-bth-filter"]),
            })
        );
    }

    #[test]
    fn driver_version_validation() {
        assert_eq!(parse_driver_version("0.0.0.0").unwrap(), [0; 4]);
        assert_eq!(parse_driver_version("19.0.0.200").unwrap(), [19, 0, 0, 200]);
        assert_eq!(
            parse_driver_version("65535.65535.65535.65535").unwrap(),
            [u16::MAX; 4]
        );
        for invalid in [
            "65536.0.0.0",
            "1.2.3",
            "1.2.3.4.5",
            "1.2..4",
            "1.2.3.+4",
            "*",
        ] {
            parse_driver_version(invalid).unwrap_err();
        }
    }

    #[test]
    fn inf2cat_lists_are_per_arch() {
        assert!(
            Arch::X64
                .inf2cat_os()
                .split(',')
                .all(|o| o.ends_with("_X64"))
        );
        assert!(
            Arch::Arm64
                .inf2cat_os()
                .split(',')
                .all(|o| o.ends_with("_ARM64"))
        );
        assert!(Arch::X64.inf2cat_os().starts_with("10_VB_X64,"));
        assert!(Arch::Arm64.inf2cat_os().starts_with("10_VB_ARM64,"));
    }
}
