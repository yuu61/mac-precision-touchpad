//! Replays `fixtures/input_bt.txt`: the lower-read completion (`PtpFilterInputRequestCompletionCallback`)
//! on every edge and pseudo-random packet.
//!
//! The device's identity and input layout are constants: every record has the Bluetooth layout, and
//! the records of another vendor ID, which C failed with `WdfDeviceSetFailed(NoRestart)` before
//! looking at the packet, are counted as removed. (`input_usb.txt`, the same for a USB transport the
//! filter no longer has, is retired.)
//!
//! Each record runs the scenario of the fixtures (README 3) on the recording framework model: at most
//! one parked upper read, one lower read issued by the driver's own `issue_lower_read`, and its
//! completion through the driver's completion routine (`lower_read_completed`). The framework calls of
//! the completion are compared, in order, with the ones C made (`common::calls`).
//!
//! Every record completes successfully (C never read the status). Two P3 fixes change the outcome of
//! some records, which are checked against the outcome the port defines and counted separately:
//! `Information` above the 1024-byte buffer (HF-B29) and a first byte that is not the transport's
//! multitouch report ID (HF-B8).
//!
//! No record has `Information` equal to the padded report length (140), so none is decoded as a padded
//! report of the data source. The data source delivers each report padded, so the `0x31` records of 1
//! to 139 bytes are replayed a third time as it delivers them: padded by `AmtPtpBthFilter`
//! (`bth::pad_interrupt_payload`), completed with `Information` 140, and unpadded by the completion
//! routine. Each must end as its raw replay did.

use super::common;

use super::model::{complete_read, completed, device, read_buffer, upper};
use amtptp_core::hid::status::STATUS_SUCCESS;
use amtptp_core::io::pipeline::Issued;
use amtptp_usb_bt::bluetooth::bth::{
    HIDP_DATA_INPUT, PADDED_PAYLOAD_LEN, PADDED_REPORT_LEN, RAW_REPORT_MAX_LEN,
    pad_interrupt_payload,
};
use amtptp_usb_bt::bluetooth::io::{LowerRead, issue_lower_read};
use amtptp_usb_bt::bluetooth::{DeviceSnapshot, DeviceState, REPORT_BUFFER_SIZE};
use common::*;

use amtptp_core::hid::common::MAX_FINGERS;
use amtptp_usb_bt::ptp::report::{PTP_REPORT_LEN, PTP_REPORT_SCAN_TIME_OFFSET};

const OUTMEM_P2: &str = "P2-fixed: upper completed with RetrieveOutputMemory status (HF-B9)";
const COPY_P2: &str = "P2-fixed: upper completed with CopyFromBuffer status (HF-B9)";
const OVERSIZE_P3: &str =
    "P3-fixed: Information above the buffer starts the 3 s timer instead (HF-B29)";
const OTHER_REPORT_P3: &str =
    "P3-fixed: another report ID than multitouch enqueues the work item instead (HF-B8)";
const REMOVED_VENDOR: &str =
    "removed: another vendor ID failed the device (the identity is static now)";

/// The Bluetooth multitouch report ID (0x31), header length (4), finger record length (9), button
/// byte (1) and the trackpad's X and Y minimums, written out here so the expectation does not follow
/// the driver's constants.
const REPORT_ID: u8 = 0x31;
const HEADER: usize = 4;
const FINGER: usize = 9;
const BUTTON: usize = 1;
const X_MIN: i32 = -3678;
const Y_MIN: i32 = -2479;

/// The port's `act` for a record whose C outcome was `c_act`, and the P3 bucket if they differ. A zero
/// length is an empty read, as in C; then `Information` above the buffer, then the report ID.
fn port_act<'a>(r: &Rec, c_act: &'a str) -> (&'a str, Option<&'static str>) {
    let information = r.num("rinfo");
    if information == 0 {
        return (c_act, None);
    }
    let diverge = |act: &'a str, bucket| {
        if act == c_act {
            (c_act, None)
        } else {
            (act, Some(bucket))
        }
    };
    if information > REPORT_BUFFER_SIZE as i128 {
        return diverge("timer3s", OVERSIZE_P3);
    }
    if r.bytes("in").first().copied() != Some(REPORT_ID) {
        return diverge("workitem", OTHER_REPORT_P3);
    }
    (c_act, None)
}

