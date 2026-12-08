# Architecture

How the drivers are put together today. The port records in [rust-port/](rust-port/) explain how
they got here; [rust-port/packaging.md](rust-port/packaging.md) explains how to build them.

## Drivers and device stacks

One package, `AmtPtpDevice`, installs four KMDF 1.31 drivers. Each runs as a lower filter below a
function driver Windows supplies, so HIDCLASS sees a Precision Touchpad and the drivers only answer
its HID requests and feed it reports.

| Driver | Device | Function driver above it | What it does |
|---|---|---|---|
| `AmtPtpDeviceUsbKm` | USB trackpads: Wellspring MacBooks, T2 Macs, Magic Trackpad 2 | `mshidkmdf` | Switches the trackpad into raw multitouch mode with vendor control transfers, reads the interrupt pipe with a continuous reader, and turns each raw frame into a 50-byte PTP report. |
| `AmtPtpDeviceSpiKm` | SPI trackpads of the MacBooks in `amtptp_core::spi::device::SPI_MODELS` | `mshidkmdf` | Switches the trackpad into multitouch mode with a `SET_FEATURE` to the Apple SPI driver below, reads raw reports from it and turns them into 30-byte PTP reports. |
| `AmtPtpBthFilter` | The Bluetooth Magic Trackpad 2's HID device node (`BTHENUM\{00001124-...}`) | `HidBth` | Appends a vendor top-level collection to the HID descriptor `HidBth` reads over SDP, and pads the variable-length `0x31` multitouch reports to the length it declares, so that HIDCLASS delivers them on that collection (`Col03`). |
| `AmtPtpHidFilter` | The Bluetooth trackpad's first HID collection (`Col01`) | `mshidkmdf` | Opens `Col03` as a remote I/O target, sends it the mode switch `F1 02 01`, reads the padded reports and turns them into 50-byte PTP reports on `Col01`. |

`Col02` and `Col03` are installed as null devices; `AmtPtpHidFilter` opens `Col03` itself. The Bluetooth design
and its measurements are in [rust-port/bthfilter.md](rust-port/bthfilter.md) and
[rust-port/hidfilter.md](rust-port/hidfilter.md).

## Code layout

- `drivers/` is the KMDF workspace: one package per driver (`usb`, `spi`, `bt-hid-filter`,
  `bth-filter`), the WDF glue they share (`wdf-support`) and the shared build script and driver list
  (`build-support`). The glue makes the framework calls and traces; it decides nothing it does not
  have to.
- `crates/` holds the `no_std` host crates with everything that does not need WDF. Every public item
  has one path.

| Module | Licence | Responsibility |
|---|---|---|
| `amtptp_core::domain` | MIT | Contacts and the contact tracker (identity, confidence and liftoff across frames), the reporting settings `SET_FEATURE` writes, and the use case that applies them to a frame. |
| `amtptp_core::hid` | MIT | HID wire formats: the report-descriptor template and a reader of its items, which checks each shipped descriptor's report lengths at compile time, feature reports, the SPI input report, IOCTL codes, statuses. |
| `amtptp_core::io` | MIT | The read pipeline the drivers share: lower reads in flight and the epoch that makes a suspended device's reads stale, the order of upper completions, the Scan Time clock, failure runs. |
| `amtptp_core::spi` | MIT | The SPI driver's logic. |
| `amtptp_usb_bt::wellspring` | GPLv2 | Apple's raw packet formats and geometry (Wellspring, T2, Magic Trackpad 2). |
| `amtptp_usb_bt::ptp` | GPLv2 | The report descriptor and the 50-byte input report with 9-byte contacts and 32-bit contact IDs, shared by the USB driver and the Bluetooth HID filter. |
| `amtptp_usb_bt::usb` | GPLv2 | The USB driver's logic: model table, mode state, lifecycle, reader and feature handling. |
| `amtptp_usb_bt::bluetooth` | GPLv2 | Both Bluetooth filters' logic: device state and power word, read pipeline, source discovery, and in `bth` the SDP augmentation and report padding. |

The per-path licences are in [LICENSE.md](../LICENSE.md). Code derived from the GPL C drivers stays
in `amtptp-usb-bt` and the USB and Bluetooth driver packages; the MIT crates take only code written
for them.

## A report's way through a driver

1. HIDCLASS sends `IOCTL_HID_READ_REPORT`. The driver parks the request in a manual queue.
2. Under the pipeline lock, the driver decides whether a lower read is owed (one per parked request
   that no read in flight serves) and registers it with the current epoch
   (`amtptp_core::io::pipeline`). Outside the lock the glue creates, formats and sends it. USB has
   no lower reads of its own: its continuous reader completes into the same delivery step.
3. The lower read completes. A read from before the last suspend is stale and dropped. Otherwise the
   transport decodes the raw packet into contacts (`wellspring`, `spi`, `bluetooth`), the contact
   tracker gives them stable IDs and liftoff frames, and the reporting settings decide whether the
   contacts and the button are reported (`domain`).
4. The report goes to the oldest parked request. Completions run outside the lock, in the order the
   reports were made (`io::delivery`).

Failures are counted per transport. USB and SPI retry with a budget (a timer or work item re-sends
the mode switch or re-issues reads) and past it ask WDF to restart the device; statuses that mean the
device is going away (`hid::status::is_device_gone`) do not spend the budget. The Bluetooth filter
re-issues a failed read at once a few times, then keeps retrying from its 3-second recovery timer,
and asks for a restart only when it cannot build a lower read.

## Testing

- **C oracle**: the original C drivers were compiled against a recording fake of KMDF and run; the
  crates' tests replay those records (`crates/*/tests/*/fixtures/`). Intentional fixes are checked
  against the fixed behaviour and counted. The records of the retired UMDF driver went with it, so
  the older Wellspring MacBooks keep one C vector per family
  ([port records](rust-port/README.md#how-the-port-was-verified)).
- **Framework model**: `crates/amtptp-core/tests/support/framework.rs` records the framework calls
  the crates order for the glue and panics on calls a driver must not make (double completion,
  deleting a request in flight, cancelling without a reference).
- **Random input**: the parsers of data the trackpad sends get seeded random input.
- **Checks**: `cargo xtask check` runs the line limit, rustfmt, the SPI driver's dependency graph,
  the documents' links, anchors and crate paths with the host rustdoc, the host tests, and strict
  Clippy for the host crates and the drivers (x64 and arm64); CI runs the same steps with the same
  toolchain, pinned in [`rust-toolchain.toml`](../rust-toolchain.toml). xtask's own tests cross-check the INF, the driver list, the WPR profile and the README.
- **Hardware**: see the port records for what has run on which device, and
  [driver-verifier.md](rust-port/driver-verifier.md) for the Driver Verifier procedure.
