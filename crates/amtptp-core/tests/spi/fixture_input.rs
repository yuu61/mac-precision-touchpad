//! Replays `input_f{1,2,3a,3b}.txt`: lower `IOCTL_HID_READ_REPORT` completion -> PTP input report.
//!
//! Each record runs the driver's own callbacks on the model ([`Device`]), as the README's harness ran
//! C's: `PrepareHardware` with the record's PID, `D0Entry`, a successful `SelfManagedIoInit`, then an
//! upstream `READ_REPORT` with an `outlen`-byte prefilled buffer, which issues lower read `l1`. `l1`
//! completes with the lookaside buffer = `in` + zeros to 1024 bytes and `Information` = `len`, and
//! the completion routine ([`amtptp_core::spi::io::lower_read_completed`]) runs. The status,
//! `Information` and bytes of the upstream read are the model's; the upstream copy
//! (`WdfRequestRetrieveOutputMemory` + `WdfMemoryCopyFromBuffer`) follows the KMDF rules of the
//! fixture README there. Where the record has C's `ops`, the calls are compared with them.
//!
//! C ignored the lower status (`lowst`); the port fails a read whose lower status fails (SPI-X14) and
//! leaves the upstream read parked. So C's result is the oracle of a read that succeeded: a record
//! whose `lowst` fails runs with `STATUS_SUCCESS`, and then again with its `lowst`, where the read
//! must fail with that status, complete nothing and sample no clock.
//!
//! Decisions checked here:
//! - SPI-B5 (P2): the report is zero-initialized, so every bit flagged in `undef` must be 0.
//! - P3 (SPI-B6/B9): a frame whose valid bytes do not hold every finger record `NumOfFingers` declares is
//!   rejected with `STATUS_DEVICE_DATA_ERROR` before the clock is sampled (C delivered it, reading the
//!   missing fingers as stale or zero bytes). Every `b9=1` record (C read stale bytes past `len`) is such
//!   a frame. These records are counted, not compared with the C bytes.
//! - Step 2: on frame 0 (`ContactTracker::new()`), hover records (`pressure <= 0`) are ignored,
//!   active contacts are packed into slots `0..count` (up to 5, SPI-B7), and X/Y are clamped to
//!   `0..=(max - min)` (SPI-B19). Records unaffected by those fixes are also checked byte-for-byte
//!   against `out`.
//! - Each isolated frame begins a new reporting session, so its `ScanTime` is zero.
//! - SPI-X16: `IsButtonClicked` is bit 0 of `ClickOccurred`. C copied the whole byte, so the C bytes are
//!   compared with that byte reduced to bit 0.

use super::common;
use crate::fixture_power::{c_calls, port_calls};
use crate::model::Device;
use crate::model::framework::LowerState;

use amtptp_core::hid::input::SPI_PTP_REPORT_SCAN_TIME_OFFSET;
use amtptp_core::hid::status::{NtStatus, STATUS_DEVICE_DATA_ERROR, STATUS_SUCCESS, nt_success};
use amtptp_core::io::pipeline::DeliveryStep;
use amtptp_core::spi::device::{
    APPLE_VENDOR_ID, Family, SpiTrackpadInfo, family_for_product, lookup_trackpad,
};
use amtptp_core::spi::input::{MAX_FILLED_CONTACTS, packet_len_for};
use amtptp_core::spi::io::ReadCompletion;
use amtptp_core::spi::session::DeviceStatus;
use amtptp_core::spi::wire::LOWER_READ_BUFFER_LEN;
use common::{Tally, load, prefill, wdf_failures};

const REPORT_LEN: usize = 30;

const DELIVERED: &str = "report delivered (status 0, info 30)";
const LENGTH_GATE: &str = "driver length gate: (LONG)len < 46 -> c000009c";
const FW_RETRIEVE: &str = "framework: WdfRequestRetrieveOutputMemory c0000023 (outlen 0)";
const FW_COPY: &str = "framework: WdfMemoryCopyFromBuffer c0000023 (outlen < 30)";
const SHORT_FRAME: &str = "P3: contact data shorter than NumOfFingers declares -> c000009c";
const OVERSIZE: &str = "P3: Information above the 1024-byte buffer -> c000009c";
/// Offset of `ContactCount` in the 30-byte SPI report.
const CONTACT_COUNT_OFFSET: usize = 28;
/// Offset of `IsButtonClicked` in the 30-byte SPI report.
const BUTTON_OFFSET: usize = 29;

