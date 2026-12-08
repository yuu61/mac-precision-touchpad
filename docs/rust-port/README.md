# Rust port records

USB devices now share the KMDF driver. The settings app and its vendor report have been retired. The records below document the port and the changes since. For the current structure see [architecture.md](../architecture.md); for building see the [current packaging guide](packaging.md).

The four drivers were rewritten from C (commit 2edb0f2) to Rust. These documents record how
the port was done and what changed.

| Document | Content |
|---|---|
| [usbum.md](usbum.md) | AmtPtpDeviceUsbUm (UMDF): decisions per C defect, fixture coverage, WDF glue mapping |
| [usbkm.md](usbkm.md) | AmtPtpDeviceUsbKm (KMDF, T2): same |
| [spikm.md](spikm.md) | AmtPtpDeviceSpiKm (KMDF, SPI): same |
| [hidfilter.md](hidfilter.md) | AmtPtpHidFilter (KMDF, Bluetooth Magic Trackpad 2): same |
| [bthfilter.md](bthfilter.md) | AmtPtpBthFilter (KMDF, new: lower filter below HidBth that declares and pads the Magic Trackpad 2 reports, replacing the HIDCLASS detour) |
| [packaging.md](packaging.md) | Building, packaging and signing; framework versions and OS floor; the one INF |
| [packaging-history.md](packaging-history.md) | INF and packaging changes during the port (standalone HidFilter INF, UMDF driver, MSBuild pipeline) |
| [driver-verifier.md](driver-verifier.md) | Running the drivers under Driver Verifier and the KMDF verifier on a Magic Trackpad 2; the run of 2026-12-02 and what it did not check |
| [specs/](specs/) | Porting analyses of the C drivers (`usbum.md`, `usbkm.md`, `spikm.md`, `hidfilter.md`) and of the code shared between them (`crosscut.md`). Bug IDs such as `UM-B7` or `HF-B15` refer to the `Bn` items in these analyses. IDs such as `KM-X8` or `HF-X2` name changes that are not in C, in the record of that driver. File:line references point into the C tree at commit 2edb0f2. |

## Behavior policy

The rewrite is meant to be behavior-preserving. Every C defect listed in the analyses was
classified with one of these rules, and the classification is recorded in the per-driver
documents:

- **P1 PRESERVE** everything observable outside the driver: report and HID descriptor bytes,
  device attributes (including VendorID 0x8910 where the C driver reports it), input report
  bytes with every quirk (coordinate formulas, clamps, tip/confidence thresholds, contact IDs,
  ScanTime exactly as the C code computes it), feature-report semantics, NTSTATUS values and
  Information sizes, IOCTL routing, USB/SPI wire bytes, mode-switch sequences, timers, PnP and
  power behavior, queue configuration, registry reads and INF bindings.
- **P2 FIX** anything that was undefined behavior, memory-unsafe, a resource leak or a hang:
  out-of-bounds reads and writes, uninitialized bytes sent to the host (reports are now
  zero-initialized), use-after-free, writes into a stack copy instead of the caller's buffer,
  buffer overruns, requests that were retrieved but never completed, `WdfObjectDelete(NULL)`,
  paged pool used for transfer buffers, data races on plain fields (now atomics). The fix chosen
  is the behavior the C code evidently intended and closest to what it observably did.
- **P3 KEEP** other logic defects as they are (for example the selective-reporting bit order,
  SET_FEATURE always returning success in UsbUm, ScanTime being 0, the HQA certification report
  carrying only its first blob byte, VendorID 0x8910 not matching what the settings app looks
  for). These are listed as "preserved known issues" so they can be fixed deliberately later.

Later pull requests fixed several P1 and P3 items on purpose: ScanTime and the full HQA report
(PR #7), the selective-reporting bit order (PR #8), the UsbUm feature-report statuses, contact IDs
with liftoff reports, confidence, coordinate clamps and the HID descriptors (PR #13 and #14), and
`STATUS_DATA_ERROR` for more than five fingers on USB (PR #16). PR #16 also removed the device
interfaces, which nothing opened. The per-driver tables mark each such item `FIXED` or `REMOVED`;
the items still marked `PRESERVED`, such as VendorID 0x8910, are unchanged. The records and the
tests call the fixes of PR #13 and #14 "Step 2".

## How the port was verified

- The hardware-independent logic lives in the `no_std` crates under `crates/`. Their tests replay
  fixtures recorded by compiling the original, unmodified C sources against a recording fake of
  KMDF/UMDF and executing them (`crates/*/tests/*/fixtures/README.md` describes each fixture set).
  Every record is replayed; records whose C result is undefined behavior or a P2 defect are
  checked against the fixed behavior instead and counted explicitly.
- The USB driver's records come from C's AmtPtpDeviceUsbKm, whose table held only the T2 Macs:
  the T2 rows and the fallback row (Type4) replay its 5,676 input records. The older Wellspring
  MacBooks, which C served from the UMDF driver, are covered more thinly. Their descriptors are
  compared with that driver's (`crates/amtptp-usb-bt/tests/hid/fixtures/um.txt`). Their decoding is
  checked against C with one frame per family, the vectors in
  `crates/amtptp-usb-bt/tests/usb/fixtures/legacy_usb.txt`: the UMDF driver's 13,292 records, its
  packet corpora included, were removed with it in c39b7bf (PR #16). For WS3 to WS8 (Type2 and
  Type3), those 8 vectors and the unit tests of `amtptp_usb_bt::wellspring::input` are the whole
  check. WS9 (0x0272, Type4) decodes like the T2 rows, but its geometry has one vector and its
  descriptor is checked only against the WS8 row's. No Wellspring or T2 MacBook has run the port.
- The WDF glue under `drivers/` is not covered by those fixtures. It was reviewed against the C
  sources function by function, with every request path (completed or forwarded exactly once)
  and every callback (IRQL, code section) accounted for. Since PR #21 and #22 the glue makes one
  framework call per trait method, and the host crates order those calls (read pipeline, power and
  PnP callbacks, mode switches); a recording model of the framework
  (`crates/amtptp-core/tests/support/framework.rs`) checks that order against the C records and
  panics on calls a driver must not make.
- The kernel-mode parsers of data the trackpad sends (the SDP attribute list, the interrupt-payload
  padding and the SDP response framing) also get seeded random input in their unit tests.
- On hardware (x64): AmtPtpHidFilter and AmtPtpBthFilter with a Bluetooth Magic Trackpad 2, and
  AmtPtpDeviceUsbKm with the same trackpad over USB (since 2026-11-29); see their records.
  The former UMDF driver (AmtPtpDeviceUsbUm, removed in c39b7bf) also ran there.
  AmtPtpDeviceSpiKm has not been run on hardware.
- Under Driver Verifier and the KMDF verifier (x64, 2026-12-02): the Bluetooth and USB drivers of a
  release package, with no crash. The run did not check paged code at raised IRQL; see
  [driver-verifier.md](driver-verifier.md).