/// The exact `ev` sequence README 3.2 gives for each `act` (used for `rand` records, which omit `ev`).
fn ev_for_act(act: &str) -> Vec<String> {
    let deletes = [
        "WdfObjectDelete(obj=lower_read)",
        "WdfObjectDelete(obj=lower_mem)",
    ];
    let head: &[&str] = match act {
        "complete" => &[
            "WdfIoQueueRetrieveNextRequest(queue=queue_read)=0x00000000:upper1",
            "KeQueryPerformanceCounter(freq_ptr=null)",
            "WdfRequestRetrieveOutputMemory(req=upper1)=0x00000000",
            "WdfMemoryCopyFromBuffer(mem=upper_mem,off=0,len=50)=0x00000000",
            "WdfRequestSetInformation(req=upper1,info=50)",
            "WdfRequestComplete(req=upper1,status=0x00000000,info=50)",
        ],
        "workitem" => &["WdfWorkItemEnqueue(item=workitem)"],
        "timer3s" => &["WdfTimerStart(timer=timer,due=-30000000)"],
        "noupper" => &["WdfIoQueueRetrieveNextRequest(queue=queue_read)=0x8000001a"],
        other => panic!("rand record with act {other}"),
    };
    head.iter()
        .chain(deletes.iter())
        .map(std::string::ToString::to_string)
        .collect()
}

/// The C `ev` with per-request `SetFailed(attempt_restart)` replaced by completing the upper request
/// with its failure status (HF-B9 + Stage 2 §4: no device restart on single-request buffer error).
fn with_b9_completion(mut ev: Vec<String>) -> Vec<String> {
    let at = ev
        .iter()
        .position(|e| e == "WdfDeviceSetFailed(dev=device,action=attempt_restart)")
        .expect("SetFailed(attempt_restart)");
    ev[at] = format!("WdfRequestComplete(req=upper1,status=0xc0000023,info={INFO_IN})");
    ev
}

struct Outcome {
    ev: Vec<String>,
    completed: Option<(i32, usize)>,
    buf: Vec<u8>,
    state: DeviceSnapshot,
}

/// The raw replay: the record's packet in the read buffer, the rest filled with `tail`, and the
/// record's `Information`.
fn run(r: &Rec, snap: &DeviceSnapshot, tail: u8) -> Outcome {
    let information = usize::try_from(r.num("rinfo")).expect("64-bit ULONG_PTR");
    assert_ne!(information, PADDED_REPORT_LEN, "{}", r.case());
    run_read(r, snap, information, &read_buffer(&r.bytes("in"), tail))
}

/// The record as the data source delivers it, for a `0x31` report of 1 to 139 bytes: the HIDP
/// header and the report's `rinfo` bytes, padded by `AmtPtpBthFilter`, then the 140-byte padded
/// report that HIDCLASS completes the read with (the rest of the buffer filled with 0xFF).
fn padded(r: &Rec) -> Option<Vec<u8>> {
    let rinfo = usize::try_from(r.num("rinfo")).ok()?;
    let packet = r.bytes("in");
    if packet.first() != Some(&REPORT_ID) || !(1..=RAW_REPORT_MAX_LEN).contains(&rinfo) {
        return None;
    }
    let mut payload = vec![0_u8; PADDED_PAYLOAD_LEN];
    payload[0] = HIDP_DATA_INPUT;
    payload[1..=rinfo].copy_from_slice(&read_buffer(&packet, 0)[..rinfo]);
    assert_eq!(
        pad_interrupt_payload(&mut payload, 1 + rinfo),
        Some(PADDED_PAYLOAD_LEN),
        "{}",
        r.case()
    );
    Some(read_buffer(&payload[1..], 0xFF))
}

/// One lower read that completes with `information` bytes of `buffer`.
fn run_read(r: &Rec, snap: &DeviceSnapshot, information: usize, buffer: &[u8]) -> Outcome {
    let state = DeviceState::with(snap);
    let mut m = device();
    m.fw.counter = r.num("freq") as i64;
    let request = (r.get("upper") != "none").then(|| {
        let request = upper(&mut m, r.num("upper") as usize, 0xEE);
        m.fw.parked.push_back(request);
        request
    });
    // A lower read is issued only for a parked upper read (audit R8-6). Without one, the read is
    // issued for an upper read that HIDCLASS then cancels while it is parked.
    let cancelled = request.is_none().then(|| {
        let request = upper(&mut m, 50, 0xEE);
        m.fw.parked.push_back(request);
        request
    });
    assert_eq!(
        issue_lower_read(&mut m, &state),
        LowerRead::Issued(Issued::Sent),
        "{}",
        r.case()
    );
    if cancelled.is_some() {
        assert_eq!(m.framework_cancels_parked(), cancelled);
    }
    let _issue = m.take_calls();
    let _completion = complete_read(&mut m, &state, 1, STATUS_SUCCESS, information, buffer);
    let (completed, buf) = match request {
        Some(request) => (completed(&m, request), m.fw.uppers[&request].output.clone()),
        None => (None, Vec::new()),
    };
    Outcome {
        ev: port_calls(&m.fw.calls),
        completed,
        buf,
        state: state.snapshot(),
    }
}

