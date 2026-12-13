# AmtPtpDeviceUsbKm: Rust port record

The KMDF driver now also handles the Wellspring MacBooks and the USB Magic Trackpad 2. The T2 records below describe the original port.

The C driver is `src/AmtPtpDeviceUsbKm` at commit 2edb0f2. The Rust port has two parts:

- `crates/amtptp-usb-bt` (GPL-2.0-only, `no_std`) holds the logic that runs without WDF. USB
  lifecycle, mode transitions, the model table (`usb::config`) and the glue's entry points are
  under `src/usb`, and the packet formats under `src/wellspring`. The `src/usb.rs` rustdoc describes
  the contract for the glue.
- `drivers/usb` is the KMDF 1.31 glue. Entries below marked *glue* are decisions the
  glue has to implement; the core provides the constants or functions for them.

The porting spec is [`specs/usbkm.md`](specs/usbkm.md), including its verification addendum. Bug IDs `KM-Bn` are the spec's `Bn` (§10.1).
The policy terms come from the [behavior policy](README.md#behavior-policy):

- **PRESERVED (P1/P3)**: the behavior is kept as is, because it is observable or is a logic bug.
- **FIXED (P2)**: the behavior was undefined, memory-unsafe, a leak or a hang. The port fixes it in the way closest
  to what the C intended.

## Decisions per spec bug

| ID | Decision | What the Rust code does |
|---|---|---|
| KM-B1 | FIXED (PR #7) | `amtptp_core::io::scan_time::ScanClock` reports the time since the first report of the session in 100 µs units: the first report is 0 and the 16-bit value wraps every 6.5536 s. D0Entry caches the QPC frequency (`UsbHardware::query_performance_frequency`) and starts a new session (`lifecycle::d0_entry`). The reader passes the return value of `KeQueryPerformanceCounter(NULL)`, the counter, not the out-parameter (`wdf_support::time::query_performance_counter`). |
| KM-B2 | FIXED (PR #7) | GET_FEATURE 0x08 writes all 257 bytes, the report ID and the 256-byte certification blob (`amtptp_core::hid::feature::get_feature`). Information is 257 (KM-B13). |
| KM-B3 | PRESERVED (P1) wire, FIXED (P2) buffer | Both setup packets keep `wLength = 4` (`wellspring::WELLSPRING_DATA_LEN`). The SET_REPORT data stage is `[buf0, mode, buf2, buf3]`. The buffer is a full 4 bytes, zeroed by `set_wellspring_mode`, so there is no pool overrun on the read and no over-read on the write. Bytes the device does not return are `00`. |
| KM-B4 | FIXED (P2) | The port does not allocate a buffer per transfer: one 4-byte buffer lives under the mode-switch lock (`DeviceContext::mode_switch_lock`). No allocation can fail, and there is no `WdfObjectDelete(NULL)`. |
| KM-B5 | PRESERVED (P3) | The GET_REPORT byte count is not checked. |
| KM-B6 | FIXED (P2) | When `WdfRequestRetrieveOutputMemory` fails for a dequeued READ_REPORT, the read pipeline (`amtptp_core::io::pipeline::deliver_to_parked_read`) completes it with that status and Information 0. In C it leaked, non-cancelable, and removal hung. |
| KM-B7 | FIXED (P2) | When the output buffer is shorter than 50 bytes, the request is completed with `STATUS_BUFFER_TOO_SMALL` (the `WdfMemoryCopyFromBuffer` status) and nothing is written. In C it leaked. |
| KM-B8 | FIXED (PR #16) | C completed a frame with more than 5 finger blocks with `STATUS_DATA_ERROR` and Information 0 (inside the `PtpReportTouch` gate). The port decodes up to `MAX_FINGERS` (16) blocks, and the `ContactTracker` (KM-B18) reports at most 5 of them: the read completes with `STATUS_SUCCESS` and the 50-byte report. The input replay checks C's `res=data_error` records against that. |
| KM-B9 | FIXED (P3) | `lifecycle::configure_continuous_reader` returns the `WdfUsbTargetPipeConfigContinuousReader` status, and PrepareHardware fails with it. |
| KM-B10 | FIXED (P3) | `lifecycle::d0_exit` switches wellspring mode off best effort and always returns `STATUS_SUCCESS`; the OFF status is only traced (`D0ExitOutcome::mode_switch_status`). C returned it, so a surprise removal (where the transfer always fails) or a failed transfer at sleep failed the power-down. A failed OFF transfer leaves the mode unknown (KM-X10); C kept `IsWellspringModeOn` set. |
| KM-B11 | PRESERVED (P1) status, FIXED (P3) condition | `lifecycle::d0_entry` does not fail on the wellspring-ON status: as in C, it then samples QPC, starts the reader and returns the pipe start's status. (From 6758d42 until PR #26 the port failed `D0Entry` instead; on hardware that turned a failed GET right after plugging the cable in into a failed start.) The port then also retries the switch (KM-X9). The switch runs before the reader starts, now unconditionally: C's condition `PtpReportButton \|\| IsWellspringModeOn` was always true while SET_FEATURE 0x06 was ignored, and would otherwise leave the device in mouse mode after a resume with the button switch off. |
| KM-B12 | FIXED (P2) *glue* | `WdfPdoInitAllowForwardingRequestToParent` (a PDO-only API, rejected by KMDF on a filter `DeviceInit`, with a verifier break) is not called. It has no other effect. The wire test asserts the DeviceAdd call list without it. |
| KM-B13 | FIXED (P3) GET, PRESERVED (P1) SET | A GET_FEATURE that succeeds completes with Information = the report's length, 3 for 0x07 and 257 for 0x08 (the shared handler `amtptp_core::io::requests::get_feature` sets it to the length of the report it wrote), as the HID minidriver contract asks: HIDCLASS passes it to the caller as the bytes returned (`DeviceIoControl` on the touchpad collection: 0 before, 3 and 257 with the change, 2026.1213.85.1). C completed it with 0, and so did the port until 2026-12-13. SET_FEATURE and every failure still complete without `WdfRequestSetInformation`, as in C: HIDCLASS returns 0 for a SET anyway. |
| KM-B14 | FIXED (Step 2) | `SET_FEATURE` 0x04 with `reportBufferLen < 2` returns `STATUS_INVALID_BUFFER_SIZE` with no transfer. Mode 0 (`PTP_COLLECTION_MOUSE`) switches Wellspring mode off when on and completes with `STATUS_SUCCESS` (or the transfer status); mode 3 switches Wellspring mode on when off; other mode values succeed with no action. Packets arriving while Wellspring mode is off are discarded without dequeuing `READ_REPORT` (`reader::interrupt_packet`). |
| KM-B15 | FIXED (P3) | SET_FEATURE 0x06 sets `PtpReportTouch` from bit 0 (Surface Switch) and `PtpReportButton` from bit 1 (Button Switch) of byte 1 (`amtptp_core::hid::feature::decode_set_feature`, shared with SPI and BT since PR #30); the reader completion honours them. A report without byte 1 changes nothing. |
| KM-B16 | FIXED (P2) | A NULL `reportBuffer` follows the rule of the three drivers (`amtptp_core::hid::feature`, SPI-X1 and SPI-X2 in spikm.md): the report ID is checked first, then the length, and a NULL buffer fails with `STATUS_INVALID_DEVICE_REQUEST` where the driver would touch a byte inside `reportBufferLen` (GET 0x07/0x08 with a length that holds the report, SET 0x04/0x06 with `reportBufferLen >= 2`). A shorter length gives the length's status, as with a buffer. Until 2026-12 the glue passed the core an empty slice, so GET and SET 0x04 failed with `STATUS_INVALID_BUFFER_SIZE` and SET 0x06 succeeded without a change. No C record has a NULL `reportBuffer` (the fixtures README excludes them); unit tests cover it. |
| KM-B17 | FIXED (Step 2) | GET_DEVICE_ATTRIBUTES writes the complete 32-byte structure with zeroed reserved fields (`hid::device_attributes`, written by the shared `amtptp_core::io::requests::get_device_attributes`). |
| KM-B18 | FIXED (Step 2) | `amtptp_core::domain::ContactTracker` maintains persistent `ContactID`s by nearest-neighbor matching, synthesizes 1-frame `TipSwitch = 0` liftoff reports, and latches `Confidence = 0` palms (`major >= 2500 \|\| minor >= 2500`). |
| KM-B19 | FIXED (Step 2) | X and Y are clamped to `0..=(max - min)`; Y is inverted (`y.max - abs_y`). |
| KM-B20 | FIXED (P2) stale handle, FIXED (P3) selection | `lifecycle::select_interrupt_interface` resets `InterruptPipe` before the selection and takes the first interrupt **IN** pipe. A restart that finds none fails with `STATUS_INVALID_DEVICE_STATE`; C kept the deleted pipe handle, a use-after-free, and took the first interrupt pipe whatever its direction. |
| KM-B21 | FIXED (Step 2) | Clean 511-byte report descriptors (`hid::REPORT_DESCRIPTOR` for 15/16-inch and fallback, `hid::REPORT_DESCRIPTOR_T2_13` `12992x7855` / `1352x836` for 13-inch `0x027a`/`0x027b`), with `GLOBAL_RESET` after all five finger collections and `Scan Time`, and `Input Mode` logical maximum `3`. |
| KM-B22 | PRESERVED (P3) *glue* | `FILETYPE VFT_APP` in the version resource is a driver-crate resource matter, not core logic. |
| KM-B23 | PRESERVED (P1) *packaging* | Duplicate INF hardware IDs are an INF matter (`packaging/AmtPtpDevice.inx`). |
| KM-B24 | PRESERVED (P1) *glue* | `Irp->UserBuffer` is checked only for NULL (`HidRequests::get_feature_packet` / `set_feature_packet` return `None`). The glue builds the report slice from `(reportBuffer, reportBufferLen)` and trusts hidclass. |
| KM-B25 | PRESERVED (P3) | READ_REPORT is forwarded to the InputQueue without a length check (`hid::InternalIoctl::ReadReport`). A short buffer fails at dequeue: with B6/B7 fixed, it is completed with `STATUS_BUFFER_TOO_SMALL` instead of leaking. |
| KM-B26 | N/A | WPP is replaced by TraceLogging, so the format mismatch no longer exists. |
| KM-B27 | FIXED (P2) *glue* | The transfer buffer is non-paged, as a URB transfer buffer must be: it is the 4-byte buffer under the mode-switch lock in the device context (KM-B4), not pool memory. C allocated it from PagedPool with tag `'PTPC'`. |
| KM-B28 | PRESERVED (P1) | `select_interrupt_interface` calls `SetNoMaximumPacketSizeCheck` on every visited pipe. `prepare_hardware` always runs it before `configure_continuous_reader`. |

### Other P2 fixes (no spec bug ID)

| ID | What the Rust code does |
|---|---|
| KM-X1 | Data races on plain context fields (reader completion at DISPATCH vs. I/O vs. PnP) are removed. Every field of `state::DeviceState` that the C context has is an atomic with `Relaxed` ordering, and each is written field by field as in C. The fields the port adds (the mode word of KM-X10, the mode-recovery claim and budget) use acquire/release. |
| KM-X2 | `Bcm5974ConfigTable` has no sentinel. `config::config_index_for_pid` is a bounds-checked scan with fallback row 0, giving the same results as C. |
| KM-X3 | `touch_major << 1` / `touch_minor << 1` on negative ints (UB) are computed as `wrapping_mul(2)`, which is the MSVC result. Packed or unaligned `TRACKPAD_FINGER` loads are replaced by explicit LE decoding of the needed fields only. |
| KM-X4 | Unreachable NULL dereferences are guarded. Before the first PrepareHardware, `DeviceState::config()` returns the fallback row (C: `DeviceInfo == NULL`). `d0_entry` without an interrupt pipe returns `STATUS_INVALID_DEVICE_STATE`, and `d0_exit` skips the stop (C: `WdfUsbTargetPipeGetIoTarget(NULL)`). |

### Dropped dead code (spec §10.2)

These are dropped: `PtpInputOn`, `QUEUE_CONTEXT`, `DbgIoControlGetString`, the identical per-PID switch branches, the
`wReportLength == 0` and `DeviceInfo == NULL` checks, `isTargetStarted`, and the TYPE1/2/3/5 parsing.

These are kept: the TYPE3 shortcut in `set_wellspring_mode` and the `STATUS_UNKNOWN_REVISION` path. Both are cheap
and unreachable. `UsbDeviceTraits` is stored for tracing.

## Fixture coverage

Each fixture file has one test (`tests/usb/descriptors.rs`, `ioctl.rs`, `feature.rs`, `input.rs`, `wire.rs`). Each test
puts every record into exactly one named bucket and asserts both the per-file total and every bucket count. The
fake WDF USB side is `tests/usb/fake.rs`, which follows the fixture README's harness model. `tests/usb/golden.rs`
holds the spec's golden vectors (§7.4 A/B/B′/C/D, §6.3 wire bytes, §5.3/5.5/5.6, Appendices A/B), typed in from the
spec.

| File | Records | Processed | Of which P2-fixed behavior is asserted | Skipped |
|---|---|---|---|---|
| descriptors.txt | 173 | 172 | (18 use the modeled framework status for zero-length / <32-byte output retrieval) | 1 |
| ioctl.txt | 61 | 61 | - | 0 |
| feature.txt | 140 | 140 | 4 `ub_oob_read` (2 differ from C), 2 `c_bugcheck_B4` (no `obj_delete:null`) | 0 |
| input_027a.txt | 1134 | 1134 | 2 `c_leak_B6`, 2 `c_leak_B7` (completed `0xc0000023`) | 0 |
| input_027b.txt | 1134 | 1134 | same | 0 |
| input_027c.txt | 1134 | 1134 | same | 0 |
| input_027d.txt | 1134 | 1134 | same | 0 |
| input_ffff.txt | 1145 | 1145 | same | 0 |
| wire.txt | 240 | 240 | 2 `c_bugcheck_B4` steps, 1 `c_stale_handle_B20` step (`0xc0000184`, pipe -1, no reader config) | 0 |

Details:

- **descriptors.txt**: the only skipped record is `kind=layout device_context=80 ...` (reason
  `c_memory_layout`). It holds the field offsets of the C `DEVICE_CONTEXT`, and the Rust context is a different type
  that nothing outside the driver sees. The other `layout` record is asserted key by key, so an unknown key fails.
  The sentinel `config_row idx=5` is asserted as all-zero, at index `CONFIG_TABLE.len()`. `consts.paged_pool=1`
  documents the C PagedPool. The port's buffer is in the non-paged device context (KM-B27).
  The 110 `ioctl` records run through the driver's dispatcher (`dispatch::dispatch_internal_ioctl`) on the
  recording framework model, and their `ops` are compared with the model's call log (`common::c_ops`), with the
  report descriptor's length as C's 493.
- **ioctl.txt**: the `route` records run through the dispatcher on the model as well; their `ops` are compared
  without C's `get_params` (the port has the lengths from the callback) and without the move of a SET_FEATURE to
  the passive-level queue, which is the port's.
- **input_*.txt**:
  - The `kind=defaults` line is consumed as the defaults of the 1000 random records (bucket `defaults_line`).
  - Of the successful reports, 278, 242, 287, 280 and 305 (`027a`, `027b`, `027c`, `027d`, `ffff`) are compared
    byte for byte with C, with ScanTime 0. The others differ from C only by the Step 2 fixes (KM-B18, KM-B19) and are
    compared with the spec model of those fixes. So are the reports of the `data_error` records, which C failed and
    the port completes with a report.
  - The 22 `unreachable_state` records (gates off, `LastReportTime != frequency`) are **asserted**, not skipped. The
    gates are core inputs. The C recorded ScanTime as 0; the port's first report of a session is 0 too, and the test
    compares the ScanTime bytes with 0 (KM-B1).
  - Field exception, bucket `driver/no_request` (2 per file): there is no request, so `out` is not a driver
    result. The test asserts that it is a buffer the driver never touched: either the previous case's `out`
    (`req-none`, a 3-contact report for a 2-finger packet) or the untouched prefill (`req-none-6fingers`). `res`,
    `completed` and the queue depths are compared.
  - Each record runs through the driver's reader completion (`reader::interrupt_packet`) on the recording
    framework model (`tests/usb/model.rs`). A packet of another length while raw mode is requested therefore queues
    the mode recovery, where the C record only says it was dropped. The `ops` of the 27 records per file that carry
    it are not compared with the model's call log; the order-relevant outcomes are asserted via `res`.
- **wire.txt**:
  - PrepareHardware (35 + 1 B20 + 2 P3: `pipes-int-out-first` takes the interrupt IN pipe 1, and
    `fail-cont-reader-masked` returns the reader failure), D0Entry (41 + 2 P3) and D0Exit (24 + 2 B10: the OFF
    transfer failed, the port returns `STATUS_SUCCESS` and reports the C return value as `mode_switch_status`) run
    through `lifecycle::*`. Each asserts the status, `ctx_out`, the wire bytes and the normalized WDF call list
    (`fake::normalize_ops`: `ctl_xfer` setup/dir/mdlen and the USB target calls). The C driver's per-transfer
    `mem_create` and `obj_delete` are dropped from that list, because the port keeps one transfer buffer.
  - The two scenarios that fail that allocation (`d0entry-memcreate-fail`, `d0exit-memcreate-fail`, 15 records,
    KM-B4) are not replayed: the port has no allocation to fail (bucket `retired/c_transfer_allocation_B4`).
  - The 40 `driver_entry` and 39 `device_add` steps are WDF configuration of the driver crate, which no host test
    runs. For these the test only asserts the injected framework status and the initial context. (The queue
    constants the test used to compare, `DEFAULT_QUEUE` and `INPUT_QUEUE`, were never read by the driver and are
    gone.)
  - The 7 cleanup steps assert "no WDF call, no context change".
  - The 37 `harness_*` / `note` lines are directives for the fake and are consumed (buckets `harness_directive`,
    `harness_note`).
  - `ctx_out.iface` and `inputq` are glue-side handles, tracked by the fake. `ptpinputon` is always 0 (the field is
    dropped).
- **feature.txt**:
  - Each record runs through the dispatchers on the model, a SET through both queues (`tests/usb/dispatch.rs`).
    `ops` is compared without C's leading `get_params`, for the same reason.
  - A successful GET is compared with Information = the report's length (KM-B13); C completed it with 0.
  - The input gates are compared with the P3 rule: a successful SET 0x06 with byte 1 sets `touch` from bit 0 and
    `button` from bit 1 (C never changed them).
  - Each `ub_oob_read` record is asserted with its P2 result (`0xc00000bb`, no transfer). It is also replayed with
    `reportBufferLen` = 2; that replay must match the C record exactly, which shows the only difference is the
    out-of-report byte.
  - The `c_pool_overrun_B3` records are asserted as written. The harness allocation already is the P2 model:
    4 zeroed bytes.

## Open questions for the glue (stage 2)

These were all resolved in stage 2; see "Driver (stage 2)" below. The reader order and the DeviceAdd sequence are
as listed, `GET_DEVICE_ATTRIBUTES` reads `usb_device_ids()`, the concurrency is preserved, and the masked reader
status is traced in `UsbIo::configure_continuous_reader`.

- The reader completion is `reader::interrupt_packet`: the packet is validated first (a bad-length packet must
  leave the pended request queued), and then, under the pipeline lock, the mode is checked again before
  `WdfIoQueueRetrieveNextRequest`, the report, the output memory and the copy
  (`amtptp_core::io::pipeline::deliver_to_parked_read`). A mode switch that gets in between drops the frame and
  leaves the request queued; before, the request was taken first and then failed with `STATUS_UNSUCCESSFUL`.
- The core cannot express the DeviceAdd sequence (WDF owns `DeviceInit` and the context memory). The glue must
  follow the crate docs: `WdfFdoInitSetFilter`, PnP callbacks (prepare, D0Entry, D0Exit only), `WdfDeviceCreate`,
  `ptr.write(DeviceState::new())` plus `on_device_create()`, default queue, then InputQueue,
  returning the first failure.
- `GET_DEVICE_ATTRIBUTES` before PrepareHardware must report VID/PID 0 (fixture `attr-before-prepare`). The glue
  must read `DeviceState::usb_device_ids()` (zero-initialized), not an `Option` that fails.
- SET_FEATURE input mode 3 and D0Entry/D0Exit run `set_wellspring_mode` inside `ControlTransfer::serialized`, which
  the glue implements with a `WDFWAITLOCK` (`DeviceContext::mode_switch_lock`, not in C). The check of the mode flag
  and the transfer pair are one step, so two switches never interleave. D0Exit stops the interrupt pipe before it
  takes the lock.

## Driver (stage 2): `drivers/usb`

The KMDF glue makes the WDF calls and leaves the hardware-independent decisions to the core.

| Module | C function | Rust |
|---|---|---|
| `lib.rs` | `DriverEntry`, `AmtPtpDeviceUsbKmEvtDriverContextCleanup` | `driver_entry` (`INIT`), `evt_driver_context_cleanup` (`PAGE`) |
| `device.rs` | `AmtPtpDeviceUsbKmEvtDeviceAdd`, `AmtPtpDeviceUsbKmCreateDevice` | `evt_device_add`, `create_device` (both `PAGE`) |
| `device.rs` | `AmtPtpDeviceUsbKmEvtDevicePrepareHardware` | `evt_device_prepare_hardware` (`PAGE`) → `lifecycle::prepare_hardware` |
| `device.rs` | `AmtPtpEvtDeviceD0Entry`, `AmtPtpEvtDeviceD0Exit` | `evt_device_d0_entry`, `evt_device_d0_exit` (non-paged) → `lifecycle::d0_entry` / `d0_exit` |
| `usb.rs` | `SelectInterruptInterface`, `AmtPtpConfigContReaderForInterruptEndPoint`, `AmtPtpSetWellspringMode` (WDF calls) | `UsbIo` (`UsbHardware` + `ControlTransfer`), the 4-byte buffer under `DeviceContext::mode_switch_lock` |
| `queue.rs` | `AmtPtpDeviceUsbKmQueueInitialize` | `queue_initialize` (`PAGE`): the default queue, `InputQueue` and the passive-level queue |
| `queue.rs` | `AmtPtpDeviceUsbKmEvtIoDeviceControl` + `AmtPtpGetHidDescriptor`, `AmtPtpGetDeviceAttribs`, `AmtPtpGetReportDescriptor`, `AmtPtpDispatchReadReportRequests`, `AmtPtpReportFeatures`, `AmtPtpSetFeatures` | `evt_io_internal_device_control` → `dispatch::dispatch_internal_ioctl`; `evt_io_passive_device_control` → `dispatch::dispatch_passive_ioctl` (GET_STRING, SET_FEATURE). The descriptor, attribute and feature steps are the shared handlers of `amtptp_core::io::requests` (C01) |
| `requests.rs` | the WDF calls of those handlers | `RequestOutput`, `HidRequests` and `dispatch::UsbRequests` for `ReaderCalls` over `wdf_support::requests::Requests`, and the traces |
| `queue.rs` | `AmtPtpDeviceUsbKmEvtIoStop` | `evt_io_stop` (registered, trace only) |
| `interrupt.rs` | `AmtPtpEvtUsbInterruptPipeReadComplete`, `AmtPtpEvtUsbInterruptReadersFailed` | `evt_usb_interrupt_pipe_read_complete` → `reader::interrupt_packet` over `ReaderCalls` (the framework calls), `evt_usb_interrupt_readers_failed` |
| `context.rs` | `DEVICE_CONTEXT` / `DeviceGetContext` | `DeviceContext` (WDF context name `"DEVICE_CONTEXT"`) / `DeviceContext::of` |
| `trace.rs` | WPP (`Trace.h`), `DbgDevicePowerString` | TraceLogging provider `AmtPtpDeviceUsbKmTraceProvider` {b409cf52-f41a-4193-98c2-bad95204203b}, keywords = the WPP flag bits, `power_state_name` |

### WDF call fidelity

- **Completion.** The handlers call `WdfRequestSetInformation` only on the paths that set a non-zero Information:
  9, 511 and 32 bytes for the descriptors and the attributes and 50 for a READ_REPORT, where the C calls it, and
  the report's or the string's length for a GET_FEATURE (KM-B13) or a GET_STRING (KM-X13). The dispatcher then
  calls `WdfRequestComplete(status)`. Every other path keeps the Information the IRP arrived with, as in C. The driver does
  not use `WdfRequestCompleteWithInformation(status, 0)`, which would overwrite that value.
- **Framework copies.** The descriptors and the READ_REPORT go through `WdfRequestRetrieveOutputMemory` and
  `WdfMemoryCopyFromBuffer`, so the copy status is the framework's own. The attributes go through
  `WdfRequestRetrieveOutputBuffer(Request, 32, ..)`. For the READ_REPORT the read pipeline decides the precedence
  (`amtptp_core::io::pipeline::deliver_to_parked_read`); for the descriptors the shared handler
  `amtptp_core::io::requests::copy_descriptor` retrieves the memory, copies and sets the Information
  (`wdf_support::requests::Requests` makes the calls).
- **Wellspring transfers.** The setup packet handed to WDF is the one the C builds
  (`WDF_USB_CONTROL_SETUP_PACKET_INIT` plus `Type = Class`). It is the core's `UsbSetupPacket::to_bytes` with
  wLength left 0 (fixture `setup_raw`), placed in `WDF_USB_CONTROL_SETUP_PACKET.Generic.Bytes`.
  - It is sent with `WdfUsbTargetDeviceSendControlTransferSynchronously(UsbDevice, WDF_NO_HANDLE, NULL, ..)` over
    a 4-byte buffer memory descriptor.
  - The framework derives wLength from that descriptor: the fixture `setup` gives wLength 4 on the wire. Whichever
    layer fills wLength in, the result is the C's.
- **Pipe handles.** The `WDFUSBPIPE` handles are the ones `WdfUsbInterfaceGetConfiguredPipe` returned during the
  selection, with no extra lookups. The core hook `UsbHardware::interrupt_pipe_selected` stores the handle exactly
  where the C assigns `InterruptPipe` and resets it at every reselection (B20). `WdfUsbTargetPipeGetIoTarget` is a
  `FORCEINLINE` cast in `wdfusb.h`, and is reproduced as one (`usb::pipe_io_target`).
- **Reader.** `KeQueryPerformanceCounter(NULL)` is called before the length gate rather than after the dequeue,
  and its return value (the counter) feeds the ScanTime clock (B1, fixed in PR #7). The frequency is read once
  per D0Entry.
  `WdfMemoryGetBuffer` is called before the gate. Its size bounds the packet slice, so a `NumBytesTransferred`
  beyond the buffer is dropped as malformed; that is impossible, because N ≤ TransferLength.
- **Code placement** mirrors `#pragma alloc_text`: `DriverEntry` in `INIT`, and device add, driver cleanup, queue
  init and PrepareHardware in `PAGE`. This was checked in the release map file. D0Entry, D0Exit, the dispatcher,
  EvtIoStop and both reader callbacks are in `.text`.

### Driver-side decisions

| ID | Decision | What the driver does |
|---|---|---|
| KM-B12 | FIXED (P2) | `WdfPdoInitAllowForwardingRequestToParent` is not called. `evt_device_add` calls only `WdfFdoInitSetFilter` and then CreateDevice. |
| KM-B16 / KM-B24 | FIXED (P2) / PRESERVED | `wdf_support::requests::Requests` (`HidRequests` for `ReaderCalls`, `requests.rs`) reads the packet at `Irp->UserBuffer` (`wdf_support::hid::XferPacket::read`) only after the core's 16-byte check, and NULL becomes `None`. No slice of `(reportBuffer, reportBufferLen)` is built: a SET copies its first `min(reportBufferLen, 2)` bytes (`XferPacket::set_packet`), and a GET's reply is written to the start of `reportBuffer` inside `reportBufferLen` (`XferPacket::write_report`, `HidRequests::write_feature_report`). hidclass is trusted for the length. |
| KM-B27 / KM-B3 / KM-B4 | FIXED (P2) | No `WdfMemoryCreate` per transfer: `UsbIo::serialized` lends the 4-byte buffer that lives under the mode-switch lock in the (non-paged) device context. |
| KM-B9 | FIXED (P3) | `UsbIo::configure_continuous_reader` traces a failed `WdfUsbTargetPipeConfigContinuousReader` (`WdfUsbTargetPipeConfigContinuousReaderFailed`) and returns the status; the core returns it from PrepareHardware. |
| KM-B6 / KM-B7 | FIXED (P2) | The reader completes a dequeued READ_REPORT on every path: the retrieval status or the `WdfMemoryCopyFromBuffer` status. Each failure is traced. The `Request` guard's drop fallback (`STATUS_UNSUCCESSFUL`) is unreachable. |
| KM-X5 | FIXED (P2) | `UsbIo::control_transfer` returns `STATUS_INVALID_DEVICE_STATE` when no `WDFUSBDEVICE` exists yet. `wdf_support::requests::Requests::retrieve_output_memory` maps a (framework-impossible) success with a NULL WDFMEMORY to `STATUS_INVALID_DEVICE_STATE`, so a descriptor request is never completed as success without data, and a (framework-impossible) success of `WdfRequestRetrieveOutputBuffer` with a NULL buffer fails GET_DEVICE_ATTRIBUTES with `STATUS_INVALID_DEVICE_REQUEST`, the rule of the three drivers' shared handler. (Until C01 the glue passed the core an empty slice there, which gave `STATUS_BUFFER_TOO_SMALL`.) That only happens for a SET_FEATURE input mode 3 before the first PrepareHardware, which hidclass never sends. The C would send on a NULL handle, a bugcheck. The other unreachable NULLs are guarded the same way: a missing context, a missing InputQueue in the dispatcher (`STATUS_INVALID_DEVICE_STATE`) or in the reader (packet dropped), and a missing pipe handle (start fails with `STATUS_INVALID_DEVICE_STATE`, stop is skipped). |
| KM-X6 | FIXED (P2) | The WDF handles in the context (`UsbDevice`, `InterruptPipe`, `UsbInterface`, `InputQueue`) are `AtomicPtr` (Relaxed), like the core state (X1). The context is written once with `ptr.write` right after `WdfDeviceCreate`, and only shared references exist after that. |
| KM-X7 | FIXED (P2) | NULL IRP for a feature request (defensive, unreachable). C dereferences `WdfRequestWdmGetIrp(Request)->UserBuffer` without a check (Hid.c:319, Hid.c:455). `wdf_support::hid::XferPacket::read` fails when the request has no IRP, so `HidRequests::get_feature_packet` and `set_feature_packet` yield `None` and GET/SET_FEATURE complete with `STATUS_INVALID_DEVICE_REQUEST` after the same 16-byte length check, exactly like a NULL `UserBuffer`. A request presented through `EvtIoInternalDeviceControl` always has an IRP, so this cannot happen in practice. |
| KM-X8 | NEW (not in C) | The reader watchdog (`lifecycle::reader_watchdog`, `READER_WATCHDOG_DUE_TIME`). When `EvtUsbTargetPipeReadersFailed` restarts the reader (`ReaderFailureAction::Restart`), `lifecycle::on_readers_failed` also starts a 2 s timer (`ReaderIo::start_reader_watchdog`), and `D0Exit` stops it right after the pipe, before the switch to mouse mode. If no valid packet has arrived by then, the timer calls `WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)`. (Earlier the glue started and stopped the timer, and `D0Exit` stopped it last, after the switch to mouse mode. On a trackpad that stopped answering, that switch waits up to the 5 s synchronous I/O timeout per transfer, so the timer could fail the device during its power-down.) On hardware (2026-11-30), a Magic Trackpad 2 failed a read with `USBD_STATUS_XACT_ERROR` while it switched from Bluetooth to the cable, and stayed present. After the pipe reset and reader restart it sent nothing, and only a restart of its device node brought input back; without that, the cursor stayed dead until the cable was replugged. An unplugged cable fails a read with the same statuses up to 0.56 s before `D0Exit`, which is why the decision waits. An idle trackpad also sends nothing, so it is then restarted needlessly; this happens only after a failure. Traces: `ReaderWatchdogStarted`, `ReaderWatchdogPassed`, `ReaderStallRestart`. |
| KM-X9 | NEW (not in C) | The mode-retry timer (`reader::mode_retry_timer`, `mode::MODE_RETRY_DUE_TIME`, 1 s). A switch to raw frames that fails in `D0Entry` (KM-B11) or in a mode recovery starts it, and `D0Exit` stops it after flushing the recovery work item. While the switch is still owed (`ModeState::owes_raw_switch`: in D0, raw requested, last switch not to raw), it queues a mode recovery, from the same budget as a mouse packet (KM-X11). A valid frame ends it: the reader records an unknown mode as raw (`DeviceState::note_raw_frame`), so the switch is no longer owed. (Without that, a trackpad that sends frames while every transfer fails would get the budget back with each frame and be switched off and on again every second.) Without it only a mouse packet started a recovery, and a trackpad that is not touched sends none. A failed `D0Entry` switch was seen on hardware right after plugging the cable in (2026-11-30, GET `STATUS_UNSUCCESSFUL`); recovery from it through this timer has not been observed. Traces: `ModeRetryTimerStarted`, `ModeRetryTimer`, `ModeRecovery`; `EvtDeviceD0EntryDone` has `ModeRetryOwed`. The wire replay buckets the two C records with a failed `D0Entry` switch as `port_only/d0_entry_mode_retry_X9`: the C calls, then `timer_start:mode_retry`. |
| KM-X10 | NEW (not in C) | The mode is one word (`mode::ModeState`, written only under the mode lock, read at any IRQL): whether the device is in D0, whether raw frames are requested, and the mode last applied, which is `Unknown` after a failed switch (PR #26). Out of D0, SET_FEATURE 0x04 only records the request and succeeds: `PassiveQueue` is not power-managed, so C sent control transfers to a trackpad in Dx. `D0Entry` still requests raw frames, as C did. A failed switch is sent again by the next request; C kept the old flag after a failed transfer and answered the next request without one. While the mode is unknown and raw frames are requested, frames are delivered and the first one records the mode as raw; a mouse packet starts a recovery. The mode word is changed by compare-and-swap only, because that one change comes from the reader completion without the mode lock. `D0Entry` that fails to start the reader leaves D0 itself, because no `D0Exit` follows a failed `D0Entry`. |
| KM-X11 | NEW (not in C) | The mode-recovery budget (`mode::MAX_MODE_RECOVERIES`, 5; `DeviceState::claim_mode_recovery`). Every recovery claimed by a mouse packet or by the mode-retry timer spends one; a valid frame and `D0Entry` give the budget back. A valid frame also ends the timer's retries (KM-X9), so the budget bounds the timer path as well, and the mouse-packet path between two frames. The claim past the budget calls `WdfDeviceSetFailed(WdfDeviceFailedAttemptRestart)` once (the claim stays taken until `D0Entry`); the framework stops restarting a device whose restarts keep failing within a short time. C switched the trackpad off and on again for every mouse packet, without end on a trackpad that does not keep mode 3 (4 control transfers each time). Traces: `ModeRecoveryQueued`, `ModeRecoveryEscalated`. |
| KM-X12 | NEW (not in C) | PR #47: on the Magic Trackpad 2 (`Type5`, 0x0265) the button is bit 0 of the button byte (`wellspring::input::mt2_button_pressed`), as on Bluetooth and in Linux hid-magicmouse. The Wellspring formats (`Type2`-`Type4`) keep any non-zero byte, as C and Linux bcm5974 do. C's `UsbKm` table had no MT2 row; the descriptor declares bit 0 as Button 1. |
| KM-X13 | NEW (not in C) | `IOCTL_HID_GET_STRING` (PR #16; since C01 `dispatch::dispatch_passive_ioctl` in the crate). C completed it with `STATUS_NOT_SUPPORTED`. The port forwards it to `PassiveQueue` and answers the manufacturer, product and serial-number string IDs (the low 16 bits of `Type3InputBuffer`) with the USB string that the device descriptor's `iManufacturer`, `iProduct` or `iSerialNumber` names, in the language of the high 16 bits (`WdfUsbTargetDeviceQueryString`, with `SYNC_IO_TIMEOUT`). The string is NUL-terminated (`hid::terminated_usb_string`), and Information is its byte length. Another ID, or an index of 0, gives `STATUS_NOT_SUPPORTED`; no USB device yet gives `STATUS_INVALID_DEVICE_STATE`. The steps are the crate's, in this order: the USB device, the ID and the index (`hid::usb_string_descriptor`, with `amtptp_usb_bt::hid_string`, which the Bluetooth filter shares, HF-X4), the query, the reply (`usb_string_reply`), then the output memory and the copy, last (`amtptp_core::io::requests::copy_descriptor`); the glue makes the two `WdfUsbTargetDevice*` calls (`dispatch::UsbRequests`). Unlike the other requests, a failed GET_STRING is not traced (`InternalIoctlFailed`), as before C01. `IOCTL_HID_GET_INDEXED_STRING` still gives `STATUS_NOT_SUPPORTED`. The ioctl replay checks only the routing of C's GET_STRING records (`route/string`); `tests/usb/dispatch.rs` runs the steps on the recording model. |
| EvtIoStop | PRESERVED | Registered on the default queue (the fixtures check that the callback exists). It only traces: no `WdfRequestStopAcknowledge`, no completion. |
| Device interface | REMOVED (PR #16) | C called `WdfDeviceCreateDeviceInterface(device, {4aa332cc-5777-4afd-aa4e-95387330612a}, NULL)` after the context init, before the queues. Nothing opened the interface, and the port registers none. |

### Preserved risks (documented, not changed)

- **SET_FEATURE's synchronous USB transfers: no longer a risk.** C sent them from
  `EvtIoInternalDeviceControl` on the default queue, which has no execution-level constraint, and relied on
  hidclass sending SET_FEATURE at PASSIVE_LEVEL. Above it, a synchronous send is expected to bugcheck at
  DISPATCH_LEVEL when KMDF verifier is off (`FxIoTarget::SubmitSync`); C failed even earlier there, in its
  PagedPool `WdfMemoryCreate`. The port forwards SET_FEATURE and GET_STRING to `PassiveQueue`
  (`WdfExecutionLevelPassive`, `queue::evt_io_passive_device_control`), so their transfers always run at
  PASSIVE_LEVEL. `PassiveQueue` is not power-managed; out of D0 a SET_FEATURE 0x04 only records the
  request (KM-X10).
- **Control transfers have a timeout.** `UsbIo::control_transfer` sends with `wdf_support::init::SYNC_IO_TIMEOUT` (5 s, the USB 2.0 bound for
  a control request with a data stage; C: no options). A trackpad that never answers fails the switch instead of
  blocking D0Entry, D0Exit or the SET_FEATURE dispatch forever.
- **Imports.** `KeQueryPerformanceCounter` is imported from `HAL.dll`. In WDK 10.0.28000 only `hal.lib` exports
  it (`ntoskrnl.lib` does not), so a WDK-built C driver imports it from `HAL.dll` as well.

### Core API added for the glue

- `dispatch::dispatch_internal_ioctl` / `dispatch::dispatch_passive_ioctl` (C01): the two queues'
  `EvtIoInternalDeviceControl`, over `reader::ReaderIo`, `dispatch::UsbRequests` and the shared
  `amtptp_core::io::requests::HidRequests`. They complete or hand on every request and return what they did
  (`Dispatched`, `PassiveDispatched`), which the glue traces: `InternalIoctlFailed` with the handler's name for a
  failed descriptor, attribute or feature request, `UnsupportedInternalIoctl` for another code. The traces now
  follow the completion; before C01 they preceded it. `GET_FEATURE` takes the callback's `OutputBufferLength` and
  `SET_FEATURE` its `InputBufferLength`, where C read them with `WdfRequestGetParameters`.
- `lifecycle::UsbHardware::interrupt_pipe_selected(Option<u8>)`: a default no-op hook, called with `None` at the
  start of every selection and with `Some(index)` where the C assigns `InterruptPipe`. It is pinned by a unit test.
