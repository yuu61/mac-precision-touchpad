# AmtPtpBthFilter: the Bluetooth lower filter

`AmtPtpBthFilter` is a KMDF lower filter on the Magic Trackpad 2's Bluetooth HID device node
(`BTHENUM\{00001124-0000-1000-8000-00805f9b34fb}_VID&0001004c_PID&0265`), below `HidBth`. It has no
C counterpart: it replaces the HIDCLASS detour of `AmtPtpHidFilter` (see [hidfilter.md](hidfilter.md),
"The data source").

* `crates/amtptp-usb-bt/src/bluetooth/bth.rs`: the pure part, shared with `AmtPtpHidFilter` (host-tested).
* `drivers/bth-filter`: the KMDF glue (`lib.rs`, `brb.rs`, `sdp.rs`, `interrupt.rs`, `hold.rs`).

## Why

The trackpad sends its multitouch report `0x31` and accepts the mode-switch feature `0xF1` without
declaring either in its SDP HID descriptor (135 bytes: input `0x02` and `0x90`, feature `0x55`).
HIDCLASS drops undeclared reports, so the C driver read `HidBth` directly through a patch of
HIDCLASS's dispatch table. That made it a second reader of `HidBth` beside the trackpad's own
HIDCLASS, and about 3% of the reports went to HIDCLASS and were lost ([hidfilter.md](hidfilter.md),
"Competing reader on Bluetooth").

This filter makes HIDCLASS deliver the reports itself, so `AmtPtpHidFilter` can read them like any
HID client.

## What it does

### 1. The SDP descriptor

`HidBth` reads the HID service's SDP attributes once per start (`HidBthInitDevice`), through its
lower device: `IOCTL_INTERNAL_BTHENUM_GET_DEVINFO`, `IOCTL_INTERNAL_BTHENUM_GET_ENUMINFO`,
`IOCTL_BTH_SDP_CONNECT` (with `SDP_CONNECT_CACHE`, so bthport answers from its cache), then
`IOCTL_BTH_SDP_SERVICE_ATTRIBUTE_SEARCH` twice (a 9-byte buffer for `requiredSize`, then the full
one), then `IOCTL_BTH_SDP_DISCONNECT`. A reconnect after a power cycle does not repeat it.

For each `SERVICE_ATTRIBUTE_SEARCH` at `PASSIVE_LEVEL`, the filter (`sdp.rs`):

1. sends the same search down with its own 4 KB buffer;
2. appends [`VENDOR_TLC`] to the report descriptor in the returned stream
   ([`augment_sdp_attribute_list`]); every enclosing SDP element gets its new length, and a length field
   only widens when it must;
3. answers `HidBth` itself, the way the stack does: the full stream when it fits (`Information` = 8 +
   size), else `requiredSize` only (`responseSize` 0, `Information` = the buffer size).

So both calls report the same exact size (Magic Trackpad 2: 271 bytes become 310). Anything
unexpected (another IRQL, a failed or oversized search, a stream it cannot parse, a descriptor that
already declares `0x31` or `0xF1`) forwards the original request unchanged instead.

The response is an SDP `AttributeLists` (a sequence of attribute lists, one per record); a cached
record (`BTHPORT\Parameters\Devices\<addr>\CachedServices`) is a single attribute list. The parser
handles both.

The vendor collection is appended last, so HIDCLASS exposes it as `Col03` and `Col01`/`Col02` keep
their hardware IDs:

```
06 01 FF  09 31  A1 01          Usage Page (Vendor FF01), Usage 0x31, Collection (Application)
  85 31  15 00  26 FF 00        Report ID 0x31, Logical 0..255
  35 00  45 00  65 00  55 00    reset the physical range, unit and exponent the earlier collections set
  75 08  95 8B  09 01  81 02    139 data bytes, Input
  85 F1  95 02  09 02  B1 02    Report ID 0xF1, 2 data bytes, Feature
C0
```

### 2. The interrupt channel