/// README rule for `undef` (bits the C code leaves uninitialized), over the 30 report bytes.
fn undef_rule(num_of_fingers: u8) -> [u8; REPORT_LEN] {
    let mut mask = [0_u8; REPORT_LEN];
    let filled = usize::from(num_of_fingers.min(5));
    for i in 0..5 {
        let base = 1 + 5 * i;
        if i < filled {
            mask[base] = 0xE0;
        } else {
            mask[base..base + 5].fill(0xFF);
        }
    }
    mask
}

/// Independent Step 2 specification for frame-0 SPI report encoding, plus whether C's single-frame
/// output was unaffected by hover filtering and upper-bound clamping.
fn expected_frame0_report(buffer: &[u8], info: &SpiTrackpadInfo) -> ([u8; REPORT_LEN], bool) {
    assert!(buffer.len() > 30);
    let mut report = [0_u8; REPORT_LEN];
    report[0] = 0x05;
    // SPI-X16: `IsButtonClicked` is bit 0 of `ClickOccurred`, the bit the descriptor declares. C
    // copied the whole byte.
    report[29] = buffer[1] & 1;
    let declared = usize::from(buffer[30]);
    let x_span = i32::from(info.x_max) - i32::from(info.x_min);
    let y_span = i32::from(info.y_max) - i32::from(info.y_min);
    let mut count = 0_usize;
    let mut matches_c = true;
    for i in 0..declared {
        let finger = &buffer[(46 + 30 * i)..(76 + 30 * i)];
        assert!(finger.len() > 27);
        let raw_x = i16::from_le_bytes([finger[4], finger[5]]);
        let raw_y = i16::from_le_bytes([finger[6], finger[7]]);
        let major = i16::from_le_bytes([finger[18], finger[19]]);
        let minor = i16::from_le_bytes([finger[20], finger[21]]);
        let pressure = i16::from_le_bytes([finger[26], finger[27]]);
        let unclamped_x = (i32::from(raw_x) - i32::from(info.x_min)).max(0);
        let unclamped_y = (i32::from(info.y_max) - i32::from(raw_y)).max(0);
        if i < usize::from(MAX_FILLED_CONTACTS)
            && (pressure <= 0 || unclamped_x > x_span || unclamped_y > y_span)
        {
            matches_c = false;
        }
        if pressure <= 0 || count >= usize::from(MAX_FILLED_CONTACTS) {
            continue;
        }
        let x = unclamped_x.min(x_span) as u16;
        let y = unclamped_y.min(y_span) as u16;
        let conf = major < 2500 && minor < 2500;
        let slot = &mut report[(1 + 5 * count)..(6 + 5 * count)];
        assert!(slot.len() > 4);
        slot[0] = u8::from(conf) | 0x02 | ((count as u8) << 2);
        slot[1..3].copy_from_slice(&x.to_le_bytes());
        slot[3..5].copy_from_slice(&y.to_le_bytes());
        count += 1;
    }
    report[CONTACT_COUNT_OFFSET] = count as u8;
    (report, matches_c)
}