/// Independent Step 2 specification for frame-0 Magic Trackpad 2 report encoding.
fn expected_frame0_mt2_report(packet: &[u8], rinfo: usize) -> [u8; PTP_REPORT_LEN] {
    let mut report = [0_u8; PTP_REPORT_LEN];
    report[0] = 0x05;
    let byte_at = |base: Option<usize>, off: usize| -> u8 {
        base.and_then(|b| b.checked_add(off))
            .and_then(|i| (i < rinfo).then(|| packet.get(i).copied().unwrap_or(0)))
            .unwrap_or(0)
    };
    report[49] = byte_at(Some(BUTTON), 0) & 1;

    let raw_count = rinfo
        .checked_sub(HEADER)
        .map_or(0, |p| p / FINGER)
        .min(usize::from(MAX_FINGERS));
    let first = Some(HEADER);
    let signed13 = |bits: u32| (bits & 0xfff) as i32 - (bits & 0x1000) as i32;
    let mut seen_ids = 0_u16;
    let mut count = 0_usize;

    for i in 0..raw_count {
        let base = first.and_then(|f| f.checked_add(i.checked_mul(FINGER)?));
        let mut rec = [0_u8; 9];
        for (j, b) in rec.iter_mut().enumerate() {
            *b = byte_at(base, j);
        }
        let coords = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let x = signed13(coords).saturating_sub(X_MIN).clamp(0, 7612) as u16;
        let y = (-signed13(coords >> 13))
            .saturating_sub(Y_MIN)
            .clamp(0, 5065) as u16;
        let tip = rec[4] > 0;
        let conf = rec[5] <= 172;
        let id = u32::from(rec[8] & 0x0f);
        if !tip || (seen_ids & (1 << id)) != 0 || count >= 5 {
            continue;
        }
        seen_ids |= 1 << id;
        let off = 1 + 9 * count;
        report[off] = u8::from(conf) | 0x02;
        report[off + 1..off + 5].copy_from_slice(&id.to_le_bytes());
        report[off + 5..off + 7].copy_from_slice(&x.to_le_bytes());
        report[off + 7..off + 9].copy_from_slice(&y.to_le_bytes());
        count += 1;
    }
    report[48] = count as u8;
    report
}

