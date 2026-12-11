//! Replays `fixtures/wire.txt`: the mode-switch `SET_FEATURE` and the start / resume / timer /
//! PnP-restart sequences that send it, with fault injection.
//!
//! The records run the driver's own callbacks (`amtptp_usb_bt::bluetooth::io`) on the recording
//! framework model; the framework calls are compared, in order, with the ones C made
//! (`common::calls`).
//!
//! The mode switch is one synchronous `IOCTL_HID_SET_FEATURE` to the data source, with the report as
//! its input. C built a request for the PDO in up to six calls, around a 32-byte `HID_XFER_PACKET`.
//! So:
//! - the record's report ID, report length and report bytes are checked against what the port sent;
//!   the C packet layout (`rb_off`, `raw32`, the minidriver IOCTL and its flags) no longer exists;
//! - a fault in a step of C's sequence that the port does not have (`req_create`, `mem_prealloc`,
//!   `format`, `irp_null`) is injected as the status of the port's one request, which then fails
//!   the same way. C sent nothing there; the port's request was sent and failed.
//!
//! Three C behaviours are fixed (P3), and the replay derives the corrected expectation from the record:
//! - HF-B13: a mode switch whose request the lower driver failed is a failed mode switch
//!   (`send_true_status_fail`: C took a `TRUE` send for success);
//! - the recovery timer works only on a device in D0, does nothing but the backlog for a configured
//!   device, and no longer issues a lower read after a failed mode switch (`timer-*`; HF-B12);
//! - HF-B30: C's `PrepareHardware` zeroed the IDs, which the port does not have, so a PnP restart
//!   behaves like a resume (`pnp-restart-*`), except that it also turns both selective-reporting
//!   switches back on.
//!
//! Two `SelfManagedIoRestart` records (`restart-*-send_true_status_fail`) start configured. The
//! port's `D0Exit` clears `DeviceConfigured` and a restart always follows one, so they run from the
//! same state unconfigured and end unconfigured; C kept the flag it had (HF-B12).
//!
//! The start changed with the data source (the HIDCLASS detour is gone, `amtptp_usb_bt::bluetooth::bth`):
//! the mode switch is sent when the source opens. A start record is replayed as init + the source's
//! opening (`open_source`) and expects the C sequence without the detour and the attribute query,
//! and a restart before the source opened does nothing.
//!
//! The device's identity is static, the Bluetooth Magic Trackpad 2: the records of any other identity
//! (the USB transport, a non-Apple vendor, another product ID), whose mode switch or failure C chose
//! by the IDs it read, are counted as removed.

use super::common;
use super::model::{device, pending_reads, source_opens};

use amtptp_core::hid::status::{NtStatus, STATUS_UNSUCCESSFUL};
use amtptp_usb_bt::bluetooth::DeviceState;
use amtptp_usb_bt::bluetooth::io::{
    configure_multitouch, d0_entry, d0_exit, prepare_hardware, recovery_timer,
    self_managed_io_init, self_managed_io_restart,
};
use common::*;

const TOTAL: usize = 65;
const EXACT: &str = "exact";
const FAULT: &str = "fault-injected sequence (fault = README 5 status)";
const FAULT_BEFORE_SEND: &str =
    "fault in a step the port does not have: the status of its one SET_FEATURE";
const P3_SEND_STATUS: &str = "P3 HF-B13: a sent mode switch the lower driver failed";
const P3_TIMER: &str = "P3: recovery timer gated to D0, no read after a failed switch";
const P3_PNP_RESTART: &str = "P3 HF-B30: a PnP restart is a resume (C zeroed the IDs)";
const SOURCE_START: &str =
    "data source: Bluetooth start = init + source opened (no detour, no attribute query)";
const REMOVED_IDENTITY: &str =
    "removed: a device other than the Bluetooth Magic Trackpad 2 (the identity is static now)";
const SOURCE_RESTART: &str = "data source: restart before the source opened does nothing";