fn verify_output_and_undef(
    r: &common::Record,
    ctx: &str,
    buffer: &[u8],
    info: &SpiTrackpadInfo,
    status: i32,
    out: &[u8],
) -> bool {
    assert!(!r.has("out_tail0"), "{ctx}");
    let num_of_fingers = buffer[30];
    let mut c_expected = common::hex(r.get("out"));
    let mut exact_c_match = false;
    if status == STATUS_SUCCESS {
        let (spec_report, matches_c) = expected_frame0_report(buffer, info);
        assert_eq!(&out[..REPORT_LEN], &spec_report, "{ctx}: spec report");
        assert_eq!(
            &out[REPORT_LEN..],
            &c_expected[REPORT_LEN..],
            "{ctx}: trailing prefill"
        );
        c_expected[SPI_PTP_REPORT_SCAN_TIME_OFFSET..SPI_PTP_REPORT_SCAN_TIME_OFFSET + 2]
            .copy_from_slice(&0_u16.to_le_bytes());
        assert_eq!(
            c_expected[CONTACT_COUNT_OFFSET], num_of_fingers,
            "{ctx}: C count"
        );
        c_expected[CONTACT_COUNT_OFFSET] = num_of_fingers.min(MAX_FILLED_CONTACTS);
        c_expected[BUTTON_OFFSET] &= 1;
        if matches_c {
            assert_eq!(out, c_expected, "{ctx}: exact C match");
            exact_c_match = true;
        }
    } else {
        assert_eq!(out, c_expected, "{ctx}: out");
    }

    // SPI-B5 (P2): every reserved bit in contact byte 0 and every unused contact slot is zero.
    let actual_count = if status == STATUS_SUCCESS {
        out[CONTACT_COUNT_OFFSET]
    } else {
        0
    };
    if let Some(undef) = r.opt("undef").filter(|u| *u != "-") {
        let undef = common::hex(undef);
        assert_eq!(undef.len(), out.len(), "{ctx}: undef length");
        let n = r.bytes("in").get(30).copied().unwrap_or(0);
        assert_eq!(undef[..REPORT_LEN], undef_rule(n), "{ctx}: undef rule");
        assert!(undef[REPORT_LEN..].iter().all(|&b| b == 0), "{ctx}");
        if status != STATUS_SUCCESS {
            for (o, m) in out.iter().zip(&undef) {
                assert_eq!(o & m, 0, "{ctx}: uninitialized bit not zero");
            }
        }
    }
    if status == STATUS_SUCCESS {
        for (o, m) in out[..REPORT_LEN].iter().zip(undef_rule(actual_count)) {
            assert_eq!(o & m, 0, "{ctx}: reserved/unused bit not zero");
        }
    }
    exact_c_match
}

struct Expect {
    file: &'static str,
    records: usize,
    b9: usize,
    family: Family,
    pids: &'static [u16],
    delivered: usize,
    /// Of `delivered`, the reports compared byte for byte with C's (the others differ from C only
    /// by the Step 2 fixes, and are compared with the spec model).
    exact_c: usize,
    length_gate: usize,
    short_frames: usize,
    oversize: usize,
    fw_retrieve: usize,
    fw_copy: usize,
    /// Records whose lower status fails, run a second time with it.
    failed_lower: usize,
    /// Records whose framework calls are compared with C's `ops`.
    compared_calls: usize,
}

/// A configured device of `pid` with upstream read `u1` (`outlen` bytes, prefilled) parked and lower
/// read `l1` in flight: the README's preconditions, reached through the driver's callbacks.
fn reading(pid: u16, outlen: usize) -> Device {
    let mut dev = Device::prepared(pid);
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let _ret = dev.step("SelfManagedIoInit(lower_setfeature=00000000)", &[]);
    let _ret = dev.step(&format!("READ_REPORT(u1,outlen={outlen})"), &[]);
    assert_eq!(dev.status(), DeviceStatus::D0ActiveAndConfigured);
    assert_eq!((dev.hidq().as_str(), dev.inflight().as_str()), ("u1", "l1"));
    dev
}

/// The lower read and its memory were deleted.
fn released(dev: &Device) -> bool {
    dev.io.fw.lowers[&1].state == LowerState::Deleted && dev.io.memories[&1]
}

/// What the model's upstream read `u1` ended with: status, `Information`, the output buffer, and
/// whether `WdfRequestSetInformation` was called.
fn upstream(dev: &Device) -> (NtStatus, u64, Vec<u8>, u32) {
    let upper = &dev.io.fw.uppers[&1];
    let status = upper.completed.expect("u1 completed");
    let infoset = dev
        .calls
        .iter()
        .filter(|call| call.starts_with("WdfRequestSetInformation(u1,"))
        .count();
    (
        status,
        upper.information as u64,
        upper.output.clone(),
        infoset as u32,
    )
}

/// The second run of a record whose lower status fails: the read fails with it, and the upstream
/// read stays parked (SPI-X14; C ignored the status).
fn replay_failed_lower(
    pid: u16,
    outlen: usize,
    lowst: NtStatus,
    len: usize,
    buffer: &[u8],
    ctx: &str,
) {
    let mut dev = reading(pid, outlen);
    let completion = dev.complete_read(1, lowst, len, buffer);
    assert_eq!(completion, ReadCompletion::LowerFailed(lowst), "{ctx}");
    assert_eq!(dev.hidq(), "u1", "{ctx}: the upstream read stays parked");
    assert_eq!(dev.io.fw.uppers[&1].completed, None, "{ctx}");
    assert_eq!(dev.qpc_calls(), 0, "{ctx}: no clock sample");
    assert!(released(&dev), "{ctx}: l1 and m1 deleted");
}