/// Replays `file`: `total` records in the buckets of `acts`, and `exact_c` complete reports compared
/// byte for byte with C's (the others differ from C only by the Step 2 fixes, and are compared with
/// the spec model).
fn replay(
    file: &str,
    fam: &str,
    total: usize,
    exact_c: usize,
    acts: &[(&str, usize)],
    padded_acts: &[(&str, usize)],
) {
    let recs = load(file);
    assert_eq!(recs.len(), total);
    let mut tally = Tally::default();
    let mut padded_tally = Tally::default();
    let (mut undef_records, mut ub_records, mut exact_c_matches) = (0, 0, 0);
    for r in &recs {
        assert_eq!(r.get("fam"), fam);
        let layout = ["hdr", "fsz", "fdelta", "bdelta", "xmin", "ymin"].map(|key| r.num(key));
        let bluetooth = [HEADER, FINGER, 0, BUTTON].map(|v| v as i128);
        assert_eq!(layout[..4], bluetooth, "{}", r.case());
        assert_eq!(layout[4..], [X_MIN.into(), Y_MIN.into()], "{}", r.case());
        if r.num("vid") != 0x004C {
            assert_eq!(r.get("act"), "setfailed_norestart", "{}", r.case());
            tally.add(REMOVED_VENDOR);
            continue;
        }
        let mut snap = started();
        snap.qpc_frequency = r.num("last_in") as i64;

        // The 1024-byte lookaside buffer after `in` is filled with 0x00 and then 0xFF: the port must
        // read nothing past `in` (README 3.1), so both runs must agree.
        let a = run(r, &snap, 0x00);
        let b = run(r, &snap, 0xFF);
        assert_eq!(a.ev, b.ev, "{}", r.case());
        assert_eq!(a.buf, b.buf, "{}: read past `in`", r.case());
        assert_eq!(a.state, b.state);

        let (act, p3) = port_act(r, r.get("act"));
        let c_ev = if p3.is_some() {
            ev_for_act(act)
        } else if r.get("kind") == "edge" {
            events(r)
        } else {
            ev_for_act(act)
        };
        let expected_ev = match act {
            "outmem_fail" | "copy_fail" => with_b9_completion(c_ev),
            _ => c_ev,
        };
        assert_eq!(a.ev, c_calls(&expected_ev), "{}", r.case());
        if let Some(buffer) = padded(r) {
            let c = run_read(r, &snap, PADDED_REPORT_LEN, &buffer);
            assert_eq!(c.ev, a.ev, "{}: padded", r.case());
            assert_eq!(c.completed, a.completed, "{}: padded", r.case());
            assert_eq!(c.buf, a.buf, "{}: padded", r.case());
            assert_eq!(c.state, a.state, "{}: padded", r.case());
            padded_tally.add(act);
        }

        // Upper request outcome.
        match act {
            "complete" => {
                let (s, info) = a.completed.expect("completed");
                assert_eq!(st(s), r.get("status"), "{}", r.case());
                assert_eq!(info as i128, r.num("info"), "{}", r.case());
                let packet = r.bytes("in");
                let rinfo = usize::try_from(r.num("rinfo")).expect("rinfo");
                let expected = expected_frame0_mt2_report(&packet, rinfo);
                assert_eq!(a.buf[..PTP_REPORT_LEN], expected, "{}", r.case());
                assert!(a.buf[50..].iter().all(|&x| x == 0xEE), "{}", r.case());
                // Where the Step 2 fixes change nothing, the report is C's, with ScanTime 0 (each
                // record starts a reporting session).
                let mut c_out = r.bytes("out");
                c_out[PTP_REPORT_SCAN_TIME_OFFSET..PTP_REPORT_SCAN_TIME_OFFSET + 2].fill(0);
                if c_out[..] == expected[..] {
                    assert_eq!(a.buf[..PTP_REPORT_LEN], c_out[..], "{}", r.case());
                    exact_c_matches += 1;
                }
                if r.get("undef").bytes().any(|c| c != b'0') {
                    undef_records += 1;
                }
            }
            "outmem_fail" | "copy_fail" => {
                // C leaks the request (status=-); P2 completes it with the failure status, Information
                // untouched, nothing copied.
                assert_eq!(r.get("status"), "-");
                assert_eq!(a.completed, Some((0xC000_0023_u32 as i32, INFO_IN)));
                assert!(a.buf.iter().all(|&x| x == 0xEE));
            }
            _ => {
                if p3.is_none() {
                    assert_eq!(r.get("status"), "-");
                }
                assert!(a.completed.is_none(), "{}", r.case());
                assert!(a.buf.iter().all(|&x| x == 0xEE));
            }
        }
        if r.opt("ub") == Some("int_min_neg") {
            ub_records += 1;
        }

        assert_eq!(a.state, snap, "{}", r.case());

        tally.add(match (p3, act) {
            (Some(bucket), _) => bucket,
            (None, "outmem_fail") => OUTMEM_P2,
            (None, "copy_fail") => COPY_P2,
            (None, other) => other,
        });
    }
    let n = tally.assert_counts(acts);
    assert_eq!(n, total);
    assert_eq!(
        exact_c_matches, exact_c,
        "{file}: reports compared byte for byte with C"
    );
    let _padded = padded_tally.assert_counts(padded_acts);
    println!(
        "{file}: {n} records, {undef_records} with uninitialised C bytes compared as zero, {ub_records} with ub=int_min_neg"
    );
    assert!(undef_records > 0 && ub_records > 0);
}

#[test]
fn replay_input_bt() {
    replay(
        "input_bt.txt",
        "BT",
        1653,
        236,
        &[
            ("complete", 1197),
            ("timer3s", 226),
            (REMOVED_VENDOR, 30),
            ("noupper", 26),
            ("workitem", 13),
            (OUTMEM_P2, 1),
            (COPY_P2, 1),
            (OVERSIZE_P3, 47),
            (OTHER_REPORT_P3, 112),
        ],
        &[
            ("complete", 1197),
            ("timer3s", 158),
            ("noupper", 26),
            ("outmem_fail", 1),
            ("copy_fail", 1),
        ],
    );
}

#[test]
fn lower_read_scan_time_uses_counter_instead_of_frequency() {
    let mut snap = started();
    snap.qpc_frequency = 24_000_000;
    let state = DeviceState::with(&snap);
    let mut m = device();
    let buffer = read_buffer(&[0x31, 0, 0, 0], 0);
    for (read, (counter, expected)) in [(100_000, 0_u16), (102_400, 1), (716_800, 257)]
        .into_iter()
        .enumerate()
    {
        m.fw.counter = counter;
        let req = upper(&mut m, PTP_REPORT_LEN, 0xEE);
        m.fw.parked.push_back(req);
        assert_eq!(
            issue_lower_read(&mut m, &state),
            LowerRead::Issued(Issued::Sent)
        );
        let _completion =
            complete_read(&mut m, &state, read as u32 + 1, STATUS_SUCCESS, 4, &buffer);
        assert_eq!(completed(&m, req), Some((0, PTP_REPORT_LEN)));
        let offset = PTP_REPORT_SCAN_TIME_OFFSET;
        assert_eq!(
            m.fw.uppers[&req].output[offset..offset + 2],
            expected.to_le_bytes()
        );
    }
}
