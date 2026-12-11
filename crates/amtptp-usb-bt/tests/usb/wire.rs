//! Replays `tests/usb/fixtures/wire.txt` (240 records = lifecycle steps of 42 scenarios): `DriverEntry`,
//! `DeviceAdd`, `PrepareHardware`, `D0Entry`, `D0Exit`, cleanup, with failure injection, the WDF call order and
//! the control-transfer wire bytes.
//!
//! `PrepareHardware` / `D0Entry` / `D0Exit` run through the core (`lifecycle::*`) over the fake WDF USB side;
//! status, context, wire bytes and (normalized) WDF call order are compared. `DriverEntry` and `DeviceAdd` are
//! WDF configuration sequences of the driver crate, which no host test runs; for them only the injected
//! framework status and the initial context are asserted.
//!
//! Two scenarios fail the C driver's per-transfer `WdfMemoryCreate` (B4). The port has no such
//! allocation (it keeps one transfer buffer), so they are not replayed.

use super::common;

use std::collections::BTreeMap;

use super::fake::{FakeHw, normalize_ops};
use super::model::Usb;
use amtptp_core::hid::status::STATUS_INVALID_DEVICE_STATE;
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::state::DeviceState;
use common::{Record, Tally, hex, in_c_table, load, num, status, status_str};

/// P3 fix of B10: the `D0Exit` wellspring-OFF transfer failed, which C returned from the callback; the port
/// returns `STATUS_SUCCESS` (the transfer status itself still matches the C return value).
const P3_D0_EXIT_BEST_EFFORT: &str = "p3_fixed/d0_exit_best_effort_B10";
/// KM-B11 / KM-X9: the `D0Entry` mode switch failed. As in C, `D0Entry` still samples QPC, starts the
/// reader and succeeds; the port then also starts its mode-retry timer (`timer_start:mode_retry`, a call
/// only the port makes).
const PORT_D0_ENTRY_MODE_RETRY: &str = "port_only/d0_entry_mode_retry_X9";
/// The call only the port makes after a failed `D0Entry` mode switch.
const MODE_RETRY_TIMER_START: &str = "timer_start:mode_retry";
/// The scenarios that fail the transfer-buffer allocation the port does not have, with their record
/// counts.
const RETIRED_ALLOCATION: [(&str, usize); 2] =
    [("d0entry-memcreate-fail", 6), ("d0exit-memcreate-fail", 9)];
const RETIRED_B4: &str = "retired/c_transfer_allocation_B4";

struct Scenario {
    state: Option<DeviceState>,
    hw: FakeHw,
    inputq: bool,
    prepare_calls: usize,
    stale_pipe_note: bool,
}

fn ctx_string(s: &Scenario) -> String {
    let Some(state) = &s.state else {
        return "none".to_owned();
    };
    let snap = state.snapshot();
    let cfg = match snap.config_index {
        None => "none".to_owned(),
        Some(_) => format!("0x{:04x}", state.config().identification),
    };
    let pipe = snap.interrupt_pipe.map_or(-1, i32::from);
    format!(
        "vid:0x{:04x},pid:0x{:04x},bcd:0x{:04x},cfg:{cfg},wsm:{},ptpinputon:0,touch:{},button:{},\
         lrt:{},traits:0x{:08x},usbdev:{},pipe:{pipe},iface:{},inputq:{}",
        snap.ids.vendor_id,
        snap.ids.product_id,
        snap.ids.bcd_device,
        u8::from(snap.wellspring_mode_on),
        u8::from(snap.report_touch),
        u8::from(snap.report_button),
        snap.qpc_frequency,
        snap.usb_device_traits,
        u8::from(snap.usb_device_created),
        u8::from(s.hw.iface),
        u8::from(s.inputq),
    )
}