fn replay(e: &Expect) -> Tally {
    let recs = load(e.file);
    assert_eq!(recs.len(), e.records, "{}: record count", e.file);
    let mut tally = Tally::default();
    let mut b9 = 0_usize;
    let mut exact_c_matches = 0_usize;
    let mut failed_lower = 0_usize;
    let mut compared_calls = 0_usize;
    for r in &recs {
        let ctx = format!("{}:{} {}", e.file, r.line, r.case());
        let pid = r.hex16("pid");
        assert!(e.pids.contains(&pid), "{ctx}: pid {pid:04x} not in family");
        assert_eq!(family_for_product(pid), Some(e.family), "{ctx}");
        let info = lookup_trackpad(APPLE_VENDOR_ID, pid).expect("pid in table");
        assert_eq!(i64::from(info.x_min), r.dec::<i64>("xmin"), "{ctx}: xmin");
        assert_eq!(i64::from(info.y_max), r.dec::<i64>("ymax"), "{ctx}: ymax");

        let input = r.bytes("in");
        let mut buffer = vec![0_u8; LOWER_READ_BUFFER_LEN];
        buffer[..input.len()].copy_from_slice(&input);
        let len: u64 = r.dec("len");
        let information = usize::try_from(len).expect("a 64-bit host");
        let outlen: usize = r.dec("outlen");
        let lowst = r.status("lowst");
        let mut dev = reading(pid, outlen);
        assert_eq!(dev.config.trackpad_info(), *info, "{ctx}: TrackpadInfo");
        let lower_status = if nt_success(lowst) {
            lowst
        } else {
            failed_lower += 1;
            replay_failed_lower(pid, outlen, lowst, information, &buffer, &ctx);
            STATUS_SUCCESS
        };
        let completion = dev.complete_read(1, lower_status, information, &buffer);
        let ReadCompletion::Delivered(failure) = completion else {
            panic!("{ctx}: {completion:?}");
        };
        assert!(released(&dev), "{ctx}: l1 and m1 deleted");
        assert_eq!(dev.status(), DeviceStatus::D0ActiveAndConfigured);
        let (status, info_out, out, infoset) = upstream(&dev);
        let qpc_calls = dev.qpc_calls() as u32;
        let is_b9 = r.opt("b9") == Some("1");
        b9 += usize::from(is_b9);

        // P3: the valid bytes must hold every declared finger record, and no more than the buffer.
        let num_of_fingers = buffer[30];
        let gate_len = len as u32 as i32;
        let valid = usize::try_from(gate_len).map_or(0, |l| l.min(LOWER_READ_BUFFER_LEN));
        let short = gate_len >= 46 && valid < packet_len_for(num_of_fingers);
        if short || (len > LOWER_READ_BUFFER_LEN as u64 && gate_len >= 46) {
            assert_eq!(
                failure,
                Some((DeliveryStep::Report, STATUS_DEVICE_DATA_ERROR)),
                "{ctx}: P3 frame"
            );
            assert_eq!(
                (status, info_out, infoset),
                (STATUS_DEVICE_DATA_ERROR, 0, 0),
                "{ctx}"
            );
            assert_eq!(out, prefill(outlen), "{ctx}: nothing written");
            assert_eq!(qpc_calls, 0, "{ctx}: no clock sample for a rejected frame");
            tally.add(if short { SHORT_FRAME } else { OVERSIZE });
            continue;
        }
        assert!(
            !is_b9,
            "{ctx}: a b9 record reads past len, so it is a short frame"
        );

        let wdf = wdf_failures(r);
        match failure {
            None => {
                assert!(wdf.is_empty(), "{ctx}");
                tally.add(DELIVERED);
            }
            Some((DeliveryStep::Report, _)) => {
                assert!(wdf.is_empty(), "{ctx}");
                assert!(gate_len < 46, "{ctx}: the length gate");
                tally.add(LENGTH_GATE);
            }
            Some((DeliveryStep::OutputMemory, _)) => {
                assert_eq!(
                    wdf,
                    [("WdfRequestRetrieveOutputMemory".into(), "c0000023".into())],
                    "{ctx}"
                );
                assert_eq!(outlen, 0, "{ctx}");
                tally.add(FW_RETRIEVE);
            }
            Some((DeliveryStep::Copy, _)) => {
                assert_eq!(
                    wdf,
                    [("WdfMemoryCopyFromBuffer".into(), "c0000023".into())],
                    "{ctx}"
                );
                assert!(outlen < REPORT_LEN, "{ctx}");
                tally.add(FW_COPY);
            }
        }
        assert_eq!(status, r.status("status"), "{ctx}: status");
        assert_eq!(info_out, r.dec::<u64>("info"), "{ctx}: info");
        assert_eq!(infoset, r.dec::<u32>("infoset"), "{ctx}: infoset");
        assert_eq!(qpc_calls, r.dec::<u32>("qpc_calls"), "{ctx}: qpc_calls");
        if let Some(ops) = r.opt("ops") {
            compared_calls += 1;
            assert_eq!(
                port_calls(&dev),
                c_calls(ops, Some(completion)),
                "{ctx}: calls {:?}",
                dev.calls
            );
        }

        exact_c_matches += usize::from(verify_output_and_undef(
            r, &ctx, &buffer, info, status, &out,
        ));
    }
    assert_eq!(
        failed_lower, e.failed_lower,
        "{}: records whose lower status fails",
        e.file
    );
    assert_eq!(
        compared_calls, e.compared_calls,
        "{}: records whose calls are compared with C's",
        e.file
    );
    assert_eq!(
        exact_c_matches, e.exact_c,
        "{}: delivered reports compared byte for byte with C",
        e.file
    );
    assert_eq!(b9, e.b9, "{}: b9 records", e.file);
    assert_eq!(tally.get(FW_RETRIEVE), e.fw_retrieve, "{}", e.file);
    assert_eq!(tally.get(FW_COPY), e.fw_copy, "{}", e.file);
    assert_eq!(tally.get(DELIVERED), e.delivered, "{}", e.file);
    assert_eq!(tally.get(LENGTH_GATE), e.length_gate, "{}", e.file);
    assert_eq!(tally.get(SHORT_FRAME), e.short_frames, "{}", e.file);
    assert_eq!(tally.get(OVERSIZE), e.oversize, "{}", e.file);
    assert_eq!(
        tally.total(),
        e.records,
        "{}: every record processed",
        e.file
    );
    tally
}

