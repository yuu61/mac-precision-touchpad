# Packaging history of the Rust port

How the INF and the packaging changed while the port went from the C drivers (with a UMDF USB
driver, `AmtPtpDeviceUsbUm`, and the MSBuild/Azure DevOps pipeline) to the current single KMDF
package. The current guide is [packaging.md](packaging.md); nothing here describes the build as it is
now.

The port first also kept the standalone `packaging/AmtPtpHidFilter.inx` (the C
`src/AmtPtpHidFilter/AmtPtpHidFilter.inf`, never part of a release). It was removed on 2026-11-27
(step 1 of the structural improvement audit of the Rust port):

- it claimed the USB Magic Trackpad 2 (`USB\Vid_05ac&Pid_0265&MI_01`, and the filter on its HID
  collections) against the universal INF's UsbUm binding (crosscut C2);
- its USB hardware IDs hard-coded `REV_0855`, so they missed other firmware revisions such as
  `REV_0871`;
- the universal INF already contained the HidFilter install sections for the Bluetooth trackpad.

`cargo xtask package` therefore builds one package and has no `--inf` option any more. The INF
changes below that name HidFilter describe that removed template.

## Historical INF changes before USB consolidation

The following comparison and verification records describe the original port. Step 3 replaced both USB install paths with the single KMDF binding described above.

- `packaging/AmtPtpDevice.inx` is `src/AmtPtpDeviceUniversalPkg/AmtPtpDevice.inf` (and the removed
  `packaging/AmtPtpHidFilter.inx` was `src/AmtPtpHidFilter/AmtPtpHidFilter.inf`), with only the
  changes below. Line endings are LF, per `.gitattributes`.