/// `DeviceAdd` is the driver crate's. The harness applies its effect on the scenario (the context
/// exists, `InputQueue` exists) and returns the framework failure the record injects.
fn device_add(s: &mut Scenario) -> i32 {
    let inj = |p: &str| s.hw.inject.get(p).copied();
    if let Some(st) = inj("device_create") {
        return st;
    }
    let state = DeviceState::new(); // WDF zero-initializes the context
    state.on_device_create();
    s.state = Some(state);
    if let Some(st) = inj("queue_default").or_else(|| inj("queue_input")) {
        return st;
    }
    s.inputq = true;
    0
}

fn is_directive(call: &str) -> bool {
    matches!(
        call,
        "harness_inject"
            | "harness_pipes"
            | "harness_descriptor"
            | "harness_ctl_read_response"
            | "note"
    )
}

fn run_directive(s: &mut Scenario, id: &str, call: &str, arg: &str) -> &'static str {
    match call {
        "harness_inject" => {
            let (point, st) = arg.split_once(':').expect("inject");
            s.hw.set_inject(point, status(st));
            "harness_directive"
        }
        "harness_pipes" => {
            s.hw.pipes = if arg == "none" {
                Vec::new()
            } else {
                arg.split(',')
                    .map(|p| {
                        let (t, ep) = p.split_once('/').expect("pipe");
                        (num(t) as u8, num(ep) as u8)
                    })
                    .collect()
            };
            "harness_directive"
        }
        "harness_descriptor" => {
            let (vid, pid) = arg.split_once(':').expect("vid:pid");
            s.hw.ids.vendor_id = u16::from_str_radix(vid, 16).expect("vid");
            s.hw.ids.product_id = u16::from_str_radix(pid, 16).expect("pid");
            "harness_directive"
        }
        "harness_ctl_read_response" => {
            s.hw.ctl_read_response = hex(arg);
            "harness_directive"
        }
        "note" => {
            let tags = arg.strip_prefix("tags:").expect("note tags");
            for t in tags.split(',') {
                assert!(
                    ["c_bugcheck_B4", "c_pool_overrun_B3", "c_stale_handle_B20"].contains(&t),
                    "{id}: unknown note tag {t}"
                );
            }
            "harness_note"
        }
        other => panic!("{id}: unknown directive {other}"),
    }
}