#[test]
fn input_f1() {
    replay(&Expect {
        file: "input_f1.txt",
        records: 1242,
        b9: 94,
        family: Family::F1,
        pids: &[0x0275, 0x0279, 0x0290, 0x0291],
        delivered: 827,
        exact_c: 502,
        length_gate: 103,
        short_frames: 302,
        oversize: 7,
        fw_retrieve: 1,
        fw_copy: 2,
        failed_lower: 35,
        compared_calls: 124,
    });
}

#[test]
fn input_f2() {
    replay(&Expect {
        file: "input_f2.txt",
        records: 1174,
        b9: 97,
        family: Family::F2,
        pids: &[0x0272, 0x0273],
        delivered: 747,
        exact_c: 465,
        length_gate: 89,
        short_frames: 326,
        oversize: 9,
        fw_retrieve: 1,
        fw_copy: 2,
        failed_lower: 40,
        compared_calls: 124,
    });
}

#[test]
fn input_f3a() {
    replay(&Expect {
        file: "input_f3a.txt",
        records: 1174,
        b9: 101,
        family: Family::F3a,
        pids: &[0x0276, 0x0277],
        delivered: 772,
        exact_c: 462,
        length_gate: 92,
        short_frames: 301,
        oversize: 6,
        fw_retrieve: 1,
        fw_copy: 2,
        failed_lower: 41,
        compared_calls: 124,
    });
}

#[test]
fn input_f3b() {
    replay(&Expect {
        file: "input_f3b.txt",
        records: 1140,
        b9: 92,
        family: Family::F3b,
        pids: &[0x0278],
        delivered: 692,
        exact_c: 433,
        length_gate: 100,
        short_frames: 336,
        oversize: 9,
        fw_retrieve: 1,
        fw_copy: 2,
        failed_lower: 31,
        compared_calls: 124,
    });
}