/// A fault in a step of C's mode switch before its send, which the port does not have.
fn is_before_send(fault: &str) -> bool {
    matches!(fault, "req_create" | "mem_prealloc" | "format" | "irp_null")
}

/// The status the lower driver completes the port's mode switch with, for the fault of a record:
/// the status C's failing step had (README 5).
fn mode_switch_status(fault: &str) -> NtStatus {
    match fault {
        "none" => 0,
        "send_false" => SEND_FAIL,
        "req_create" | "mem_prealloc" => RESOURCE_FAIL,
        "format" => FORMAT_FAIL,
        "irp_null" => STATUS_UNSUCCESSFUL,
        "send_true_status_fail" => TRUE_STATUS_FAIL,
        other => panic!("unknown fault {other}"),
    }
}

/// What the port must do for one record.
struct Expected<'a> {
    ret: String,
    /// C's events, as the port is expected to make them.
    events: Vec<String>,
    st_out: String,
    /// C's `sent` (mode switches sent), when the expectation is the record's own.
    c_sent: Option<i128>,
    /// Lower reads this record issues (the C value is the accumulated `lower_reads_pending`).
    new_reads: Option<usize>,
    bucket: &'static str,
    /// The record whose `payload` / `xfer_*` fields describe the last mode switch.
    send_record: &'a Rec,
}