fn step(s: &mut Scenario, r: &Record) -> &'static str {
    let id = r.id();
    let arg = r.req("arg");
    let call = r.req("call");
    if is_directive(call) {
        return run_directive(s, &id, call, arg);
    }

    let expected_status = r.req("status");
    let expected_ops = normalize_ops(r.req("ops"));
    let bucket = match call {
        "driver_entry" => {
            // WdfDriverCreate with the cleanup callback; its status is the framework's.
            let st = s.hw.inject.get("driver_create").copied().unwrap_or(0);
            assert_eq!(status_str(st), expected_status, "{id}");
            assert_eq!(r.req("ctx_out"), "none", "{id}");
            let drv = r.req("ops");
            assert!(
                drv.starts_with("drvcreate:")
                    && drv.contains("devadd=1,unload=0,initflags=0x00000000")
                    && drv.contains("cleanup=1"),
                "{id}: driver config"
            );
            "framework/driver_entry"
        }
        "device_add" => {
            let st = device_add(s);
            if s.hw.inject.contains_key("device_interface") {
                assert_eq!(st, 0, "{id}: retired interface registration");
                assert!(s.inputq);
                return "framework/device_add";
            }
            assert_eq!(status_str(st), expected_status, "{id}");
            "framework/device_add"
        }
        "prepare_hardware" => {
            s.prepare_calls += 1;
            let state = s.state.as_ref().expect("context");
            let st = lifecycle::prepare_hardware(state, &mut s.hw);
            let (ops, wire) = s.hw.take_logs();
            assert_eq!(wire, r.req("wire"), "{id}");
            // Stage 2 §2 sets NumPendingReads = 1 to guarantee hardware-order interrupt delivery.
            let expected_ops: Vec<String> = expected_ops
                .into_iter()
                .map(|op| {
                    if op.starts_with("pipe_config_cont_reader:") {
                        op.replacen("npending=0", "npending=1", 1)
                    } else {
                        op
                    }
                })
                .collect();
            if s.stale_pipe_note && s.prepare_calls == 2 {
                // B20 (P2): C keeps the stale (deleted) pipe handle and succeeds; the port resets the
                // pipe and fails with STATUS_INVALID_DEVICE_STATE without configuring a reader.
                assert_eq!(expected_status, "0x00000000", "{id}: C record");
                assert_eq!(st, STATUS_INVALID_DEVICE_STATE, "{id}");
                assert_eq!(state.interrupt_pipe(), None, "{id}");
                let c_ops: Vec<String> = expected_ops
                    .into_iter()
                    .filter(|o| !o.starts_with("pipe_config_cont_reader"))
                    .collect();
                assert_eq!(ops, c_ops, "{id}: ops");
                let c_ctx = r.req("ctx_out").replace("pipe:0", "pipe:-1");
                assert_eq!(ctx_string(s), c_ctx, "{id}: ctx");
                return "p2_fixed/c_stale_handle_B20";
            }
            if id.starts_with("fail-cont-reader-masked#") {
                // B9 (P3): C masked the failed reader configuration and succeeded; the port returns it.
                assert_eq!(expected_status, "0x00000000", "{id}: C record");
                assert_eq!(status_str(st), "0xc0000206", "{id}");
                assert_eq!(ops, expected_ops, "{id}: ops");
                let mut expected = r.req("ctx_out").to_owned();
                if let Some(state) = &s.state
                    && !in_c_table(state.config())
                {
                    expected = expected.replace(
                        "cfg:0xffff",
                        &format!("cfg:0x{:04x}", state.config().identification),
                    );
                }
                assert_eq!(ctx_string(s), expected, "{id}: ctx_out");
                return "p3_fixed/reader_error_returned";
            }
            if id.starts_with("pipes-int-out-first#") {
                // P3: C configured the reader on the interrupt OUT pipe 0; the port skips it and takes the
                // interrupt IN pipe 1.
                assert_eq!(status_str(st), expected_status, "{id}");
                let c_reader = expected_ops.last().expect("reader configuration").clone();
                assert!(
                    c_reader.starts_with("pipe_config_cont_reader:pipe=0,"),
                    "{id}"
                );
                let mut port_ops = expected_ops[..expected_ops.len() - 1].to_vec();
                port_ops.push("usbif_get_pipe:idx=1".to_owned());
                port_ops.push("pipe_no_max_pkt_check:pipe=1".to_owned());
                port_ops.push(c_reader.replacen("pipe=0,", "pipe=1,", 1));
                assert_eq!(ops, port_ops, "{id}: ops");
                assert_eq!(
                    ctx_string(s),
                    r.req("ctx_out").replace("pipe:0", "pipe:1"),
                    "{id}: ctx_out"
                );
                return "p3_fixed/interrupt_in_pipe";
            }
            assert_eq!(status_str(st), expected_status, "{id}");
            assert_eq!(ops, expected_ops, "{id}: ops");
            "driver/prepare_hardware"
        }
        "d0_entry" | "d0_exit" => {
            let state = s.state.as_ref().expect("context");
            // D0Exit: C returned the mode-switch status (B10); the port returns SUCCESS and reports that
            // status separately. Compare it with the C return value.
            let (st, d0_exit_failed_in_c) = if call == "d0_entry" {
                (
                    lifecycle::d0_entry(state, &mut s.hw, &mut Usb::default()),
                    false,
                )
            } else {
                let outcome = lifecycle::d0_exit(state, &mut s.hw, &mut Usb::default());
                let failed = outcome.mode_switch_status != 0;
                (outcome.mode_switch_status, failed)
            };
            let (mut ops, wire) = s.hw.take_logs();
            assert_eq!(wire, r.req("wire"), "{id}: wire");
            // KM-X9: after a failed mode switch the port also starts the mode-retry timer, its own
            // call, last.
            let retried =
                call == "d0_entry" && ops.last().is_some_and(|op| op == MODE_RETRY_TIMER_START);
            if retried {
                ops.pop();
            }
            assert_eq!(status_str(st), expected_status, "{id}");
            assert_eq!(ops, expected_ops, "{id}: ops");
            if retried {
                PORT_D0_ENTRY_MODE_RETRY
            } else if d0_exit_failed_in_c {
                P3_D0_EXIT_BEST_EFFORT
            } else if call == "d0_entry" {
                "driver/d0_entry"
            } else {
                "driver/d0_exit"
            }
        }
        "driver_context_cleanup" => {
            // Trace cleanup only: no WDF call, no context change.
            assert_eq!(expected_status, "-", "{id}");
            assert!(expected_ops.is_empty(), "{id}");
            "driver/cleanup_noop"
        }
        other => panic!("{id}: unknown call {other}"),
    };
    let mut expected = r.req("ctx_out").to_owned();
    if let Some(state) = &s.state
        && !in_c_table(state.config())
    {
        expected = expected.replace(
            "cfg:0xffff",
            &format!("cfg:0x{:04x}", state.config().identification),
        );
    }
    if bucket == P3_D0_EXIT_BEST_EFFORT {
        // KM-X10: C kept `IsWellspringModeOn` after the failed OFF transfer; the port records the
        // mode as unknown, which the context shows as off.
        expected = expected.replace(",wsm:1,", ",wsm:0,");
    }
    assert_eq!(ctx_string(s), expected, "{id}: ctx_out");
    bucket
}