- **Unchanged (P1):**
  - every hardware ID, including the duplicate USB `0273/0274/0290/0291&MI_02` bindings to both
    UsbKm and UsbUm and SPI `0280`, which has no device-table entry;
  - every install, service, `.Wdf`, AddReg and filter section;
  - every service name and flag;
  - every string;
  - the two-INF split, in which the universal and HidFilter INFs claim the MT2 USB device in
    conflicting ways (crosscut C2), until the HidFilter INF was removed (see [One INF](packaging.md#one-inf)).
- `src/AmtPtpDeviceUniversalPkg/AmtPtpDevice.inf` and the models body of the `...17134` section
  were diffed mechanically. They are byte-identical apart from line endings.

| # | INF | Change | Why |
|---|---|---|---|
| 1 | both | `DriverVer` is left empty in the `.inx` and stamped by stampinf (`-d * -v <ver or *>`) | Required. It was stamped by the MSBuild StampInf task before. HidFilter's original `DriverVer= ; TODO: set DriverVer in stampinf property pages` line is kept verbatim; stampinf replaces the whole line. |
| 2 | universal | `UmdfLibraryVersion=2.15.0` becomes `UmdfLibraryVersion=$UMDFVERSION$` | Required. stampinf `-u 2.15.0` writes the same value back, so the stamped INF is unchanged here. The value now comes from `drivers/um/Cargo.toml`. `$KMDFVERSION$` (three wdfsects in universal, one in HidFilter) was already a keyword and is stamped `-k 1.23`. |
| 3 | universal | `[Manufacturer] %ManufacturerName%=Standard,NT$ARCH$` becomes `Standard,NT$ARCH$.10.0...16299,NT$ARCH$.10.0...17134`, with two models sections. `[Standard.NT$ARCH$.10.0...17134]` is the original `[Standard.NT$ARCH$]` body, byte-identical and in the same order. `[Standard.NT$ARCH$.10.0...16299]` is the same body minus the 27 `AmtPtpDeviceUsbUm_Install` lines. | InfVerif `/u` errors, see the text below. Without a decoration: `ERROR(1199) ... The syntax 'DIRID 13 (CopyFiles)' was introduced in OS version 10.0.16299, but DDInstall sections utilizing the syntax will install on earlier OS versions. Those DDInstall sections should be restricted to only install on 10.0.16299 or higher using a TargetOSVersion decoration.` With only `...16299`, this error remains: `ERROR(1199) ... The syntax 'DIRID 13 (UMDF)' was introduced in OS version 10.0.17134, but DDInstall sections utilizing the syntax will install on earlier OS versions. Those DDInstall sections should be restricted to only install on 10.0.17134 or higher using a TargetOSVersion decoration.` |
| 4 | HidFilter | `NT$ARCH$.10.0` becomes `NT$ARCH$.10.0...16299` in `[Manufacturer]` and in the models section name | InfVerif `/u` on the stamped original (`NTamd64.10.0`): `ERROR(1199) ... The syntax 'DIRID 13 (CopyFiles)' was introduced in OS version 10.0.16299, but DDInstall sections utilizing the syntax will install on earlier OS versions. ...`, exit code 1627. KMDF 1.23 already requires 1709. |
| 5 | universal | Comment lines (`;`) at `[Manufacturer]` and in the `...16299` section explain the split | Documentation only. INF comments have no install semantics. |

### Why change 3 has two decorations and not one

- Windows picks the single models section with the highest decoration that is less than or equal
  to the running build.
- On **10.0.17134+ (1803+)** the `...17134` section applies. It holds the complete original
  binding list, so install semantics there are exactly those of the C INF, including the duplicate
  IDs and their order: UsbKm lines first, then UsbUm.
- On **10.0.16299 to 17133 (1709 only)** the `...16299` section applies.
  - It has no UsbUm entries. Wellspring `MI_01`, MT2 USB `0265&MI_01` and USB `0272&MI_02` are
    not matched there.
  - The duplicate IDs `0273/0274/0290/0291&MI_02` bind only to UsbKm.
  - This is not a regression. Microsoft Learn says: "The UMDF platform will fail to load the main
    UMDF driver binaries from any location other than the %SystemRoot%\System32\Drivers\Umdf
    directory or, in Windows 10 1803 and later, a run from Driver Store location" ("Restricting
    the loading location of UMDF drivers").
  - The C INF installs UsbUm with `ServiceBinary=%13%\AmtPtpDeviceUsbUm.dll`, so on 1709 its UsbUm
    install could not load either.
- **Rejected alternative: a single `...17134` decoration.** It also passes InfVerif, but it would
  raise the floor of the three KMDF drivers (T2 USB, SPI, MT2 Bluetooth) from 1709 to 1803 for
  no technical reason.
- **Rejected alternative: moving UMDF to `12,UMDF`.** It would change the install location (P1).

### InfVerif mode in the original port

- The original packaging pipeline ran **`InfVerif /u` (Universal)**.
- The C projects all had `DriverTargetPlatform Universal`, which is what the MSBuild InfVerif
  step used.
- `/w` (Windows Driver, DCH) and `/h` (WHQL) would require an install-semantics change. Under
  those modes, InfVerif reports five `2084` errors (`mshidkmdf` from the HidFilter, UsbKm and
  SpiKm `.Services` sections, plus `WUDFRd` and `mshidumdf` from UsbUm's; the removed HidFilter INF
  added a sixth, its own `mshidkmdf`):

  ```text
  ERROR(2084) ... line N: Service binary 'C:\WINDOWS\System32\Drivers\mshidkmdf.sys' should reference a CopyFiles destination file.
  ERROR(2084) ... Service binary 'C:\WINDOWS\System32\drivers\WUDFRd.sys' ...
  ERROR(2084) ... Service binary 'C:\WINDOWS\System32\drivers\mshidumdf.sys' ...
  ```

  They come from the INF's own service-install sections for the inbox `mshidkmdf`, `mshidumdf`
  and `WUDFRd` services. Clearing them means replacing those sections with `Include`/`Needs` of
  the inbox INFs, or dropping them, which changes how the function driver and the reflector are
  installed. P1 forbids that.
- Under `/u` the same findings are `WARNING(2084)`. They are accepted, as they were for the C
  package. With changes 1 to 3, `/u` reports no errors.
- The current pipeline uses `/w` with the [build-specific install sections](packaging.md#framework-version-and-os-floor).

## The old MSBuild / Azure DevOps pipeline no longer applies

- The C drivers were built by `AmtPtpDriver.sln` and the `.vcxproj` files, with MSBuild's
  StampInf, Inf2Cat and DriverSign tasks.
- Release builds came from an external Azure DevOps pipeline, the README build badge
  (`ligstd.visualstudio.com`, definitionId=22). It hooked into the vcxprojs through
  `$(BuildEnvironment)=='AzurePipeline'` and `$(PipelineReleaseID)`, the latter giving the
  `2021.<id>.1.1000` DriverVer.
- That pipeline cannot build the Rust drivers, and its badge no longer reflects this code. The
  in-repo CI is `.github/workflows/rust-ci.yml`. Each job runs steps of `cargo xtask check`:
  - `lines`, `fmt` and `spi-deps` on Linux for every change;
  - `host` and `drivers` (x64 and ARM64), scoped to the packages a change affects;
  - the **Driver package** job, for x64 and ARM64, whenever a driver, the INF template or xtask
    changes: `cargo xtask package --arch <arch> --release`, unsigned. It links the KMDF drivers,
    compiles the generated version resources and runs stampinf, `InfVerif /w` and Inf2Cat.
    The job also checks the four SYS files' version resources against the stamped INF.
    The kit comes from the same NuGet packages as the Clippy jobs.
    `.github/scripts/rust-ci.ps1 -PackagingTools` also extracts the WDK's `bin` and `tools`
    directories (stampinf, Inf2Cat, InfVerif) from the x64 WDK package.
- The replacement is `cargo xtask package`.
  - `ReleaseSigned` becomes `--release --sign ...`.
  - The pipeline DriverVer becomes `--driver-version a.b.c.d`.
  - Debug/Release `TestSign` becomes `--sign` with a test certificate.
- The root README documents the current Rust build and links to the Rust CI workflow.

## Verification record

Done on 2026-11-26 with WDK 10.0.28000, Rust 1.100, and the stub drivers from the scaffolding
phase:

- `cargo xtask package --arch x64 --release` and `--arch arm64 --release`, each packaging both
  INFs, exited 0. A final `--arch all --release` run also exited 0. For all four packages:
  - stampinf stamped `DriverVer=<date>,<h.m.s.ms>`, `CatalogFile`, `NTamd64` / `NTarm64`,
    `KmdfLibraryVersion = 1.23` and `UmdfLibraryVersion=2.15.0`.
  - `InfVerif /u` reported no errors. The only findings were the `WARNING(2084)` lines above: five
    for AmtPtpDevice.inf (target OS `NT<arch>.10.0...17134`) and one for AmtPtpHidFilter.inf.
  - Inf2Cat reported `Signability test complete. Errors: None Warnings: None` and `Catalog
    generation complete.`
- `--driver-version 19.0.0.200` stamps `DriverVer = <date>,19.0.0.200`.
- `cargo xtask build --arch all --release` built all four workspace/arch combinations, exited 0,
  and printed the output directories.
- Inf2Cat exits with -2 when a file listed in the INF is missing, and xtask stops on any non-zero
  exit. InfVerif exits with 1627 when it reports errors.
- Diffing the stamped arm64 `AmtPtpDevice.inf` against the C INF shows only the changes in the
  table above, with `$ARCH$` replaced by `arm64`, plus the comment lines.
- PE headers: `.sys` files are machine 0x8664 or 0xAA64 with subsystem 1 (Native). The
  `AmtPtpDeviceUsbUm.dll` files are 0x8664 or 0xAA64 with subsystem 2 (Windows GUI DLL).
- `cargo xtask test`: host `cargo test --workspace` and the three clippy runs (`-D warnings`)
  passed.
- Packages are unsigned. Nothing was signed, test-signed, installed or loaded.

Review fixes, 2026-11-26 (FORCE_INTEGRITY, per-package symbols, `/p` redaction, eWDK discovery):

- `cargo test -p xtask` (21 tests, including the PE patch, `/p` redaction and discovery-order
  tests) and `cargo clippy -p xtask --all-targets -- -D warnings` passed.
- `cargo xtask package --arch x64 --release --inf all` exited 0; Inf2Cat reported no errors or
  warnings for either package. `llvm-readobj --file-headers`:
  - packaged `AmtPtpDeviceUsbUm.dll`: DllCharacteristics 0x160, CheckSum 0;
  - `drivers/um/target/x86_64-pc-windows-msvc/release/AmtPtpDeviceUsbUm.dll`: still 0x1E0;
  - packaged `.sys` files: unchanged, 0x1E0 with non-zero checksums.
- `cargo xtask package --arch arm64 --release --inf all`, run with only the eWDK variables
  `WDKContentRoot` and `Version_Number` set (pointing at the installed kit; no real eWDK was
  available), exited 0 and used that root: the printed root kept the variable's trailing `\`.
  The packaged ARM64 `AmtPtpDeviceUsbUm.dll` has 0x160.
- Both runs removed the old shared `symbols/` directory and wrote `AmtPtpDevice.symbols/`, with
  four PDBs, and `AmtPtpHidFilter.symbols/`, with one.
- `Version_Number=10.0.99999.0` fails before the build with "Version_Number=..., but ... has no
  stampinf.exe". A missing `WDKContentRoot` is skipped with a warning, and one without `bin\` is
  an error.
- The redaction was checked by unit test only. No `--sign` run was made, because no certificate
  exists and none is created.