HIDCLASS walks each read in steps of the declared report length and drops a shorter remainder
(`HidpInterruptReadComplete`), so a report whose length depends on the number of fingers (4 + 9n
bytes) cannot be declared as it is. The filter pads it (`interrupt.rs`, [`pad_interrupt_payload`]):

| Payload | Becomes |
|---|---|
| `A1 31 <raw report>`, raw ≤ 139 bytes | `A1 31 <raw report> 00… <raw length>`, 141 bytes |
| `A1 02 <mouse report>` (the trackpad is in mouse mode) | `A1 31 02 00… 00` (length 0): a *mode-lost marker* |
| anything else (`0x90` battery, …) | unchanged |

`AmtPtpHidFilter` reverses it ([`unpad_report`]): a multitouch report gets its real length back; a
marker becomes a one-byte report of the original ID, which makes it send the mode switch again (the
recovery after the trackpad's power switch, PR #10), unless a switch that succeeds was being sent; it
flushes the markers HIDCLASS queued before the device was configured (HF-B8 in the
[HidFilter record](hidfilter.md#decisions-per-spec-bug)). The battery report still reaches `Col02`.

A transfer is padded only when all of these hold:

* it is on a HID interrupt channel: the filter records the channel handle when an open
  (`BRB_L2CA_OPEN_CHANNEL`, `…_RESPONSE`, or the enhanced variants) completes with PSM `0x13`, and
  forgets it on `BRB_L2CA_CLOSE_CHANNEL`. On completion, the `Psm`/`Response` union holds the PSM for
  an outgoing open (start) and for an accepted incoming one (reconnect after a power cycle);
* its buffer was exactly 141 bytes when it was submitted: `HidBth` sizes each interrupt transfer as
  the upper read plus one byte, and HIDCLASS reads the declared report length (140);
* it succeeded, and nothing of the L2CAP packet was left over (`RemainingBufferSize` 0).

### 3. The mode switch waits for the interrupt channel

After a reconnect `HidBth` sends the mode switch that `AmtPtpHidFilter` queued (`SET_REPORT` of
feature `0xF1`, `53 F1 02 01` on the control channel) as soon as the control channel is configured,
before the trackpad has opened the interrupt channel. The trackpad leaves such a switch unanswered:
`HidBth` fails it after 5 s, and the switches sent right after that are refused (see the
[HidFilter record](hidfilter.md#sleep-and-resume-on-hardware)). A switch sent once the interrupt
channel is open was answered within 0.5 s each time.

So the filter (`hold.rs`, [`hold_transfer`]) parks an outgoing ACL transfer in a manual queue when
all of these hold:

* it is not on an interrupt channel;
* its first two bytes can be read without a mapping (`Buffer`, or an MDL with a system address) and
  are `53 F1`;
* no interrupt channel is open.

It sends the transfer down unchanged when an interrupt channel opens (after the channel is
recorded), when a channel open fails, or 500 ms after it was parked ([`MODE_SWITCH_HOLD_CAP_MS`], a
one-shot timer), whichever comes first. `HidBth` times the request from when it sent it, so the hold
uses part of its 5 s. A parked request that `HidBth` cancels, or that is still parked when the
device goes away, is completed by the framework. The queue is not power-managed, like the default
queue.

The decision, the park and the release share no lock. A channel can open, and its release find
nothing parked, between the decision and the park, so the filter checks again once the request is
parked and then releases it itself (`Recheck`). That needs the completion of the open to record the
channel before it releases (`interrupt.rs`). The crate's tests run both interleavings against a model
of the queue; the order in `interrupt.rs` has no test, and if it were reversed the cap would still
send the switch, 500 ms late.

### 4. Everything else

Every other request, BRBs included (also the undocumented types `0xC101`/`0xC102` that `HidBth`
sends), goes down unchanged with send-and-forget. Only channel opens and the qualifying interrupt
transfers get a completion routine.

## HidBth facts this relies on (measured, 2026-11-27)

Measured with a trace-only lower filter at the same position (a PoC, not kept) and the BTHPORT HCI
trace, on Windows 11 build 26300:

* The SDP requests and all BRBs go through `HID_DEVICE_EXTENSION.NextDeviceObject`, i.e. through a
  lower filter of the BTHENUM node (also seen statically in `HidBthGetSdpRecord` and
  `HidBthSendBrbAsync`).
* `HidBth` has no buffer of its own for the interrupt channel: each `IOCTL_HID_READ_REPORT` becomes
  one `BRB_L2CA_ACL_TRANSFER` (IN, `ACL_SHORT_TRANSFER_OK`) of the read's size plus one byte.
* A packet larger than the transfer completes it with `RemainingBufferSize` > 0, and the rest goes to
  the next IN transfer. With the original descriptor HIDCLASS read 8 bytes, so every multitouch packet
  was split; that was where the C driver's `STATUS_DEVICE_DATA_ERROR` came from (all 27 failures in
  one run were a continuation fragment landing in the filter's read).
* The filter position saw the start of 2247 of the 2248 interrupt PDUs the HCI trace recorded.

## BRB layout

wdk-sys has no `bthddi.h` bindings. `brb.rs` writes out the offsets and sizes it uses; they were
measured by compiling the WDK 10.0.28000 `bthddi.h` with `offsetof`/`sizeof` for x64 and ARM64, which
agree (`BRB_HEADER` 112 bytes; `_BRB_L2CA_ACL_TRANSFER` 168 with `BufferSize` @132, `Buffer` @136,
`BufferMDL` @144, `RemainingBufferSize` @160; the open structures 368 and 480 with `ChannelHandle`
@112 and the PSM @120; `_BRB_L2CA_CLOSE_CHANNEL` 128 with `ChannelHandle` @120). Compile-time
assertions keep each field inside its structure, and a field is read only after `BRB_HEADER.Length`
shows that the BRB covers the structure of its type. The build refuses other targets.

The transfer buffer is reached through `Buffer` or, without one, through an MDL that already has a
system address (`MDL_MAPPED_TO_SYSTEM_VA` or `MDL_SOURCE_IS_NONPAGED_POOL`); the filter never maps one.

## INF

`AmtPtpDevice.inx` binds the BTHENUM hardware ID to `AmtPtpBthFilter_Device`, which installs the inbox
function driver through `Include = hidbth.inf, input.inf` and `Needs = HIDBTH_Inst.NT, HID_Inst.NT`
(`.NT.HW` and `.NT.Services` likewise), registers `AmtPtpBthFilter` using `AddFilter`, and binds `Col03` to the
null device. On Windows 11 the separate `Col01` installation gets its function driver from
`MsHidKmdf.inf`. See [the OS-specific INF sections](packaging.md#framework-version-and-os-floor).

## Hardware verification (2026-11-27, Magic Trackpad 2 `REV_0871`, Windows 11 26300)

* `Col03` appears as page `0xFF01`, usage `0x31`, input 140 bytes, feature 3 bytes.
* Padded reports read from `Col03`: raw lengths 13/22/31/40 (one to four fingers), none malformed.
  The trackpad never sent a 4-byte report: lifting is reported per finger.
* With `AmtPtpHidFilter` reading `Col03` (no detour): in 20 s of one- to three-finger gestures, the
  interrupt PDUs on the air, the reports this filter padded and the reports `AmtPtpHidFilter`
  delivered were equal in every second (879 each); no read failed.
* Power switch: after the reconnect, four mouse reports arrived as markers; `AmtPtpHidFilter` sent
  the mode switch again and multitouch resumed about 0.1 s later.
* Disabling and re-enabling `Col03`: `AmtPtpHidFilter` closed the source on the query-remove (its
  two reads in flight were cancelled), reopened it on arrival and sent the mode switch (success).
* After a reboot (no detour patch left in memory from earlier builds): input works.

Sleep and resume ran in later sessions (PR #17, #27 and #28; see the
[HidFilter record](hidfilter.md#sleep-and-resume-on-hardware)). Not verified: ARM64 on hardware.

### The mode switch's hold

Same trackpad and Windows build, with BTHPORT traced, on three builds: the hold before its logic
moved into the crate (A), a probe without the release on open, to run the cap (B), and the code as
committed (C). For B and C, `VerifierOn` was set for `AmtPtpBthFilter` before the driver loaded (the
KMDF verifier's state was not confirmed with a dump).

* `ControlTransferOut` showed every switch as 4 readable bytes starting `53 F1`; `SET_IDLE`
  (`90 00`) and every switch sent with the interrupt channel open passed (A, C).
* Two resumes in which the host's page of the trackpad succeeded, one each on A and C: the switch
  was held 13 and 16 ms, went out when the interrupt channel opened and was answered 32 and 31 ms
  later. The device was configured 1.23 s (A) and 0.76 s (C) after `D0Entry`, against 6.7 to 7.0 s
  in three resumes with the 300 ms retry and no hold.
* Three reconnects after the USB cable was unplugged: held 14 ms (A), 9 and 15 ms (C); the switch
  took 43, 39 and 37 ms.
* The cap (B): a switch parked 10 ms before the interrupt channel opened was sent 507 ms after it
  was parked and succeeded.
* When the page fails, the switch reaches this filter only once the link is up, so the hold does not
  shorten the wait. Twice on A the host's page timed out after 5.1 s (`ConnComplete` status 0x04),
  the switch timed out after 5.0 s, the trackpad connected on its own, and the next switch, held
  10 ms, configured the device 6.6 and 6.0 s after `D0Entry`. Once on C the page failed at once (the
  trackpad was connecting on its own); the switch was cancelled after 0.5 s, and
  `AmtPtpHidFilter`'s timer sent the next one 2 s later, on the open channel (configured 2.55 s after
  `D0Entry`). No resume ran on a build without the hold in the same session.
* Power switch (A, C) and `Col01` disable/enable (A): the switch went out with the interrupt channel
  open and was not held. Each switch after a hold succeeded, input came back on Bluetooth and on
  USB (C also slept and resumed once on USB), and no WDF call failed.
* Not run on hardware: the `OpenFailed` and `Recheck` releases, and a parked request that `HidBth`
  cancels.

## Tracing

Provider `AmtPtpBthFilterTraceProvider`, id `849adcb8-3936-417a-a967-0f281ec3c07f`. Keywords: 0x1
driver and device, 0x2 SDP, 0x4 interrupt channel.

* Informational: `DriverInitialized`, `DriverContextCleanup`, `DeviceAdd`, `SdpAugmented` (original
  and augmented size, the output buffer length and `Information`), `InterruptChannelOpened` and
  `InterruptChannelClosed` (channel handle), `ModeSwitchHeld` (channel handle) and
  `ModeSwitchReleased` (reason: `InterruptChannelOpened`, `OpenFailed`, `Cap` or `Recheck`).
* Warning: `SdpPassThrough` (reason and status), `PadBufferUnavailable`.
* Error: `CallFailed` (WDF call and status).
* Verbose, one per report: `ReportPadded` (bytes received), `PadSkipped` (bytes received and left over).
* Verbose, one per outgoing transfer that is not on an interrupt channel: `ControlTransferOut`
  (channel handle, buffer size, whether the first two bytes were readable, those bytes, and whether
  an interrupt channel was open).

[`VENDOR_TLC`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/sdp.rs
[`augment_sdp_attribute_list`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/sdp.rs
[`pad_interrupt_payload`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/report.rs
[`unpad_report`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/report.rs
[`hold_transfer`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/hold.rs
[`MODE_SWITCH_HOLD_CAP_MS`]: ../../crates/amtptp-usb-bt/src/bluetooth/bth/hold.rs
