# AmtPtpHidFilter: Rust port record

This file records the port of `src/AmtPtpHidFilter` (KMDF lower filter, Bluetooth Magic Trackpad 2) to Rust:

* `crates/amtptp-usb-bt/src/bluetooth/io`: the callbacks without the framework: what each one decides, and the order of its framework calls.
* `crates/amtptp-usb-bt/src/bluetooth`: Bluetooth read classification and HID entry points.
* `crates/amtptp-usb-bt/src/bluetooth/state.rs`: device state, power transitions and read recovery.
* `crates/amtptp-usb-bt/src/bluetooth/magic_trackpad.rs`: Magic Trackpad 2 transport layouts and packet decoding.
* `drivers/bt-hid-filter`: the KMDF 1.31 glue.

The C driver read the trackpad through a patch of HIDCLASS's dispatch table (the detour). The port
replaced it (2026-11-27) with a *data source*: a vendor collection that the new lower filter
`AmtPtpBthFilter` declares below `HidBth` ([bthfilter.md](bthfilter.md)), and that this filter reads
like any HID client. See [The data source](#the-data-source-replaces-the-hidclass-detour); the
records below that mention the detour describe the C behaviour and the earlier port.

Bug IDs are those of the porting spec ([`specs/hidfilter.md`](specs/hidfilter.md), Appendix C). They are written `HF-Bn` here and in the code. The policy follows the [behavior policy](README.md#behavior-policy):

* **P1/P3 PRESERVED**: observable behaviour and logic bugs are kept, as a "preserved known issue".
* **P2 FIXED**: undefined behaviour, memory-unsafety, leaks and hangs are fixed.

## How the core is used

* The crate owns the call **sequences**: dispatcher, read pipeline, PnP/power callbacks, mode switch, the data source's open and close, and AddDevice (`amtptp_usb_bt::bluetooth::io`). The lower reads go through the read pipeline shared with the SPI and USB drivers (`amtptp_core::io::pipeline`).
* Their framework calls are trait methods, one WDF or kernel call each: `FilterIo`, `UpperRequests` and `DeviceAdd` (`bluetooth::io`), the pipeline's `UpperReads`, `LowerReads`, `LockedIo` and `LockedReads`, and `RequestOutput` and `HidRequests` of the descriptor, attribute and feature handlers the three drivers share (`amtptp_core::io::requests`, C01; the glue makes their calls through `wdf_support::requests::Requests` and adds its traces). The glue implements them with `Filter` (`io.rs`, `io/upper.rs`) and `AddDevice` (`device.rs`); the calls allowed under the pipeline lock are `wdf_support::pipeline::LockedQueue`, which has none that sends, cancels or completes a request. (The detour's calls went with the detour.)
* The host tests implement the same traits with the recording framework model (`crates/amtptp-core/tests/support/framework.rs`, extended in `tests/bluetooth/model.rs`), so they run the driver's own callbacks. The model panics when a rule of the framework is broken (a request completed twice or while parked, a read deleted while pending, a cancel without a reference). The replays compare the model's calls, in order, with the C `ev` strings, translated for three deliberate differences (`tests/bluetooth/common/calls.rs`): the mode switch is one `SET_FEATURE` to the data source, a lower read is a read of it, and the calls only the port makes are left out.
* The glue turns each WDF callback into one call of the crate.
* The device state shared by the callbacks is `DeviceState`, which holds atomics with relaxed ordering.

The driver has **no device table** and sends **no USB or SPI bytes**. Its only lower requests go to the data source (`Col03`, opened as a remote I/O target):

* `IRP_MJ_READ` of one padded report (140 bytes) into a 1024-byte lookaside buffer;
* the mode switch as the class `IOCTL_HID_SET_FEATURE`, input = the report `F1 02 01` (the C driver sent the minidriver IOCTL with a 32-byte `HID_XFER_PACKET` to the PDO);
* `IOCTL_HID_GET_MANUFACTURER_STRING`, `…_PRODUCT_STRING` and `…_SERIALNUMBER_STRING` once when the source opens, to answer `IOCTL_HID_GET_STRING` (HF-X4).

C also sent `IOCTL_HID_GET_DEVICE_ATTRIBUTES` to the PDO for VID, PID and version; the port's identity is static (Bluetooth `004C:0265`).

## The data source (replaces the HIDCLASS detour)

The C driver patched `HidBth`'s `IRP_MJ_INTERNAL_DEVICE_CONTROL` slot with the routine HIDCLASS had saved, so that minidriver IOCTLs sent to the `Col01` PDO reached `HidBth`. That made it a second reader of `HidBth` beside the trackpad's own HIDCLASS, which lost about 3% of the reports (see [Competing reader](#competing-reader-on-bluetooth-fixed-by-the-data-source)). The patch was global (every Bluetooth HID device) and relied on undocumented HIDCLASS structures.

The port reads the trackpad as an ordinary HID client instead:

* `AmtPtpBthFilter` (below `HidBth`) appends a vendor collection with input `0x31` and feature `0xF1` to the SDP descriptor and pads each `0x31` report to its declared length (140 bytes, the real length in the last byte); a mouse report becomes a *mode-lost marker*. HIDCLASS then exposes the collection as `Col03`, a sibling of `Col01`. Details in [bthfilter.md](bthfilter.md); the format is `amtptp_usb_bt::bluetooth::bth`.
* `source.rs` (glue) registers for `GUID_DEVINTERFACE_HID` arrivals in `SelfManagedIoInit`. The notification queues each matching `Col03` link, and a work item runs the core's `open_source`, which opens the queued links in order (read/write, shared; never from the notification callback) until one has this collection's parent device node, reads its strings, publishes the target and configures the device (HF-X3). The removal callbacks are one core call each: query-remove (`source_query_remove`) closes the target so the Bluetooth device can be disabled or updated; a cancelled removal (`source_remove_canceled`) reopens it and leaves the mode switch to the recovery work item (HF-X1); a completed one (`source_remove_complete`) closes it. Both hold the source `QueryRemoved` until the target is closed or reopened, so no run of the work item opens it meanwhile (after a query-remove WDF would let it, and the removal's close would close it under the run). `SelfManagedIoCleanup` stops the search, unregisters, closes an open source (`close_source`) and waits for the timers and work items. The target object, the work item and the retry timer are created in `AddDevice` (parent = the device); the driver never deletes the target: each arrival reopens it by name, and the framework deletes it with the device. The timer and the work item send to it while the power word says the source is open, without a lock, so one that loaded the word just before a removal sends to a closed target (the request fails) rather than to a deleted one (bugcheck). A format that fails because the source closed meanwhile drops the read instead of calling `WdfDeviceSetFailed`.
* The core: `SelfManagedIoInit` configures only if the source is already open; `open_source` configures the device like the recovery timer (mode switch, a flush of the source's queue, then the backlog of reads); a query-remove, a removal or the cleanup unconfigures it in a new epoch, stops the timer and cancels the reads in flight (their completions are stale). `SelfManagedIoRestart` before the source opened does nothing. The source's phase (`Closed`, `Opening`, `Open`, `QueryRemoved`) is two bits of the power word (`PowerState`, HF-X1, R7); it replaces C's `IsHidIoDetourCompleted` and `HidIoTarget != NULL`, and the driver keeps no other state about the source. Every phase change is one compare-exchange, and every open or close of the target follows one that passed: only the run that moved the source to `Opening` opens it, and an opening ended by a removal is neither published nor closed by its run. The opening carries a 3-bit generation, apart from the epoch, so a `D0Exit` does not end it and a run whose opening a removal ended cannot finish the next run's.
* The completion undoes the padding before it classifies the read (`io::lower_read_completed`): a multitouch report keeps its bytes and gets its real length; a marker counts as a one-byte report of the original ID, which is another report (the work item sends the mode switch again, HF-B8).

## Decisions per spec bug

| ID | Decision | What the Rust code does |
|---|---|---|
| HF-B1 | FIXED (PR #7) | GET_FEATURE 0x08 writes all 257 bytes, the report ID and the 256-byte certification blob (`amtptp_core::hid::feature::get_feature`). C wrote only `08 FC` (comma-operator bug). Information is 257 (HF-B21). |
| HF-B2 | FIXED (Step 2) | The MT2 decoder sign-extends Y before inversion. X bits do not affect Y. |
| HF-B3 | PRESERVED (P1) | Confidence = `(TouchMinor << 1) < 345` (TouchMinor tested twice), i.e. byte 5 <= 172. |
| HF-B4 | FIXED (P2 / Step 2) | The 50-byte report is built zero-initialised (`PtpReport::EMPTY`). `ContactTracker` tracks MT2 hardware contact IDs (`0..=15`), deduplicates within a frame, latches `Confidence = 0` palms, and synthesises 1-frame `TipSwitch = 0` liftoff reports. The clean report descriptor is `511` bytes (`GLOBAL_RESET` after all five fingers and `Scan Time`, `Input Mode` logical maximum `3`). |
| HF-B5 | FIXED (Step 2) | Report coordinates stay within the descriptor limits of 7612 on X and 5065 on Y. |
| HF-B6 | FIXED (PR #7) | `amtptp_core::io::scan_time::ScanClock` reports the time since the first report of the session in 100 µs units: the first report is 0 and the 16-bit value wraps every 6.5536 s. Every successful configuration (data source opened, Init/Restart, recovery timer) caches the frequency (`Filter::query_performance_frequency`) and starts a new session. The completion samples `Filter::query_performance_counter`, the return value of `KeQueryPerformanceCounter(NULL)`. |
| HF-B7 | FIXED (P3) | The completion status is read (`WdfRequestGetStatus`). A failed read is `LowerReadClass::Failed`: the work item re-issues it at once, as C did, until `config::MAX_IMMEDIATE_READ_RETRIES` (8) reads have failed in a row; after that the 3 s recovery timer, while the device is in D0. Any other completion resets the count. C took a failed read with `Information == 0` as an empty read with no limit, so a lower driver that failed every read (Bluetooth link down) made a zero-delay loop. The first version of this fix sent every failed read to the timer. On hardware, with the detour, HidBth failed a read with `STATUS_DEVICE_DATA_ERROR` now and then during normal use (see "Competing reader on Bluetooth" below). Two such failures in a row left no read in flight and froze input for 3 s. With the data source, no read failed in the hardware measurement. |
| HF-B8 | FIXED (P3) | Byte 0 must be the multitouch report ID 0x31 (`bth::MULTITOUCH_REPORT_ID`, as in Linux hid-magicmouse and every C edge packet). Another report is `LowerReadClass::OtherReport`: it is dropped, and the work item sends the mode switch again (if the device is configured, in D0 and its source is open) and issues the next read. C parsed it as fingers when its length was `hdr + 9n`, and otherwise stalled input for 3 s as malformed. The mode switch is new: when the trackpad's power switch restarts it while the HID device stays (no PnP events), it comes back in mouse mode (hardware: 8-byte reports with ID 0x02), and C never switched it back, so the cursor stayed dead until the device was re-added. Once on hardware, a 4-byte packet starting with 0x8C also triggered the switch; it was probably the tail of a report split by the competing reader below. The extra switch is harmless (SUCCESS, 23 ms). A switch that succeeds answers the reports that asked for one while it was sent: on hardware the four markers of a reconnect arrive during the first switch, and the request they left sent a second one (now one switch). A switch that configures the device first flushes the source's queue (`IOCTL_HID_FLUSH_QUEUE`): no lower read is pending while the device is not configured, so HIDCLASS queues up to 32 reports for the source's handle (stale frames, or markers if the trackpad came back in mouse mode), and the first reads returned them at once, each marker asking for another switch. |
| HF-B9 | FIXED (P2) | Retrieve-output or copy failure: the upper request is **completed** with that failure status, and the device is not failed. C called `WdfDeviceSetFailed(AttemptRestart)` and leaked the request. The contacts the host last saw are kept, so the next read still gets the liftoff. |
| HF-B10 | FIXED (P2, glue) | The completion routine (`wdf_support::pipeline`) reads `RequestMemory` from the request context before it calls the crate's `lower_read_completed`, which then deletes the request, then the memory. |
| HF-B11 | CHANGED (data source) | C: a restart before the detour returned `STATUS_INVALID_STATE_TRANSITION`, but still stamped `LastReportTime` and set `DeviceConfigured` (preserved until the detour was removed). Now a restart before the source opened returns SUCCESS and does nothing; `open_source` configures the device. |
| HF-B12 | PRESERVED (P3) for Init/Restart, FIXED (P3) for the timer | A failed mode switch in Init or Restart returns SUCCESS and arms the 2 s timer (300 ms from a timeout on, HF-B27). The timer no longer issues a lower read after a failed switch; it retries while the device is in D0. |
| HF-B13 | FIXED (P3) | The mode switch returns `WdfRequestGetStatus` after every synchronous send, so a lower failure behind a TRUE send is a failure. Seen on hardware (Bluetooth): the synchronous send returned TRUE for switches that completed with `STATUS_CANCELLED`, `STATUS_DEVICE_BUSY` and `STATUS_DEVICE_NOT_CONNECTED`. |
| HF-B14 | FIXED (P3) | D0Exit leaves D0 and advances an epoch (`PowerState`, HF-X1), so a later timer or work item does nothing and a running mode switch cannot mark the device configured. It also stops the recovery timer (`Wait = FALSE`) and cancels the lower reads in flight: every lower read is registered in a `amtptp_core::io::read_tracker::ReadTracker` (behind a `WDFSPINLOCK` in the glue) before it is sent, D0Exit suspends the tracker (new epoch) and cancels what it hands out, and a read of an earlier epoch is dropped when it completes (`ReadCompletion::Stale`) instead of serving an upper read parked after the resume. A registration after D0Exit is refused. |
| HF-B15 | FIXED (P2 leak, glue) | The lookaside list is parented to the device (`wdf_support::device::create_lookaside` with the device); C parents it to the driver. |
| HF-B16 | FIXED (P2) | The timer and the work item use `AutomaticSerialization = FALSE` (`wdf_support::device::create_one_shot_timer` and `config::RECOVERY_WORK_ITEM_AUTOMATIC_SERIALIZATION`), which has the same effect under sync scope None. AddDevice returns the creation failure of the lookaside list, timer or work item immediately (and of the data source's target, work item and retry timer, which it also creates). C continues and would later use a NULL handle. |
| HF-B17 | FIXED (P2) | A NULL WDM device object makes AddDevice return `STATUS_UNSUCCESSFUL`. C returns SUCCESS with a half-built device. |
| HF-B18 | MOOT (static layout) | C divided by zero when `InputFingerSize` was 0 (Apple VID with a PID other than 0x0265, read issued by the timer). The input layout is a constant since PR #28 (`magic_trackpad::HEADER_LEN`, `FINGER_RECORD_LEN`). |
| HF-B19 | FIXED (dead field) | `QUEUE_CONTEXT.DeviceIoTarget` (always NULL) is dropped. |
| HF-B20 | FIXED (Step 2) | `PtpInputOn` (`SET_FEATURE` 0x04), `PtpReportTouch` (Surface Switch, bit 0) and `PtpReportButton` (Button Switch, bit 1) start on, are restored by PrepareHardware, and gate the input report (`amtptp_core::domain::ReportingState::effective`, shared with SPI and USB since PR #30). Clearing `PtpInputOn` or `PtpReportTouch` resets `ContactTracker`. |
| HF-B21 | FIXED (P3) GET, PRESERVED (P1) SET | A GET_FEATURE that succeeds sets `Information` to the report's length, 3 for 0x07 and 257 for 0x08 (the length of the report it wrote), as the HID minidriver contract asks. C never set it, and the port did not either until 2026-12-13: `DeviceIoControl(IOCTL_HID_GET_FEATURE)` on the touchpad collection returned the report with 0 bytes returned, and with the change 3 and 257 (2026.1213.85.1). SET_FEATURE and every failure still leave `Information` untouched. |
| HF-B22 | FIXED (Step 2) | The attributes response zeroes all 22 reserved bytes. |
| HF-B23 | PRESERVED for `reportBufferLen >= 2`; FIXED (P2/P3) below | SET_FEATURE still ignores `reportBufferLen` otherwise. If byte 1 lies outside the report buffer, 0x04 fails with `STATUS_INVALID_BUFFER_SIZE` and changes nothing (as on USB and SPI; until 2026-12 it read the byte as 0, mouse mode) and 0x06 changes nothing (P3). |
| HF-B24 | PRESERVED (P3) for successful reads | A successful zero-length completion still enqueues the work item, which re-reads at once. Failed reads are limited separately (HF-B7), so the loop needs a lower driver that keeps completing reads successfully with no data. |
| HF-B25 | FIXED (P2) | Without an open source `issue_lower_read` sends nothing, and GET_STRING completes with `STATUS_INVALID_DEVICE_STATE` until the source's strings are known. C used a NULL handle before the detour. |
| HF-B26 | REMOVED (data source) | C patched HIDCLASS's `MajorFunction[0x0F]` globally and never reverted it (the port kept it until 2026-11-27). The detour is gone: no undocumented structure is read and no driver object is written. |
| HF-B27 | FIXED (P3) | The synchronous mode switch is sent with a timeout (`wdf_support::init::SYNC_IO_TIMEOUT`, 5 s), and so are the string queries when the source opens. On a timeout the framework cancels the request and waits for it to complete, so the stack transfer buffer stays valid. (The attribute query it also bounded is gone.) A shorter timeout does not end a switch sooner: the stack below ignores the cancel, and with a 1 s timeout a switch the trackpad left unanswered still failed 5.0 s after it was sent (hardware, 2026-12-13). From a timed-out configuring switch on, the recovery timer retries after 300 ms instead of 2 s, for the timeout and the failures that follow it, 16 in all (`config::TIMED_OUT_RETRY_DUE_TIME`, `TIMED_OUT_RETRY_LIMIT`); the run ends with a configuration or a new epoch. A failure with no timeout before it (a refusal, `STATUS_DEVICE_BUSY`, a failed send) still waits 2 s. See "Sleep and resume on hardware". The Bluetooth lower filter now holds a switch until the interrupt channel opens, so after a resume whose page succeeds the switch is no longer left unanswered ([bthfilter.md](bthfilter.md#3-the-mode-switch-waits-for-the-interrupt-channel)). |
| HF-B28 | REMOVED (PR #16) | C registered the device interface `{FF969022-3111-4441-8F88-875440172C2E}` with no handler. Nothing opened it, and the port registers none. |
| HF-B29 | FIXED (P3) | `Information` is the packet length as is. A value above the 1024-byte buffer is `LowerReadClass::Oversize` and arms the 3 s timer like a malformed packet. C took the low 32 bits sign-extended, so some such values were small valid lengths and others huge ones. |
| HF-B30 | FIXED (P3) | C's PrepareHardware zeroed VID, PID and version, which only SelfManagedIoInit set, so after a PnP stop the mode switch failed with `STATUS_NOT_SUPPORTED` forever and the descriptor queries failed too. The port's identity is a constant (PR #28), so the restart sends the mode switch again. Successful configurations issue the lower reads parked upper reads are missing. |

### Other P2 items, without a spec bug ID

* **Data races.** The C context fields are read and written without locks. The port keeps them as relaxed atomics in `DeviceState`.
* **Signed overflow.** The INT subtractions (`x - X.min`) use `wrapping_*`. The ScanTime subtraction saturates (`ScanClock`, PR #7).
* **Unaligned access.** The unaligned `USHORT*` and `UINT*` finger loads became explicit little-endian decoding.
* **Out-of-bounds reads.** Finger and button bytes outside the buffer read as 0. That never happens with the 1024-byte buffer: every input record was replayed with the tail filled with 0x00 and again with 0xFF, with identical results.
* **Alignment.** The mode-switch packet buffer is `#[repr(C, align(8))]`. The C `UCHAR[32]` is not guaranteed to be 8-aligned.

### Changes after the port (refactoring audit, not in C)

| ID | What the Rust code does |
|---|---|
| HF-X1 | One power word (`bluetooth::PowerState`, PR #27): in D0, source open, configured, the mode-switch claim, the two requests for a switch, and an epoch that both `D0Exit` and the closing of the source advance. Before, the epoch advanced only on `D0Exit`, whether the source was open was a separate flag, and `SelfManagedIoInit`/`Restart` marked the device configured without a ticket; a mode switch of the recovery timer that outlived a query-remove (and its cancellation) could mark the device configured. Now the device becomes configured only through the ticket of the switch that configured it (`begin_mode_switch`, `finish_mode_switch`), and the run of failed reads (HF-B7) starts again with each epoch. Only one caller sends the mode switch at a time (a `WDFWORKITEM` can run its callback twice at once, `WdfWorkItemEnqueue`): `SelfManagedIoInit`/`Restart`, the recovery timer, the recovery work item and `open_source` claim it first. A caller that finds it taken leaves a request in the word, and the holder queues the recovery work item when it is done, which then configures the device or sends the switch again. `evt_remove_canceled` no longer sends the mode switch from the removal callback (it could wait 5 s there, against the rule of `source.rs`); `source_remove_canceled` leaves it to the work item. A lower read whose create, format or send fails no longer unconfigures or fails a device whose word changed meanwhile: it left D0, lost its source, or another failed read already unconfigured it (the read compares the word it started with). Shown on the recording model (`tests/bluetooth/power/switch.rs`, `src/bluetooth/state/power/tests.rs`). R7: the source's phase joined the word, replacing the glue's `SourceState`, its published `HidIoTarget` and the word's open bit; before, a surprise removal while the work item checked the target it opened was undone (the run published the closed target and the word said open), and a run whose opening a removal ended could take the next run's opening for its own (`tests/bluetooth/power/source.rs`). A switch that succeeds while nothing changed also clears a report's request for a switch that came while it was sent (HF-B8). One that fails leaves the request for the work item. A `D0Exit` or the closing of the source that overtakes a switch drops the requests made before it, as before; a request made after it stays for the work item. |
| HF-X2 | A lower read is registered only for a parked upper read that no read in flight serves, decided under the pipeline lock with the queue depth read under the same hold (`amtptp_core::io::pipeline::owed_reads`, PR #27). The dispatch path parks a read and then issues its lower read; the backlog (work item, timer, configuration) counted the parked reads outside the lock. A backlog that ran in between issued a second lower read for the same upper read; its report later found no parked read and was dropped. A refused read is deleted unsent (`ReadRefused::NotOwed`, from `amtptp_core::io::pipeline::admit_owed`, the rule the SPI driver shares). The C replays of `PtpFilterInputIssueTransportRequest` and of an input record without a parked read park one for the read they issue. Shown on the recording model (`tests/bluetooth/power/read.rs`). The SPI driver had the same race (SPI-X15). |
| HF-X3 | The data source's links wait in a queue of 4 (`bluetooth::io::source::SourceLinks`, PR #27), not in one slot. The work item (`bluetooth::io::open_source`) tries them in order until one has this collection's parent device node; a link that fails to open is tried again after 1 s, up to 5 times (`SOURCE_RETRY_DUE_TIME`, `MAX_SOURCE_RETRIES`), and so is the open source's link when the reopening after a cancelled removal fails. Before, the last notification overwrote the slot: with two Magic Trackpad 2 paired, the other trackpad's link could hide this one's; a link that arrived while another was being opened was not looked at again when that open failed; and a failed open or reopening left the source closed until the device restarted. The retry timer is a one-shot timer of the device, stopped (waiting) in `SelfManagedIoCleanup` after the links are stopped. Shown with a fake opener (`io/source/tests.rs`); two paired trackpads are not verified on hardware. Trace: `SourceRetryStarted`. |
| HF-X4 | `IOCTL_HID_GET_STRING` is answered from the strings read from the data source when it opened (not in C, which forwarded it through the detour): the manufacturer, product and serial-number string IDs (the low 16 bits of `Type3InputBuffer`; the language is ignored) get the string and one NUL in UTF-16LE, and `Information` is their length (`amtptp_usb_bt::hid_string`, shared with the USB driver, KM-X13). Until the source has been opened the request fails with `STATUS_INVALID_DEVICE_STATE` (HF-B25), then another ID with `STATUS_NOT_SUPPORTED`, as on USB (`STATUS_INVALID_PARAMETER` before 2026-12-13). The strings end at their first NUL (`Utf16::from_buffer`): `HidBth` completes the string IOCTLs with `Information` 0. Before 2026-12-13 the filter cut each string at that length, so it answered every GET_STRING with an empty string (a lone NUL, `Information` 2); `HidD_GetProductString` on the touchpad collection returned "" on hardware; with the change it returns the data source's strings (2026.1213.85.1). Shown on the recording model (`tests/bluetooth/string.rs`). |

## Fixture coverage (`crates/amtptp-usb-bt/tests/bluetooth/fixtures`)

Every record is processed, except the 3 named skips in `lifecycle.txt` and the removed records, which are counted by name: the detour (13 in `lifecycle.txt`), and since PR #28 the records of an identity other than the Bluetooth Magic Trackpad 2 (60 in `descriptors.txt`, 30 in `input_bt.txt`, 41 in `wire.txt`). Each test asserts its per-file total and the count per category. `input_usb.txt` (1661 records, the same parsing for a USB transport) was retired with that transport in PR #28.

The port's identity and input layout are constants, so C's state fields for them have no port field. A replayed state must still hold the trackpad's values, zero (not yet identified) or the oracle's marker 77 (`common::parse_state`), so no record of another device is replayed as this one.

| File | Records | Processed | Skipped | Notes |
|---|---:|---:|---:|---|
| `descriptors.txt` | 99 | 39 | 60 | See below. |
| `ioctl.txt` | 519 | 519 | 0 | 27 named or probe codes have full `ev`. `GET_STRING` (C: forwarded to the PDO) is answered from the source's strings (HF-X4). `GET_FEATURE` (report 0x07) also sets `Information` 3 before the completion (HF-B21; C left the preset). The 491 sweep codes complete with `NOT_SUPPORTED` as the only call. |
| `feature.txt` | 1588 | 1588 | 0 | 1068 are exact, but the 15 successful GETs set `Information` to the report's length (HF-B21; C left the preset). The 516 successful SET 0x06 records with byte 1 assert the P3 bit order (Surface bit 0, Button bit 1: the C switches exchanged). Of the 4 `oob=1` records, the two 0x04 ones assert the HF-B23 fix (the request fails with `STATUS_INVALID_BUFFER_SIZE` and changes nothing; C returned success) and the two 0x06 ones assert that nothing changes (P3). C read a stale `03` there. |
| `input_bt.txt` | 1653 | 1623 | 30 | See below. |
| `wire.txt` | 65 | 24 | 41 | C's mode switch (up to six calls) is compared as the port's one `SET_FEATURE`; the record's report ID, length and bytes are checked against it. 2 are exact and 2 fault-injected (`send_false`). 6 inject a fault in a step the port does not have (`req_create`, `mem_prealloc`, `format`, `irp_null`) as the status of its one request, which then fails the same way. 8 assert a P3 fix derived from the record: 2 TRUE sends with a failed lower status, 5 timer records (gated to D0, no read after a failed switch) and 1 PnP restart (C zeroed the IDs; it equals the matching resume plus both selective-reporting switches on). Data source: the 5 start records run as init + the source's arrival (`open_source`) and expect the C sequence without the detour and the attribute query; `restart-without-detour` does nothing. The 41 records of another identity (the USB transport, a non-Apple vendor, another product ID), whose mode switch or failure C chose by the IDs it read, are counted as removed. The `restart-bt-send_true_status_fail` record starts configured; a restart follows the port's `D0Exit`, which clears `DeviceConfigured`, so it runs and ends unconfigured (C kept the flag, HF-B12). `lower_reads_pending` is checked cumulatively. `tests/power.rs` covers the stop/resume sequences the C oracle got wrong and the data source's open/close. |
| `lifecycle.txt` | 53 | 37 | 16 | See below. |

`descriptors.txt`:

* 3 static records. 49 keys are checked against the port. 41 keys are not mirrored: 35 describe private C layout (the `DEVICE_CONTEXT`, `WORKER_REQUEST_CONTEXT` and `QUEUE_CONTEXT` offsets and sizes, `sizeof(BCM5974_PARAM)`, and 5 `HIDCLASS_DRIVER_EXTENSION` members), and 6 the removed detour's structures and major-function indexes.
* Of the 12 records of the started trackpad, 6 have a result decided by the driver and 6 a status decided by KMDF. That status is `0xC0000023`, from the stub model, which the recording model implements.
* 24 records are of the trackpad before C identified it (added, not started) and after `PrepareHardware` zeroed its IDs (HF-B30). C failed the descriptor queries with `STATUS_NOT_SUPPORTED` and reported product ID 0. The port answers from its static identity, and each record is checked against C's record of the started trackpad for the same request.
* **Removed**: the 60 records of another identity (the USB transport, a non-Apple vendor, product IDs 0x0266, 0x0000 and 0xFFFF).

`input_bt.txt`:

* complete 1197, timer3s 226, noupper 26, workitem 13.
* **Removed**: the 30 records of another vendor ID (`vid-*` and about 2% of the random ones), which C failed with `WdfDeviceSetFailed(NoRestart)` before reading the packet. The other records all have the Bluetooth layout (header 4, finger record 9, button byte 1).
* 1 outmem_fail and 1 copy_fail assert the HF-B9 fix: the upper request is completed with `0xC0000023` and `Information` is untouched.
* Every record completes successfully (C never read the status). 47 records assert the HF-B29 fix (`Information` above 1024: the 3 s timer instead of the C outcome) and 112 the HF-B8 fix (byte 0 not 0x31: the work item instead). The C act of these 159 records was complete 145, timer3s 13, workitem 1 (`Information` 0x1_0000_0000, an empty read for C).
* Every complete report is compared with the spec model of the Step 2 fixes. 236 of the 1197 are also compared byte for byte with C's `out`, with ScanTime 0: the port zero-initialises (HF-B4), and the uninitialised C bits are 0 in `out`. The other 961 differ from C by the Step 2 fixes (HF-B2, HF-B4, HF-B5).
* The 1383 records with a `0x31` report of 1 to 139 bytes are replayed a third time as the data source delivers them: padded (`bth::pad_interrupt_payload`), completed with `Information` 140 and unpadded. Each ends as its raw replay did: complete 1197, timer3s 158, noupper 26, outmem_fail 1, copy_fail 1.
* 9 records are `ub=int_min_neg`.
* `rand` records are checked against the README 3.2 `ev` sequence for their `act`.

`lifecycle.txt`:

* 37 records are processed:
  * 12 are exact (with `prepare-hardware-after-start`: C zeroed the IDs there, HF-B30, which the port does not have);
  * 1 (`issue-read-send-fails`) has its calls in another order: the pipeline deletes the unsent read and its memory on its own path, and the timer starts after them (C: before);
  * 2 assert P3 fixes: `workitem-run-unconfigured` and `timer-without-detour` do nothing;
  * 11 `SelfManagedIoInit` records (C: the detour variants and the attribute-query failure) assert the new start: SUCCESS, no I/O, the device waiting for the source;
  * 2 `GET_STRING` records assert the answer from the source's strings (none yet: `STATUS_INVALID_DEVICE_STATE`);
  * 5 AddDevice records are exact;
  * 4 AddDevice records assert the HF-B16/HF-B17 fixes: an early failure return, or `STATUS_UNSUCCESSFUL`.
* **Removed**: the 13 `PtpFilterDetourWindowsHIDStack` records (the detour is gone).
* The object-creation arguments of `device-add-ok` are checked against `config`, with the HF-B15 and HF-B16 deltas.
* **Skipped**: 2 `DriverEntry` records and 1 driver-cleanup record. They are glue-only: `WdfDriverCreate` passes its status through, and the provider registers and unregisters. There is no core logic, and the driver crate implements them.

Cases excluded by the fixture harness itself (README section 6) are covered as follows:

* NULL-handle sends (HF-B25) are guarded and have no fixture;
* the spec's Appendix D golden vectors are in `tests/golden.rs`.

## Driver crate (`drivers/bt-hid-filter`, KMDF 1.31)

The glue makes the WDF and kernel calls the crate asks for, one per trait method. Pure accessors have no effect and are not recorded (fixtures README section 1). Apart from the data source (above), they differ from C in these places:

* The lower-read completion routine is the shared one of `wdf_support::pipeline`. It calls `WdfMemoryGetBuffer` on `RequestMemory` (the same WDFMEMORY as `Params->Parameters.Ioctl.Output.Buffer`) with a non-NULL size pointer, on every completion; C calls it at entry with NULL (Input.c:151).
* GET/SET_FEATURE take `OutputBufferLength`/`InputBufferLength` from the `EvtIoInternalDeviceControl` arguments instead of calling `WdfRequestGetParameters` (Hid.c:192-194, 279-281). Both read the same IRP stack-location fields.
* A lower read whose send failed is deleted before the 3 s timer starts (C: after).

`WdfRequestRetrieveOutputBuffer` (attributes) is called with `Length = NULL`, so the glue hands the crate exactly `minimum_length` (32) bytes; the crate writes only within them (the recording model hands it the whole output buffer, which the trait allows: "at least `minimum_length`").

The crate decides which call happens, and when. Each WDF callback is one call into the crate.

| Module | C origin | Contents |
|---|---|---|
| `lib.rs` | `Driver.c` | `DriverEntry` (`INIT`), the driver-object cleanup callback (`PAGE`), the TraceLogging provider |
| `device.rs` | `Driver.c`, `Device.c`, `Queue.c:10-54`, `Input.c:30-37` | `evt_device_add` (`PAGE`) with `AddDevice` (`DeviceAdd`: one WDF call per method, no spin lock taken); the PnP/power, timer and work-item callbacks |
| `queue.rs` | `Queue.c:56-129` | `EvtIoInternalDeviceControl` and the no-op `EvtIoStop` |
| `io.rs`, `io/upper.rs` | `Input.c`, `Hid.c`, the WDF calls of `Device.c` | `Filter`: `FilterIo`, `UpperRequests` (the strings), `RequestOutput`, `HidRequests` and the pipeline traits (one WDF/kernel call per method) |
| `io/completion.rs` | `Input.c:119-253` | the lower reads' owner (`LowerReadOwner`), which runs the crate's completion and traces its outcome |
| `source.rs` | (not in C; replaces `Detour.c`, `include/Hac.h`) | the data source: interface notification, opening `Col03` from a work item, the parent check, the strings, the remote target's removal callbacks |
| `context.rs` | `include/Device.h`, `include/Queue.h` | `DEVICE_CONTEXT`, `QUEUE_CONTEXT` and `WORKER_REQUEST_CONTEXT`, registered under the C names for `!wdfkd` |

### C function to Rust function

| C | Rust |
|---|---|
| `DriverEntry` | `lib.rs::driver_entry` |
| `PtpFilterEvtDriverContextCleanup` | `lib.rs::evt_driver_context_cleanup` |
`io::` is `amtptp_usb_bt::bluetooth::io`.

| C | Rust |
|---|---|
| `PtpFilterEvtDeviceAdd`, `PtpFilterCreateDevice`, `PtpFilterIoQueueInitialize` | `device.rs::evt_device_add`, then `io::add_device` with `device.rs::AddDevice` |
| `PtpFilterPrepareHardware`, `D0Entry`, `D0Exit` | `device.rs::evt_device_{prepare_hardware,d0_entry,d0_exit}`, then `io::{prepare_hardware,d0_entry,d0_exit}` |
| `PtpFilterSelfManagedIoInit` / `Restart` | `device.rs::evt_device_self_managed_io_{init,restart}`, then the `io` functions of the same name |
| `PtpFilterDetourWindowsHIDStack` | removed; `source.rs` and `io::{open_source, source_query_remove, source_remove_canceled, source_remove_complete, close_source}` replace it |
| `PtpFilterConfigureMultiTouch` | `io::configure_multitouch`, with `FilterIo::send_mode_switch` |
| `PtpFilterRecoveryTimerCallback` | `device.rs::evt_recovery_timer`, then `io::recovery_timer` |
| `PtpFilterWorkItemCallback` | `device.rs::evt_recovery_work_item`, then `io::recovery_work_item` |
| `FilterEvtIoIntDeviceControl` and the `Hid.c` handlers | `queue.rs::evt_io_internal_device_control`, then `io::dispatch_internal_ioctl` |
| `FilterEvtIoStop` | `queue.rs::evt_io_stop` (empty, registered as in C) |
| `PtpFilterInputProcessRequest`, `PtpFilterInputIssueTransportRequest` | `io::read_report`; `io::issue_lower_read` (on `amtptp_core::io::pipeline::issue_lower_read`) |
| `PtpFilterInputRequestCompletionCallback` | the completion routine of `wdf_support::pipeline`, then `io/completion.rs` (`LowerReadOwner`), then `io::lower_read_completed` |
| `PtpFilterDiagnostics*` | dropped; the three dead routines are never called. Trace names come from `amtptp_core::hid::ioctl::ioctl_name`. |

### Configuration, unchanged from C

* The device is a filter (`WdfFdoInitSetFilter`) with five PnP/power callbacks: PrepareHardware, D0Entry, D0Exit, SelfManagedIoInit and SelfManagedIoRestart. Nothing else is registered: no ReleaseHardware, no power policy, no file object, no device cleanup and no `EvtDriverUnload`.
* The lookaside list holds 1024-byte `NonPagedPoolNx` buffers with tag `'LTPA'` and no memory attributes.
* The timer is one-shot and passive-level (`ExecutionLevel = WdfExecutionLevelPassive`), with parent = device. Because it is passive-level, the synchronous mode switch it triggers runs at PASSIVE_LEVEL, as in C.
* The work item's parent is the device.
* The default queue is parallel, with `PowerManaged = WdfUseDefault` (not power-managed on a filter). It has `EvtIoInternalDeviceControl` and an empty `EvtIoStop`.
* `HidReadQueue` is manual, with `PowerManaged = WdfFalse` and no attributes.
* Lower read: `WdfRequestCreate` with `WORKER_REQUEST_CONTEXT` and parent = device, `WdfMemoryCreateFromLookaside`, `WdfIoTargetFormatRequestForRead` for the source (the first 140 bytes of the lookaside buffer; C: `WdfIoTargetFormatRequestForInternalIoctl(READ_REPORT, out = memory)` for the PDO), a completion routine whose context is the request context, and an asynchronous `WdfRequestSend` with NULL options. The read is registered in the read tracker under the pipeline lock before the send, and the result of the send is recorded under it again (`amtptp_core::io::pipeline::issue_lower_read`).
* Mode switch: `WdfIoTargetSendIoctlSynchronously(IOCTL_HID_SET_FEATURE)` to the source, input = a memory descriptor over the report (`F1 02 01`), with `wdf_support::init::SYNC_IO_TIMEOUT` (C: no timeout). C built a request for the PDO (`WdfRequestCreate`, `WdfMemoryCreatePreallocated` over a 32-byte `HID_XFER_PACKET`, the minidriver IOCTL, `Irp->UserBuffer`, `WdfRequestSend`, `WdfObjectDelete`).
* No attribute query (C: `WdfIoTargetSendInternalIoctlSynchronously(GET_DEVICE_ATTRIBUTES)` to the PDO).
* GET_STRING: answered from the strings read when the source opened (C: forwarded to the PDO with send-and-forget), HF-X4.
* Feature IOCTLs read `WdfRequestWdmGetIrp(Request)->UserBuffer` (a NULL IRP is treated as a NULL `UserBuffer`; see Driver-side P2 fixes).
* Descriptor IOCTLs use `WdfRequestRetrieveOutputMemory` plus `WdfMemoryCopyFromBuffer`. Attributes use `WdfRequestRetrieveOutputBuffer(32, Length = NULL)`. So the framework, not the glue, produces the error statuses there.
* `KeQueryPerformanceCounter(NULL)` gives the counter for ScanTime, and `KeQueryPerformanceCounter(&x)` the frequency when the device is configured (`wdf_support::time`, HF-B6 fixed in PR #7).
* Code placement: `DriverEntry` is in `INIT`; device-add and driver cleanup are in `PAGE`, with `wdk::paged_code!()`, a debug IRQL assert like `PAGED_CODE()`. Everything else is in `.text`. That includes the PnP callbacks, which C also left non-paged, and everything reachable at DISPATCH_LEVEL (dispatch, completion routine, read issue).

### Driver-side P2 fixes

| Item | C | Rust |
|---|---|---|
| HF-B10 | The completion routine reads `RequestMemory` from the context of the request it has just deleted. | The routine copies the device-context pointer and `RequestMemory` into locals before calling the core. The core deletes the request, then the memory. Afterwards the routine touches neither, nor the request context. |
| HF-B15 | The lookaside list is created with `WDF_NO_OBJECT_ATTRIBUTES`, so its parent is the WDFDRIVER, and one list leaks per AddDevice. | `ParentObject = device`. |
| HF-B16 | The timer and the work item use `AutomaticSerialization = TRUE`. A creation failure is only logged. | `FALSE` on both. That has no effect under the inherited sync scope None, and it removes the possible `STATUS_WDF_INCOMPATIBLE_EXECUTION_LEVEL` against the Dispatch-level device. Every creation failure fails AddDevice. |
| HF-B17 | A NULL WDM device object returns SUCCESS. | `STATUS_UNSUCCESSFUL`. |
| Data races | Context fields are plain, shared without locks. | `DeviceState` uses relaxed atomics. The handles are `AtomicPtr`: `Relaxed` for the handles stored once in AddDevice (the data source's target among them), and `Release`/`Acquire` for the interface notification's entry, which `SelfManagedIoInit` stores and the cleanup clears. Whether the source's target may be used is the power word's, not a published handle's (C's detour stored `HidIoTarget` once). No `&mut` to a context is formed after its initializing `ptr.write`. |
| NULL `reportBuffer` in a feature packet (no spec ID) | C writes or reads through it. | The rule of the three drivers (`amtptp_core::hid::feature`, KM-B16 in usbkm.md): the report ID is checked first, then the length, and a NULL buffer fails with `STATUS_INVALID_DEVICE_REQUEST` where the filter would touch a byte inside `reportBufferLen` (GET 0x07/0x08 with a length that holds the report, SET 0x04/0x06 with `reportBufferLen >= 2`). A shorter length gives the length's status, as with a buffer (HF-B23 for a SET). Nothing is written or applied. Until 2026-12 it became an empty slice, so GET and SET 0x04 failed with `STATUS_INVALID_BUFFER_SIZE` and SET 0x06 succeeded without a change. No C record has one; `feature.rs` covers it on the model. |
| NULL IRP for a feature request (no spec ID, defensive, unreachable) | `WdfRequestWdmGetIrp(Request)->UserBuffer` (Hid.c:200, Hid.c:287) dereferences the returned IRP without checking it, so a NULL IRP would be a NULL dereference. | `wdf_support::hid::XferPacket::read` fails when there is no IRP. GET/SET_FEATURE then treat it as a NULL `UserBuffer` and complete with `STATUS_INVALID_DEVICE_REQUEST`, after the same 16-byte length check. A request presented to `EvtIoInternalDeviceControl` always carries its IRP, so this cannot happen. |
| Alignment | The `UCHAR[32]` mode-switch buffer is not guaranteed to be 8-aligned. | `XferBuffer` is `align(8)`. The attribute query uses a real `HID_DEVICE_ATTRIBUTES` local, not the core's `[u8; 32]`. `HID_XFER_PACKET` fields are read with `read_unaligned`. |
| NULL handles to WDF (defensive, unreachable) | HF-B25: a NULL `HidIoTarget` is sent to WDF, which bugchecks (the port's target is the data source's). The lower-read completion dereferences the `WdfMemoryGetBuffer` result without a check (Input.c:151, 202-203, 221). | The data source's target, work item and retry timer are created in AddDevice, which fails without them, so they are never NULL; the crate sends to the target only while the power word says the source is open, and a target that closed meanwhile is still a valid handle whose requests fail. `WdfRequestRetrieveOutputBuffer` succeeding with a NULL buffer gives `STATUS_INVALID_DEVICE_REQUEST` instead of a write through NULL. A NULL `WdfMemoryGetBuffer` result in the lower-read completion routine (`wdf_support::pipeline::memory_buffer`) becomes an empty slice. Every finger and button byte then reads as 0, and the parked upper read is completed with that report. This is unreachable: a live lookaside WDFMEMORY always has its buffer, because `WdfMemoryCreateFromLookaside` fails otherwise and the read is never sent. |
| HF-B9 (core) | The upper request leaks, and the device is failed (`WdfDeviceSetFailed(AttemptRestart)`). | Completed with the failure status. The device is not failed. |

Exactly-once completion:

* The crate completes or parks every upper request exactly once, and completes none while it holds the pipeline lock. The recording model asserts both on every record.
* The glue's `complete_upper` goes through `wdf_support::pipeline::complete_upper`, i.e. `wdf_support::request::Request::from_raw(..).complete(status)`.
* Driver-created requests (lower reads, the mode switch) are deleted, never completed.

### Preserved driver-side issues (P1/P3)

* **`EvtIoStop`** is registered and empty. It neither acknowledges nor completes.
* **KMDF version.** The C project bound the WDK default, KMDF 1.15. The Rust workspace targets KMDF 1.31 for all four drivers. See [the framework version and OS floor](packaging.md#framework-version-and-os-floor).

### Competing reader on Bluetooth (fixed by the data source)

The Bluetooth HID device itself (`BTHENUM\{00001124-...}`, HidBth under HIDCLASS) has its own HIDCLASS, and that HIDCLASS keeps its own reads pending at HidBth. Through the detour, the filter read HidBth at the same time. HidBth gives each input packet to the oldest pending read, so a packet that landed in HIDCLASS's read never reached the filter, and HIDCLASS dropped it, because report 0x31 is not in the SDP descriptor.

Measured with a Magic Trackpad 2 during multi-finger gestures (2026-11-27):

| Driver | Interrupt packets | Did not reach the filter | Read failures (`DATA_ERROR`) |
|---|---:|---:|---:|
| C (release 2021.3979.1.1000), detour | 2514 | 86 (3.4%) | not traced |
| Rust port, detour | 2125 | 74 (3.5%) | yes (HF-B7) |
| Rust port, detour (with a trace filter below HidBth) | 2247 | 60 (2.7%) | 27 |
| Rust port, data source | 879 | **0** | **0** |

What happened, as the trace filter below HidBth showed: HIDCLASS's reads were 8 bytes (the largest report in the SDP descriptor), so HidBth gave each one a 9-byte transfer. A multitouch packet (13 bytes or more) filled it and the rest went to the next read; HIDCLASS dropped both pieces, and a rest that landed in the filter's read failed it with `STATUS_DEVICE_DATA_ERROR`. HIDCLASS's error handling then backed off for about a second (`HidpPingpongBackoffTimerDpc`), which spread the losses out.

With the data source no reader competes: HIDCLASS is the only reader of HidBth, its reads are 140 bytes (the declared length of `0x31`), and it hands every report to this filter's handle on `Col03`.

The traces used: `logman` with the filter providers, BTHPORT `{8a1f9517-3a8c-4a9e-a018-4f17a200f277}` level 5 (event 402 carries the HCI packet heads), and HIDCLASS `{6465DA78-E7A0-4F39-B084-8F53C7C30DC6}` (event 3: per-device read counters).

### Sleep and resume on hardware

PR #17 (2026-11-28) put a Magic Trackpad 2 on Bluetooth through sleep and resume: all 1,008 request
completions recorded after the resume succeeded. PR #27 (2026-11-30) and PR #28 (2026-11-30 to 12-01) did
it again with the data source: the restart's mode switch hit the 5 s timeout, the 2 s timer's switch
succeeded, and input came back.

On 2026-12-12 the flush of the source's queue ran on the same trackpad, against the build without it
on the same day. After a resume with a finger moving, the timer's switch succeeded 9 s after
`D0Entry`; before, HIDCLASS then returned the 32 frames it had queued (about 0.35 s of old touches)
at once; with the flush (`SourceQueueFlushed`, success, 0 ms), only the frames sent after the switch
reached the reads. After the power switch, four markers arrived during the first switch both times;
the build without the change sent a second switch, this one did not.

On 2026-12-12 and 12-13 BTHPORT showed where the 7 s after a reconnect go (HF-B27). After a resume
the restart's switch waits in the class driver until the link is up (1.2 to 1.9 s after `D0Entry` in
the five traced resumes) and goes out the moment the control channel is configured, before the
interrupt channel opens. The trackpad leaves it unanswered: its answer came 5.03 to 5.18 s after the
switch went out, after the stack below had failed the request at 5.0 s. A switch sent in between was
refused (`STATUS_DEVICE_NOT_READY`) in 16 to 64 ms, and the first one after the late answer
succeeded. The same happened when the collection arrived with the link up: the switch went out 16 ms
before the interrupt channel opened. Every switch that went out after the interrupt channel opened
was answered within 0.5 s. The trackpad sends multitouch frames meanwhile, from about 0.1 s after
the first switch went out: the reads wait only for the answer.

With the 300 ms retry, three resumes on 2026-12-13 ended in success 0.05 to 0.28 s after the late
answer, 6.7 to 7.0 s after `D0Entry`, after four or five refusals; the 2 s timer would have
succeeded 7.05 s after `D0Entry`, 0 to 0.4 s later in these three. It is later when the late answer
just misses the timer's switch. On 2026-12-12, with the 2 s timer, a resume whose first switch went
out 1.93 s after `D0Entry` had the timer's switch refused 7.08 s after `D0Entry`, 22 ms before the
late answer, and was configured 9.18 s after `D0Entry`; with the 300 ms retry that timing should end
at about 7.4 s (not measured). A collection that arrived with the link up was configured 5.15 s
after it opened, against 7.05 s with the 2 s timer (measured with a 100 ms retry). The rest of the 7
s is the trackpad's silence, which no retry shortens.

The lower filter now holds a switch sent before the interrupt channel opens until it opens
([BthFilter record](bthfilter.md#3-the-mode-switch-waits-for-the-interrupt-channel)), so the
silence does not start. In two resumes whose page succeeded, the device was configured 0.76 and
1.23 s after `D0Entry`. A resume whose page fails still waits for the link: 6.0 and 6.6 s after a
page timeout, and 2.55 s when the first switch was cancelled after 0.5 s and the 2 s timer sent the
next.

### Not verified (no device test on this machine)

* That KMDF 1.31 returns the expected framework statuses on the `wdf=`/stub-model paths, for example `STATUS_BUFFER_TOO_SMALL` for a short output buffer.
* That a passive-level timer with `AutomaticSerialization = FALSE` creates under a Dispatch-level parent. The WDF documentation says it should, but this was not run on a device.

### Tracing

* Provider `AmtPtpHidFilterTraceProvider`, id `eeb34803-f3ec-4bb1-97ce-b42405d7f3c2` (the C WPP control GUID).
* Keywords: 0x01 driver, 0x02 device, 0x04 queue, 0x08 HID, 0x10 input. These are the WPP flag bits.
* Events:
  * Informational: driver init and cleanup; DeviceAdd with its status; PrepareHardware; D0Entry/D0Exit with the power state (D0Exit also with the lower reads cancelled and the parked reads drained); SelfManagedIoInit/Restart with status, `DeviceConfigured` and `SourceOpen`; SourceOpened, SourceReopened, SourceQueryRemove, SourceRemoved, SourceClosed; SourceRetryStarted (due time; a link that failed to open, HF-X3); MultitouchModeSet (status and milliseconds taken; a TRUE send can still carry a failure, HF-B13); SourceQueueFlushed (status and milliseconds; the flush after a switch that configured the device, HF-B8); RecoveryTimerStarted (due time) and RecoveryTimerFired; MalformedInput (response length, Input.c:170); GetFeature and SetFeature (report ID and `reportBufferLen`); SetInputMode (`PtpInputOn`) and SelectiveReporting (button and surface bits as the core decodes them, HF-B20) for SET_FEATURE 0x04/0x06; SetFeatureNotSupported (report ID and status). The completion traces what the crate's `lower_read_completed` returns; the events of the steps under the pipeline lock (`InputDroppedNoParkedRead`, and `RetrieveOutputMemoryFailed` / `CopyToOutputMemoryFailed` on the read path) are written once the lock is released.
  * Error: each failed AddDevice step; SourceFailed (step and status of opening the source); the mode-switch send failures; lower-read create/memory/format/send failures; DeviceSetFailed; InputDroppedNoParkedRead (status, Input.c:178; only from the completion routine, not from the D0Exit drain); RetrieveOutputMemoryFailed and CopyToOutputMemoryFailed (status, Input.c:228/236, also on the descriptor IOCTLs). Together these name the cause of each DeviceSetFailed(AttemptRestart).
  * Warning: unsupported IOCTLs (code and name); SourceOfAnotherDevice (a `Col03` of another parent); SourceStringFailed; SourceQueueFlushFailed (status and milliseconds: the first reads then return the queued reports). (NoIoTarget is gone: the target is created in AddDevice, and the power word decides whether it is used.)
  * Verbose: every request completion (handle and status); InputReport for each report an upper read got, with the `ContactCount` and `Button` (`IsButtonClicked`) of the report as the host got it, the same event as the USB driver's (not in C). It is not traced when the read completed with a failure (RetrieveOutputMemoryFailed, CopyToOutputMemoryFailed).