/// Replaces the `key:value` entry of a state string.
fn with_state(state: &str, key: &str, value: &str) -> String {
    state
        .split(',')
        .map(|pair| match pair.split_once(':') {
            Some((k, _)) if k == key => format!("{k}:{value}"),
            _ => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn state_value<'a>(state: &'a str, key: &str) -> &'a str {
    state
        .split(',')
        .find_map(|pair| pair.strip_prefix(&format!("{key}:")))
        .unwrap_or_else(|| panic!("{key} in {state}"))
}

/// The 2 s recovery timer, in the oracle's notation.
const TIMER_START: &str = "WdfTimerStart(timer=timer,due=-20000000)";

fn expected<'a>(r: &'a Rec, recs: &'a [Rec]) -> Expected<'a> {
    let case = r.case();
    let fault = r.opt("fault").unwrap_or("none");
    let c_events = events(r);
    let exact = Expected {
        ret: r.get("ret").to_owned(),
        events: c_events.clone(),
        st_out: r.get("st_out").to_owned(),
        c_sent: Some(r.num("sent")),
        new_reads: None,
        bucket: match fault {
            "none" => EXACT,
            f if is_before_send(f) => FAULT_BEFORE_SEND,
            _ => FAULT,
        },
        send_record: r,
    };
    if case.starts_with("timer-") {
        let st_in = r.get("st_in");
        let (events, st_out) = if state_value(st_in, "cfg") == "1" {
            // Configured: only the backlog, and nothing is parked.
            (Vec::new(), st_in.to_owned())
        } else {
            // The failed mode switch re-arms the timer; C then issued a lower read anyway.
            let read_starts = c_events
                .iter()
                .position(|e| e.starts_with("WdfRequestCreate(ctx=WORKER_REQUEST_CONTEXT"))
                .expect("C issued a lower read");
            (c_events[..read_starts].to_vec(), r.get("st_out").to_owned())
        };
        return Expected {
            ret: "-".into(),
            events,
            st_out,
            c_sent: None,
            new_reads: Some(0),
            bucket: P3_TIMER,
            send_record: r,
        };
    }
    if let Some(cfg) = case.strip_prefix("pnp-restart-") {
        let resume = recs
            .iter()
            .find(|x| x.case() == format!("resume-{cfg}"))
            .expect("matching resume record");
        assert_eq!(
            resume.get("st_in"),
            r.get("st_in"),
            "{case}: same start state"
        );
        // PrepareHardware also restores input mode and both selective-reporting switches to on.
        let st_out = with_state(
            &with_state(
                &with_state(resume.get("st_out"), "inp_on", "1"),
                "touch",
                "1",
            ),
            "btn",
            "1",
        );
        return Expected {
            ret: resume.get("ret").to_owned(),
            events: events(resume),
            st_out,
            c_sent: Some(resume.num("sent")),
            new_reads: Some(0),
            bucket: P3_PNP_RESTART,
            send_record: resume,
        };
    }
    if fault == "send_true_status_fail" {
        if case.starts_with("cfg-") {
            return Expected {
                ret: st(TRUE_STATUS_FAIL),
                bucket: P3_SEND_STATUS,
                ..exact
            };
        }
        // SelfManagedIoInit/Restart: the failed switch arms the timer instead of configuring the device.
        // A restart follows the port's D0Exit, which cleared `DeviceConfigured`.
        let mut events = c_events;
        let qpc = events
            .iter()
            .position(|e| e == "KeQueryPerformanceCounter(freq_ptr=nonnull)")
            .expect("C configured the device");
        TIMER_START.clone_into(&mut events[qpc]);
        let st_in = r.get("st_in");
        let cfg = if r.get("op") == "PtpFilterSelfManagedIoRestart" {
            "0"
        } else {
            state_value(st_in, "cfg")
        };
        let st_out = with_state(
            &with_state(r.get("st_out"), "cfg", cfg),
            "last",
            state_value(st_in, "last"),
        );
        return Expected {
            ret: st(0),
            events,
            st_out,
            bucket: P3_SEND_STATUS,
            ..exact
        };
    }
    exact
}

#[test]
fn replay_wire() {
    let recs = load("wire.txt");
    assert_eq!(recs.len(), TOTAL);
    let mut tally = Tally::default();
    // start-X, resume-X, timer-X and pnp-restart-X run in that order on one device per
    // configuration, so `lower_reads_pending` accumulates within those groups.
    let mut pending_by_cfg: Vec<(String, usize)> = Vec::new();
    for r in &recs {
        let case = r.case();
        let op = r.get("op");
        let fault = r.opt("fault").unwrap_or("none");
        if !is_bluetooth_trackpad(r) {
            tally.add(REMOVED_IDENTITY);
            continue;
        }
        let mut want = expected(r, &recs);
        if op == "PtpFilterSelfManagedIoInit" {
            // C: IoGetLowerDeviceObject, WdfDeviceGetIoTarget, ObfDereferenceObject, then the attribute
            // query; the rest (the mode switch and what follows) is unchanged.
            let attributes = want
                .events
                .iter()
                .position(|e| e.starts_with("WdfIoTargetSendInternalIoctlSynchronously("))
                .expect("C queried the attributes");
            want.events.drain(..=attributes);
            want.bucket = SOURCE_START;
        }
        if case == "restart-without-detour" {
            want = Expected {
                ret: st(0),
                events: Vec::new(),
                st_out: r.get("st_in").to_owned(),
                c_sent: Some(0),
                new_reads: Some(0),
                bucket: SOURCE_RESTART,
                send_record: r,
            };
        }
        let mut snap_in = parse_state(r.get("st_in"));
        if op == "PtpFilterSelfManagedIoRestart" {
            // A restart follows a D0Exit, which clears `DeviceConfigured` (see the module docs).
            snap_in.device_configured = false;
        }
        let state = DeviceState::with(&snap_in);
        let mut m = device();
        m.ext.mode_switch_status = mode_switch_status(fault);
        let group = ["start-", "resume-", "timer-", "pnp-restart-"]
            .iter()
            .find_map(|p| case.strip_prefix(p))
            .filter(|cfg| *cfg == "bt")
            .map(str::to_owned);
        let before = group
            .as_ref()
            .and_then(|g| pending_by_cfg.iter().find(|(c, _)| c == g))
            .map_or(0, |(_, n)| *n);

        // Every record but D0Exit-first ones runs on a device in D0 (the C model has no D0 state).
        let ret = match op {
            "PtpFilterSelfManagedIoInit" => {
                assert_eq!(d0_entry(&state), 0);
                let ret = self_managed_io_init(&mut m, &state);
                source_opens(&mut m, &state);
                Some(ret)
            }
            "PtpFilterSelfManagedIoRestart" => {
                assert_eq!(d0_entry(&state), 0);
                Some(self_managed_io_restart(&mut m, &state))
            }
            "PtpFilterRecoveryTimerCallback" => {
                assert_eq!(d0_entry(&state), 0);
                recovery_timer(&mut m, &state);
                None
            }
            "PtpFilterConfigureMultiTouch" => Some(configure_multitouch(&mut m)),
            "PtpFilterDeviceD0Exit+PtpFilterDeviceD0Entry+PtpFilterSelfManagedIoRestart" => {
                assert_eq!(d0_exit(&mut m, &state).status, 0);
                assert_eq!(d0_entry(&state), 0);
                Some(self_managed_io_restart(&mut m, &state))
            }
            "PtpFilterDeviceD0Exit+PtpFilterPrepareHardware+PtpFilterDeviceD0Entry+PtpFilterSelfManagedIoRestart" =>
            {
                assert_eq!(d0_exit(&mut m, &state).status, 0);
                assert_eq!(prepare_hardware(&mut m, &state), 0);
                assert_eq!(d0_entry(&state), 0);
                Some(self_managed_io_restart(&mut m, &state))
            }
            other => panic!("{case}: unknown op {other}"),
        };
        match ret {
            Some(s) => assert_eq!(st(s), want.ret, "{case}"),
            None => assert_eq!(want.ret, "-"),
        }
        let want_calls = c_calls(&want.events);
        assert_eq!(port_calls(&m.fw.calls), want_calls, "{case}");
        assert_eq!(state.snapshot(), parse_state(&want.st_out), "{case}");

        // The mode switches: one request each, also where C failed before its send.
        let switches = want_calls.iter().filter(|c| *c == MODE_SWITCH).count();
        assert_eq!(m.ext.mode_switches.len(), switches, "{case}");
        if let Some(c_sent) = want.c_sent {
            let c_switches = if is_before_send(fault) { 0 } else { switches };
            assert_eq!(c_sent, c_switches as i128, "{case}: C's sends");
        }
        if let (Some(sent), Some(payload)) =
            (m.ext.mode_switches.last(), want.send_record.opt("payload"))
        {
            let r = want.send_record;
            assert_eq!(
                sent.payload,
                r.bytes("payload").as_slice(),
                "{case}: {payload}"
            );
            if r.opt("xfer_id").is_some() {
                assert_eq!(i128::from(sent.report_id), r.num("xfer_id"), "{case}");
                assert_eq!(sent.payload.len() as i128, r.num("xfer_len"), "{case}");
            }
        }

        let issued = pending_reads(&m).len();
        match want.new_reads {
            Some(n) => assert_eq!(issued, n, "{case}: lower reads issued"),
            None => {
                if let Some(v) = r.opt("lower_reads_pending") {
                    assert_eq!((before + issued) as i128, num(v), "{case}");
                }
            }
        }
        if let Some(g) = group {
            let total = before + issued;
            match pending_by_cfg.iter_mut().find(|(c, _)| *c == g) {
                Some(e) => e.1 = total,
                None => pending_by_cfg.push((g, total)),
            }
        }
        tally.add(want.bucket);
    }
    let total = tally.assert_counts(&[
        (EXACT, 2),
        (FAULT, 2),
        (FAULT_BEFORE_SEND, 6),
        (P3_SEND_STATUS, 2),
        (P3_TIMER, 5),
        (P3_PNP_RESTART, 1),
        (SOURCE_START, 5),
        (REMOVED_IDENTITY, 41),
        (SOURCE_RESTART, 1),
    ]);
    assert_eq!(total, TOTAL);
}