#[test]
fn wire_fixture() {
    let records = load("wire.txt");
    let mut scenarios: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
    for r in &records {
        scenarios
            .entry(r.req("scenario").to_owned())
            .or_default()
            .push(r);
    }
    assert_eq!(scenarios.len(), 42);
    let mut tally = Tally::default();
    for (name, steps) in &scenarios {
        for (i, r) in steps.iter().enumerate() {
            assert_eq!(num(r.req("step")) as usize, i + 1, "{name}: step order");
        }
        if let Some((_, records)) = RETIRED_ALLOCATION
            .iter()
            .find(|(retired, _)| retired == name)
        {
            assert_eq!(steps.len(), *records, "{name}");
            for _ in steps {
                tally.add(RETIRED_B4);
            }
            continue;
        }
        let pid = name
            .strip_prefix("std-")
            .map_or(0x027a, |p| u16::from_str_radix(p, 16).expect("pid"));
        let mut s = Scenario {
            state: None,
            hw: FakeHw::new(pid),
            inputq: false,
            prepare_calls: 0,
            stale_pipe_note: steps
                .iter()
                .any(|r| r.req("call") == "note" && r.req("arg").contains("c_stale_handle_B20")),
        };
        if let Some(freq) = name.strip_prefix("qpc-freq-") {
            s.hw.qpc_freq = freq.parse().expect("freq");
        }
        if name == "traits-all" {
            s.hw.traits = 0x7;
        }
        for r in steps {
            tally.add(step(&mut s, r));
        }
    }
    tally.assert_exact(
        "wire.txt",
        240,
        &[
            ("driver/cleanup_noop", 7),
            ("driver/d0_entry", 41),
            ("driver/d0_exit", 24),
            ("driver/prepare_hardware", 35),
            ("framework/device_add", 39),
            ("framework/driver_entry", 40),
            ("harness_directive", 29),
            ("harness_note", 3),
            ("p2_fixed/c_stale_handle_B20", 1),
            (PORT_D0_ENTRY_MODE_RETRY, 2),
            (P3_D0_EXIT_BEST_EFFORT, 2),
            ("p3_fixed/interrupt_in_pipe", 1),
            ("p3_fixed/reader_error_returned", 1),
            (RETIRED_B4, 15),
        ],
    );
}
