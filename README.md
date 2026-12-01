# Windows Precision Touchpad driver for Apple trackpads

[![Rust CI](https://github.com/yuu61/mac-precision-touchpad/actions/workflows/rust-ci.yml/badge.svg?branch=main)](https://github.com/yuu61/mac-precision-touchpad/actions/workflows/rust-ci.yml)

This Rust driver adds Windows Precision Touchpad support for Apple Magic Trackpad 2 and supported
Intel MacBook trackpads over USB, SPI, or Bluetooth. It targets Windows 10 21H2 (build 19044,
including LTSC 2021) and later on x64 and ARM64.

## Apple Boot Camp

Apple provides Windows support software for compatible Intel Macs. See [Apple's Boot Camp instructions](https://support.apple.com/en-us/102622).

## Issues

Report bugs and hardware support requests in [GitHub Issues](https://github.com/yuu61/mac-precision-touchpad/issues).
Include your Windows build, architecture, hardware ID, and connection type.

## See it in action (YouTube video)

[![Watch the video](https://img.youtube.com/vi/-GWlfw7omdo/hqdefault.jpg)](https://youtu.be/-GWlfw7omdo)

## Driver packages and installation

Build the Rust package for your architecture using the [driver build commands](#driver-build-and-tests).
The CI workflow builds unsigned packages for validation. Prepare the test machine for test signing,
then sign the local package before installation. [Microsoft's test-signing guide](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/test-signing) · [Package signing commands](docs/rust-port/packaging.md#signing)

1. Uninstall Trackpad++ if it is installed for the device.
2. Open an elevated terminal in the signed package directory and run
   `pnputil /add-driver .\AmtPtpDevice.inf /install`.
3. For a Bluetooth Magic Trackpad 2, pair it in Windows Settings.

To uninstall, run `pnputil /enum-drivers` and find the published `oemNNN.inf` for
`AmtPtpDevice.inf` by matching the provider and driver version. Then run
`pnputil /delete-driver oemNNN.inf /uninstall` in an elevated terminal.

The [upstream releases](https://github.com/imbushuo/mac-precision-touchpad/releases) and
[Chocolatey package](https://community.chocolatey.org/packages/mac-precision-touchpad) distribute
the original C driver.

## For developers

The drivers are written in Rust on top of [windows-drivers-rs](https://github.com/microsoft/windows-drivers-rs) (`wdk-sys` bindings to the Windows Driver Kit).

| Binary | Bus | Framework | Source |
|---|---|---|---|
| `AmtPtpDeviceUsbKm.sys` | USB (Wellspring MacBooks, T2, Magic Trackpad 2) | KMDF 1.31 | [KMDF](drivers/usb/), [core](crates/amtptp-usb-bt/src/usb/) |
| `AmtPtpDeviceSpiKm.sys` | SPI | KMDF 1.31 | [KMDF](drivers/spi/), [core](crates/amtptp-core/src/spi/) |
| `AmtPtpHidFilter.sys` | Bluetooth (Magic Trackpad 2) | KMDF 1.31 | [KMDF](drivers/bt-hid-filter/), [core](crates/amtptp-usb-bt/src/bluetooth/) |
| `AmtPtpBthFilter.sys` | Bluetooth (Magic Trackpad 2), below HidBth | KMDF 1.31 | [KMDF](drivers/bth-filter/), [core](crates/amtptp-usb-bt/src/bluetooth/bth.rs) |

### Repository layout

| Directory | Contents |
|---|---|
| [`crates/amtptp-core/`](crates/amtptp-core/) | MIT `no_std` crate with the touchpad domain, HID codecs and SPI logic. |
| [`crates/amtptp-usb-bt/`](crates/amtptp-usb-bt/) | GPLv2 `no_std` crate with USB and Bluetooth logic and the shared Apple packet decoder. |
| [`drivers/`](drivers/) | KMDF workspace with the four driver packages (`usb/`, `spi/`, `bt-hid-filter/`, `bth-filter/`), the shared WDF glue in `wdf-support/` and the shared build script in `build-support/`. |
| [`packaging/`](packaging/) | INF templates and the PowerShell helper for creating CAB files. |
| [`tools/`](tools/) | The `xtask` build and packaging utility and the WPR profile in `tracing/` for all four drivers. |
| [`docs/`](docs/) | The [architecture](docs/architecture.md) overview, and in [`rust-port/`](docs/rust-port/) the port records and the driver packaging guide. |

The host crates are organized by subject; every public item has one path.

| Module | Responsibility |
|---|---|
| [`amtptp_core::domain`](crates/amtptp-core/src/domain.rs) | The contact tracker (identity, confidence and liftoff across frames), the reporting settings `SET_FEATURE` writes, and the use case that applies them to decoded observations. |
| [`amtptp_core::hid`](crates/amtptp-core/src/hid.rs) | HID wire formats: descriptors, feature and input reports (30 or 50 bytes), IOCTL codes and statuses. |
| [`amtptp_core::io`](crates/amtptp-core/src/io.rs) | The read pipeline the drivers share: lower reads in flight, the order of upper completions, the Scan Time clock and failure runs. |
| [`amtptp_core::spi`](crates/amtptp-core/src/spi.rs) | The SPI driver's logic. |
| [`amtptp_usb_bt::wellspring`](crates/amtptp-usb-bt/src/wellspring.rs) | Apple packet formats and geometry shared by USB and Bluetooth. |
| [`amtptp_usb_bt::usb`](crates/amtptp-usb-bt/src/usb.rs) | The USB driver's logic: model table, mode state, lifecycle, reader and features. |
| [`amtptp_usb_bt::bluetooth`](crates/amtptp-usb-bt/src/bluetooth.rs) | The Bluetooth filters' logic: device state, the read pipeline, and the SDP augmentation and report padding of the lower filter (`bth`). |

The [KMDF callbacks](drivers/) handle Windows requests, queues and power events and call into these modules.

Host tests replay the C driver fixtures from the two crates' `tests/` directories.

### Driver build and tests

Use Rust stable with the MSVC target for each architecture you build, the Visual Studio C++ build
tools, the Windows SDK and WDK, and LLVM for bindgen. See the [build requirements](docs/rust-port/packaging.md#requirements).

`cargo xtask check` runs every check of Rust CI: the 600-line limit on Rust files (comments, blank
lines and tests count), rustfmt, the SPI driver's dependency graph (no `amtptp-usb-bt`), the host
tests, and strict Clippy for the host workspace and for the drivers on x64 and ARM64. It needs the
`rustfmt` and `clippy` components and both MSVC targets.

```
cargo xtask check                                  # every Rust CI check
cargo xtask check host                             # host tests and Clippy only
cargo xtask build --arch all --release             # build the drivers for x64 and ARM64
cargo xtask package --arch all --release           # unsigned packages under target/package/
```

Each package includes one INF, four drivers, and a catalog. `--driver-version a.b.c.d` sets the
version shared by the INF and all four SYS files. See the [packaging guide](docs/rust-port/packaging.md) for signing and other options.

## Device support

The INF matches specific hardware IDs for Wellspring and T2 USB trackpads, Apple SPI trackpads, and
Magic Trackpad 2 (PID `0265`) over USB and Bluetooth. Check the device's hardware ID in Device
Manager against the [INF model list](packaging/AmtPtpDevice.inx#L29).

## Roadmap

- [x] Touchpad Device Power Management
- [x] Touchpad Protocol Stack Implementation
- [x] Touchpad Raw Input Output (in Driver Trace)
- [x] HID Protocol Implementation (PTP Touch)
- [x] HID Protocol Implementation (Configuration)
- [x] Device Test (Magic Trackpad 2)
- [x] Refine input experience (tip switch detection and pressure)
- [x] Refine input experience (gesture experience)
- [x] More Models
- [x] SPI
- [x] Bluetooth
- [ ] Defuzz
- [ ] Input sensitivity configuration

## Acknowledgements

**UPDATE 2021/05**: She got an M1 Mac now.

People familiar with me know that I don't use Apple MacBook (so development work of this driver occurs on a Surface Pro 4). People probably think it doesn't make sense that I started this project. The motivation behind this project origin from complaints from my girlfriend. Hearing about frequent complains about Dell XPS 13's touchpad (though it passed Precision Touchpad certification), I decided to start this project, so by the time she switches to MacBook Pro, she will have excellent touchpad experience out-of-box, even on Windows. This driver is made for you, but also for everyone.

I would like to thank projects like [magictrackpad2-dkms](https://github.com/robbi5/magictrackpad2-dkms) and [macbook12-spi-driver](https://github.com/cb22/macbook12-spi-driver) that inspire me. I would also like to thank my friends for providing me immense help on devices and testing.
 
## License

- The USB driver, the two Bluetooth filters, and `amtptp-usb-bt` are licensed under [GPLv2](LICENSE-GPL.md).
- The SPI driver, `amtptp-core` and the shared KMDF support code are licensed under [MIT](LICENSE-MIT.md).

See [LICENSE.md](LICENSE.md) for the mapping of source directories to licenses.

