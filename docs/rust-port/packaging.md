# Building, packaging and signing the Rust drivers

The four drivers are built by Cargo and packaged by `cargo xtask` (`tools/xtask/`, std only, no external
dependencies). This replaces `AmtPtpDriver.sln`, the driver `.vcxproj` files and
`AmtPtpDeviceUniversalPkg.vcxproj`.

## Requirements

- The Rust toolchain pinned in [`rust-toolchain.toml`](../../rust-toolchain.toml), with Clippy,
  rustfmt and the `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` targets. rustup selects it
  for every cargo command in the repository, and `rustup toolchain install` there installs it. Use
  `cargo +<toolchain>` to run another one.
- Visual Studio Build Tools (MSVC linker, x64 and ARM64).
- Windows SDK + WDK 10.0.28000 (or newer), including stampinf, Inf2Cat and InfVerif. An
  installed WDK and an eWDK prompt both work.
  - Kit root, in this order: `WDK_ROOT`; `WDKContentRoot`; `MicrosoftKitRoot\Windows Kits\
    <WDKKitVersion, default 10.0>`; the registry value
    `HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots\KitsRoot10` (64-bit, then 32-bit
    view); `C:\Program Files (x86)\Windows Kits\10`. A `WDKContentRoot` or `MicrosoftKitRoot`
    that is not an existing directory is skipped with a warning.
  - Kit version, in this order: `WDK_VERSION`; `Version_Number` (only when `WDK_ROOT` is unset,
    because it describes the shell's kit); the highest `bin\10.*` that has `stampinf.exe`.
  - Which variable affects what:
    - `WDKContentRoot`, `MicrosoftKitRoot`, the registry and `Version_Number` are what
      wdk-build 0.6.0 uses (`detect_wdk_content_root`, `detect_windows_sdk_version`). They pick
      the kit for the driver build **and** for the packaging tools, so by default both use the
      same kit. An eWDK or NuGet shell, which sets `WDKContentRoot` and `Version_Number` and has
      no KitsRoot10, needs no extra settings.
    - `WDK_ROOT` / `WDK_VERSION` are xtask-only overrides. They pick stampinf, Inf2Cat,
      InfVerif and signtool, **not** the kit the binaries are compiled against; wdk-build never
      reads them.
    - xtask does not export `WDKContentRoot` / `Version_Number` to the driver builds to make
      `WDK_ROOT` steer them too. wdk-build emits no `rerun-if-env-changed`, so a changed value
      would leave stale wdk-sys bindings and link paths in `drivers/target`.
  - After installing another WDK or switching to another kit's shell, delete `drivers/target`.
    The driver build scripts rerun when a manifest or a header they read changes (bindgen tracks
    each header of wdk-sys and of BthFilter's BRB check), so a kit updated in place is picked up.
    Another kit is not: a newer version that wdk-build now picks, or another `WDKContentRoot` or
    `Version_Number`, would keep the old kit's bindings and link paths.
  - Tool locations in WDK 10.0.28000: stampinf is in `bin\<ver>\x64`, Inf2Cat only in
    `bin\<ver>\x86`, InfVerif in `Tools\<ver>\x64`, signtool in `bin\<ver>\x64`.
- LLVM (libclang) for wdk-sys's bindgen. When `LIBCLANG_PATH` is unset and
  `C:\Program Files\LLVM\bin` exists, xtask sets `LIBCLANG_PATH` to that directory for the driver
  builds. Set `LIBCLANG_PATH` yourself if LLVM is installed elsewhere. MSYS2 can put an
  unrelated libclang on PATH.

## Commands

Run these from the repository root. `.cargo/config.toml` defines the `cargo xtask` alias.

```text
cargo xtask build   [--arch x64|arm64|all] [--release]
cargo xtask package [--arch x64|arm64|all] [--release]
                    [--driver-version a.b.c.d] [--sign <signtool sign args...>]
cargo xtask check   [step...] [--arch x64|arm64|all] [--package <name>]...
cargo xtask install
cargo xtask uninstall [--all]
cargo xtask help
```

`install` and `uninstall` change the drivers of this PC; see [Install and uninstall](#install-and-uninstall).

- `--arch`: defaults to the host architecture. `all` means x64 and arm64.
- `--release`: uses the release profile. The default is the dev profile.
- `build`: runs `cargo build --target <triple> [--release]` in `drivers` (KMDF: UsbKm, SpiKm,
  HidFilter and BthFilter).
  - The binaries go to `drivers/target/<triple>/<debug|release>/<Name>.dll` and `.pdb`.
  - The target dir must stay inside each driver workspace, because wdk-build walks up from
    OUT_DIR to the first `Cargo.lock`. `RUSTFLAGS`-style variables would replace the workspace's
    `+crt-static` rustflags. So xtask removes `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`,
    `CARGO_BUILD_TARGET`, `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS` and `CARGO_BUILD_RUSTFLAGS`
    from the driver builds' environment.
- `package`: resolves one local date and version with StampInf and then builds the KMDF drivers
  with that version. It uses `drivers/target/packaging/` for build output so plain Cargo builds
  can use the crate version in their own build directory. The one package template is
  `packaging/AmtPtpDevice.inx` (see [One INF](#one-inf)). Then, for each arch:
  1. It empties `target/package/<arch>/AmtPtpDevice/` and `target/package/<arch>/AmtPtpDevice.symbols/`
     (with `--sign`), or the same two directories under `target/package/<arch>/unsigned/` (without
     it), so no stale `.cat`, `.inf` or `.pdb` is left. It also removes, when they exist, the shared
     `target/package/<arch>/symbols/` directory and the standalone `AmtPtpHidFilter/` and
     `AmtPtpHidFilter.symbols/` package directories of older xtask versions.
  2. It copies the binaries. KMDF `<Name>.dll` becomes `<Name>.sys`, because the INF
     lists those filenames in its `[SourceDisksFiles]` section. The matching PDBs go to the
     `AmtPtpDevice.symbols/` directory next to the package.
  3. It writes `packaging/AmtPtpDevice.inx` as `AmtPtpDevice.inf` with CRLF line endings. The
     `.inx` is LF in git.
  4. It runs `stampinf -f <inf> -d <date> -a amd64|arm64 -c AmtPtpDevice.cat -v <version> -k 1.31`.
     The KMDF version comes from the workspace metadata in `drivers/Cargo.toml`.
  5. It checks that the stamped file contains the selected `DriverVer`, the expected
     `CatalogFile` and `KmdfLibraryVersion` values, and no unexpanded keywords.
  6. It runs `InfVerif /w <inf>` on the entire stamped INF. A Windows Driver validation error stops
     packaging before signing or catalog creation.
  7. With `--sign`, it signs the binaries.
  8. It runs `Inf2Cat /driver:<dir> /os:<list> /uselocaltime` and checks that the `.cat` exists.
     Inf2Cat writes the catalog name in lower case; xtask renames it to the `CatalogFile`
     spelling.
     - `/uselocaltime` makes Inf2Cat use the same time zone as the package date. East of UTC,
       the default UTC check could reject a fresh DriverVer as
       future-dated.
     - OS list for x64: `10_VB_X64,ServerFE_X64,10_CO_X64,10_NI_X64,10_GE_X64,Server2025_X64`.
     - OS list for arm64: `10_VB_ARM64,10_CO_ARM64,10_NI_ARM64,10_GE_ARM64`.
     - `10_VB` includes build 19044. The models decoration controls the exact minimum
       installable build. The ARM64 catalog targets client releases.
  9. With `--sign`, it signs the `.cat`.
  - Any failing step stops the run with a message naming the tool, its exit code and the full
    command line (with signtool's `/p` value redacted). The exit status is non-zero.
- `--driver-version a.b.c.d` sets both the INF `DriverVer` and the numeric and string file and
  product versions in every SYS file. Each component is 0 to 65535. Without this option, StampInf
  samples the local time as `h.m.s.ms` at the start of the command. The local date and version
  are shared by both architectures in an `--arch all` build. The explicit package options take
  precedence over the StampInf `PRIVATE_DRIVER_PACKAGE` environment override.
- `drivers/build-support/version.rs` generates `OUT_DIR/version.rc` and links the compiled resource into each KMDF
  image as `VFT_DRV`. It rebuilds when the package version changes. Plain driver builds,
  including `cargo xtask build`, use the crate version as `major.minor.patch.0`.
- `check`: runs the checks of Rust CI. CI calls the same steps, so a passing local run covers
  everything CI checks before packaging. The steps run in this order, every one of them even
  after a failure, and the command then reports every failed step:
  - `lines`: every Rust file that git tracks or would add has at most 600 lines, counting
    comments, blank lines and tests.
  - `fmt`: `cargo fmt --all -- --check` in the host and driver workspaces.
  - `spi-deps`: `cargo tree` shows no `amtptp-usb-bt` among the normal and build dependencies of
    the MIT SPI driver, for each target.
  - `docs`: every relative link of every Markdown file git lists names a file or folder git lists
    (in the same case), and its anchor is one of the target's GitHub heading anchors, or a line
    anchor (`#L29`) within a file that is not Markdown. Every path in backticks that starts with
    `amtptp_core::`, `amtptp_usb_bt::` or `wdf_support::` names modules that exist and items that
    occur in their code; the specs and the two history records (`usbum.md`,
    `packaging-history.md`) are left out, and paths without a crate name are not checked. Then
    `cargo doc --no-deps --workspace` runs in the host workspace with `-D warnings`. The driver
    workspace's rustdoc is not checked: it needs the WDK, and the SPI driver's crate docs link to
    private modules.
  - `host`: `cargo test` and Clippy on all targets in the host workspace (core crates and xtask).
  - `drivers`: Clippy in the driver workspace for each target, with `clippy-driver` as the
    compiler wrapper of `cargo check`. This also lints the shared WDF crate and the host crates
    in their driver configuration. The host's own architecture is checked without `--target`:
    with it, Cargo would not apply `build.rustflags` (the strict lint groups and `-Dwarnings`)
    to the driver build script.

  Name steps to run only those (`cargo xtask check lines fmt`). `--arch` selects the targets of
  `spi-deps` and `drivers` and defaults to `all`, as in CI. `--package` (repeatable) limits
  `host` and `drivers` to the listed packages, and a step skips itself when none of its
  workspace's packages is listed; CI's scoped jobs use it. All cargo runs use `--locked`.
  In a pull request, [`rust-ci-scope.ps1`](../../.github/scripts/rust-ci-scope.ps1) picks the jobs
  and packages that the changed files reach. Every job runs on a push to main, on a manual run,
  and when xtask, the toolchain or the global configuration changes.

  [`codeql.yml`](../../.github/workflows/codeql.yml) runs CodeQL code scanning with the
  `security-and-quality` suite on the workflows and the Rust code: on pull requests and pushes
  to main that change them, weekly, and on a manual run. Default setup offers only the default
  and `security-extended` suites, so this is an advanced setup. The Rust job installs the x64
  WDK, as the `drivers` job does, so that the build scripts that the extractor runs generate the
  wdk-sys bindings, and it points the extractor's Cargo target directory into `drivers/`, where
  wdk-build finds the workspace's `Cargo.lock`. The alerts are on the repository's code scanning
  page, not in `cargo xtask check`.

  [`.cargo/config.toml`](../../.cargo/config.toml) enables the `all`, `pedantic`, `nursery`, and
  `restriction` groups and records the reasons for individual exceptions. The Cargo manifests
  enable the `cargo` group and check dependency versions at the workspace level.
  [`clippy.toml`](../../clippy.toml) configures the lints, including allowances for test
  assertions. Warnings fail `cargo xtask check`. Because whole groups are denied, the lints that run
  depend on the Clippy version: [`rust-toolchain.toml`](../../rust-toolchain.toml) pins it for
  `cargo xtask check` and CI alike, so a toolchain change is where new lints show up.
  Fix lint findings in the code. For an unavoidable local exception, use
  `#[expect(lint, reason = "...")]` where the lint reliably fires. Document recurring
  exceptions once in the shared configuration.

### Package layout

```text
target/package/<x64|arm64>/
  AmtPtpDevice/              AmtPtpDevice.inf  AmtPtpDevice.cat
                             AmtPtpDeviceUsbKm.sys
                             AmtPtpDeviceSpiKm.sys  AmtPtpHidFilter.sys
                             AmtPtpBthFilter.sys
  AmtPtpDevice.symbols/      AmtPtpDeviceUsbKm.pdb
                             AmtPtpDeviceSpiKm.pdb  AmtPtpHidFilter.pdb
                             AmtPtpBthFilter.pdb
  unsigned/
    AmtPtpDevice/            the same files, from a run without --sign
    AmtPtpDevice.symbols/
```

- A run with `--sign` writes the package to `target/package/<arch>/`, and a run without it to
  `unsigned/` below that. An unsigned run never replaces the signed package that an install is
  about to use: once one did, and Windows asked about the publisher. Packages that xtask wrote
  before this split can still be unsigned in the upper directory.

- The package directory contains the INF, CAT and binaries. Pass the directory to
  `New-CabinetFile -ContentDirectory` after dot-sourcing [the CAB script](../../packaging/New-CabinetFile.ps1).
- The directory does not record the profile. A dev-profile `package` overwrites a release one
  with the same signing.
  Use `--release` for anything you distribute.
- The `.symbols` directory is emptied together with the package, so its PDBs always match the
  package's binaries (every link stamps a new PDB GUID).
- The PDBs keep their cargo names. The debugger matches on the PDB GUID, not on the image name,
  so `AmtPtpDeviceUsbKm.pdb` serves `AmtPtpDeviceUsbKm.sys`.

### Signing

- The packages are unsigned by default. xtask never creates certificates.
- `--sign` passes **everything after it** to `signtool sign`, so `--sign` must be the last
  option. xtask adds `/fd sha256` when the arguments contain no `/fd`. The C build's ARM64 driver
  projects lacked it; see crosscut C3 and D.
- It signs the binaries before Inf2Cat and the catalog after it.
- Run `--sign` from PowerShell or cmd, or from Git Bash with `MSYS2_ARG_CONV_EXCL='*'`.
  Otherwise MSYS rewrites slash options such as `/f` and `/fd` into drive paths before xtask
  sees them.
- Examples:
  - Production, the old `ReleaseSigned` configuration:
    `cargo xtask package --arch all --release --sign /sha1 <thumbprint> /tr http://timestamp.digicert.com /td sha256`.
    Microsoft must attestation-sign or WHQL-sign a package for Windows 10 1607+ with Secure Boot.
    An EV signature from `--sign` is the input to that submission, not a replacement for it.
  - Test signing, the old Debug/Release `TestSign`, with a certificate you created yourself and
    imported into the certificate store:
    `cargo xtask package --release --sign /sha1 <thumbprint>`.
- Passwords: prefer `/sha1 <thumbprint>` with a store certificate over `/f <pfx> /p <password>`.
  xtask prints every command it runs and repeats it in error messages. For signtool it shows the
  argument after `/p` or `-p` (exact match, case-insensitive; `/ph`, `/p7`, `/p7co`, `/p7ce` are
  not secrets) as `<redacted>`. That only covers xtask's own output: with `/p` the password is
  still on the command lines of the cargo, xtask and signtool processes and in shell history.
  The MSBuild DriverSign flow took the certificate from a project property and passed no
  password.

### Install and uninstall

Run both from an elevated terminal. pnputil's text output is localized, so xtask reads none of it:
it decides from exit codes, the package's INF, and properties that Windows PowerShell 5.1 reads.

- `install` installs the signed package of the host architecture,
  `target/package/<arch>/AmtPtpDevice/AmtPtpDevice.inf`, with
  `pnputil /add-driver <inf> /install`. It then reads every device node, present or not, that one
  of the INF's hardware IDs matches (`Get-PnpDevice`, `Get-PnpDeviceProperty`), and sorts each into
  one of these states:
  - updated: the node runs the version of the package's `DriverVer`.
  - pending: the node is absent and its ConfigFlags have `CONFIGFLAG_REINSTALL` (0x20). It
    installs its best driver when it next appears. Examples are the USB node while the trackpad is
    on Bluetooth, and the HID collections while their BTHENUM node restarts.
  - installing: present with that flag. xtask reads the nodes again, at most 10 more times.
  - missed: anything else. xtask runs pnputil again, at most 3 runs in all, and then fails.
  - outranked: the node runs a newer driver of the same provider (by `DriverVer` date, then
    version), which pnputil does not replace. xtask fails at once; give the package a higher
    `--driver-version`.
- Why the rerun: with a Bluetooth trackpad connected, the install restarts its BTHENUM node, which
  removes the HID collections for a few seconds. `setupapi.dev.log` showed the first run skip Col01
  this way in 4 of 9 double runs, without marking it for reinstall; the second run installed it.
  The first `cargo xtask install` on a Magic Trackpad 2 (2026-12-02) met the same skip and
  recovered on its second run, although pnputil had printed Col01 as installed.
- The same version counts as updated, whichever package it came from, so give each build its own
  `--driver-version`.
- pnputil's exit codes 259 (no device updated) and 3010 (a reboot finishes the install) are not
  failures; xtask reports 3010.
- `uninstall` lists the `AmtPtpDevice.inf` packages in the driver store (`Get-WindowsDriver
  -Online`) and deletes each with `pnputil /delete-driver <oemNN.inf> /uninstall`. Packages that
  no node uses go first. Then come the ones in use, oldest first: a node falls back to the best
  package left, so the node on the newest package is reinstalled only once, at the end.
  - The upstream C driver's package has the same INF name and provider. xtask tells it apart by
    its catalog's signer, `Microsoft Windows Hardware Compatibility Publisher`, and keeps it
    unless `--all` is given. While it is in the store, the devices fall back to the C driver.
  - Afterwards, xtask lists the driver of each node and fails if a package it was to delete is
    still in the store.

## Framework version and OS floor

The four drivers target KMDF 1.31 starting at Windows 10 21H2 (build 19044). KMDF 1.31 was first
available in Windows 10 2004, which also introduced the Bluetooth filter's `ExAllocatePool2`
dependency. [KMDF version history](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/kmdf-version-history)

Each architecture's INF has two models sections with the same
hardware IDs. Both bind every supported USB device to `AmtPtpDeviceUsbKm`, including Wellspring 8
and the USB Magic Trackpad 2.

- From build 19044 through 21999, USB, SPI and Bluetooth `Col01` install the inbox
  `mshidkmdf.sys` function driver using the package's legacy service declaration.
- Starting with build 22000, those three stacks use `Include = MsHidKmdf.inf` and the matching
  `MsHidKmdf.NT`, `.NT.HW` and `.NT.Services` sections. Windows supplies the function service, and
  this package installs the corresponding KMDF lower filter. Microsoft introduced the inbox INF
  in build 22000. [Microsoft KMDF HID sample](https://github.com/microsoft/Windows-driver-samples/blob/main/hid/vhidmini2/driver/kmdf/vhidmini.inx)

### Changes since KMDF 1.23

| Change | How it applies to this package |
| --- | --- |
| 1.25 introduced an optional lower runtime version for a driver built with a newer framework. Microsoft lists no further changes for 1.27 and 1.29. | 1.31 is both the target and the runtime requirement. The Rust WDF initializers can use the compile-time structure sizes. [WDF version targeting](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/building-a-wdf-driver-for-multiple-versions-of-windows) |
| 1.25 added `WdfDriverOpenPersistentStateRegistryKey` for driver-wide state written at runtime. | The drivers keep their runtime state in WDF object contexts. [Persistent state key](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdfdriver/nf-wdfdriver-wdfdriveropenpersistentstateregistrykey) |
| 1.31 made `WdfDeviceGetSystemPowerAction` more accurate for the power policy owner. | USB, SPI and the Bluetooth `Col01` filter now record the framework's `POWER_ACTION` as `SystemPowerAction` in their D0 entry and exit ETW events. The filters use it for diagnostics. [Power action API](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdfdevice/nf-wdfdevice-wdfdevicegetsystempoweraction) |
| `WdfDeviceSetDeviceInterfaceStateEx` can control a device interface before PnP start. `WdfPdoInitRemovePowerDependencyOnParent` can decouple a child PDO. Directed PoFx depends on an appropriate power policy. | HIDCLASS publishes the HID interfaces. These drivers filter existing devices, while the underlying stacks own their PDOs and power policy. [Interface state](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdfdevice/nf-wdfdevice-wdfdevicesetdeviceinterfacestateex) · [Child PDO power](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdfpdo/nf-wdfpdo-wdfpdoinitremovepowerdependencyonparent) · [Directed PoFx](https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/introduction-to-the-directed-power-management-framework) |
| Windows 10 1903 introduced declarative filter registration in INFs. | All four services use `AddFilter` with `FilterPosition = Lower`. The function drivers come from the same Microsoft services selected above. [AddFilter directive](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/inf-addfilter-directive) |

## One INF

`packaging/AmtPtpDevice.inx` is the only INF template. It installs all four KMDF drivers and binds AmtPtpHidFilter
to the Bluetooth Magic Trackpad 2 collections (`Col01` filter, `Col02` null device).

The package includes `AmtPtpBthFilter`, a lower
filter on the Bluetooth HID device node (`BTHENUM\{00001124-...}_VID&0001004c_PID&0265`). Its
`AmtPtpBthFilter_Device` sections pull in the inbox `hidbth.inf`/`input.inf` sections (`Include`/
`Needs`) and register the lower filter with `AddFilter`. The vendor collection it creates, `Col03`, is bound to the null
device. See [bthfilter.md](bthfilter.md#inf).

The INF's earlier history (the removed standalone HidFilter INF, the INF changes before the USB
drivers were consolidated, the former UMDF driver and the MSBuild pipeline) is in
[packaging-history.md](packaging-history.md).
