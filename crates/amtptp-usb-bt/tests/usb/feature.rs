//! Replays `tests/usb/fixtures/feature.txt` (140 records): `GET_FEATURE` / `SET_FEATURE` through the dispatcher,
//! including the wire bytes and WDF call order of the wellspring mode switch.

use super::common;

use super::fake::{FakeHw, normalize_ops};
use super::model::Usb;
use amtptp_core::domain::Reporting;
use amtptp_core::hid::common::{REPORTID_FUNCSWITCH, REPORTID_PTPHQA, REPORTID_REPORTMODE};
use amtptp_core::hid::feature::{
    DEVICE_CAPS_REPORT, HQA_REPORT, HQA_REPORT_LEN, switches_from_byte,
};
use amtptp_core::hid::feature::{GetFeaturePacket, SET_FEATURE_READ_LEN, SetFeaturePacket};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::{Completion, STATUS_INVALID_BUFFER_SIZE, STATUS_NOT_SUPPORTED};
use amtptp_usb_bt::usb::feature::{get_feature, set_feature};
use amtptp_usb_bt::usb::hid::route_internal_ioctl;
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::state::DeviceState;
use common::{Record, Tally, hex, kv, load, num, status, status_str, to_hex};

/// What one replay produced.
struct Outcome {
    completion: Completion,
    buf_out: Vec<u8>,
    wsm_out: bool,
    gates_out: Reporting,
    wire: String,
    ops: Vec<String>,
}

fn run(r: &Record, mode_override: Option<u8>) -> Outcome {
    let id = r.id();
    let st_in = kv(r.req("st_in"));

    // Bring-up to D0, then the record's state (README: `st_in.wsm` is set before the call).
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0, "{id}");
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        0,
        "{id}"
    );
    let mut snap = state.snapshot();
    snap.wellspring_mode_on = st_in["wsm"] == "1";
    snap.report_touch = st_in["touch"] == "1";
    snap.report_button = st_in["button"] == "1";
    snap.qpc_frequency = st_in["lrt"].parse().expect("lrt");
    state.restore(snap);
    hw.take_logs();

    match r.req("inject") {
        "-" => {}
        inject => {
            let (point, value) = inject.split_once(':').expect("inject");
            match point {
                "ctl_read_response" => hw.ctl_read_response = hex(value),
                _ => hw.set_inject(point, status(value)),
            }
        }
    }

    let report_id = num(r.req("report_id")) as u8;
    let rblen = num(r.req("report_buffer_len")) as usize;
    let actual = num(r.req("buf_actual")) as usize;
    let mut buf = hex(r.req("buf_in"));
    assert_eq!(buf.len(), actual, "{id}");
    if let Some(m) = mode_override {
        buf[1] = m;
    }
    let null_user_buffer = r.req("userbuffer") == "null";
    let mut irp_read = false;

    let code = num(r.req("ioctl")) as u32;
    let completion = match (r.req("kind"), route_internal_ioctl(code)) {
        ("get_feature", InternalIoctl::GetFeature) => {
            let outlen = num(r.req("outlen")) as usize;
            let packet = GetFeaturePacket {
                report_id,
                report_buffer_len: u32::try_from(rblen).expect("rblen"),
                report_buffer_present: true,
            };
            get_feature(
                outlen,
                || {
                    irp_read = true;
                    (!null_user_buffer).then_some(packet)
                },
                // The glue writes the reply to the start of reportBuffer, inside reportBufferLen; the
                // allocation holds it.
                |report| {
                    assert!(report.len() <= rblen, "{id}: written past reportBufferLen");
                    buf[..report.len()].copy_from_slice(report);
                    true
                },
            )
        }
        ("set_feature", InternalIoctl::SetFeature) => {
            let inlen = num(r.req("inlen")) as usize;
            // The glue copies min(reportBufferLen, 2) bytes of reportBuffer; the allocation holds
            // them (set-mode-rblen-64-*: 8 bytes for a declared 64).
            let take = rblen.min(SET_FEATURE_READ_LEN);
            assert!(take <= actual, "{id}: read past the allocation");
            let mut prefix = [0; SET_FEATURE_READ_LEN];
            prefix[..take].copy_from_slice(&buf[..take]);
            let packet = SetFeaturePacket {
                report_id,
                report_buffer_len: u32::try_from(rblen).expect("rblen"),
                report: Some(prefix),
            };
            set_feature(
                inlen,
                || {
                    irp_read = true;
                    (!null_user_buffer).then_some(packet)
                },
                &state,
                &mut hw,
                &mut Usb::default(),
            )
        }
        (kind, route) => panic!("{id}: {kind} routed to {route:?}"),
    };

    let (hw_ops, wire) = hw.take_logs();
    let mut ops = vec!["get_params".to_owned()];
    if irp_read {
        ops.push("wdm_get_irp".to_owned());
    }
    ops.extend(hw_ops);
    ops.push(format!("complete:st={}", status_str(completion.status)));
    Outcome {
        completion,
        buf_out: buf,
        wsm_out: state.wellspring_mode_on(),
        gates_out: state.reporting(),
        wire,
        ops,
    }
}

/// The gates after the record. C never changed them (spec B15); the port applies a successful
/// `SET_FEATURE` 0x06 that carries byte 1 (P3): bit 0 Surface Switch, bit 1 Button Switch.
fn expected_gates(r: &Record, st_out: &std::collections::BTreeMap<String, String>) -> Reporting {
    let c_gates = Reporting {
        surface: st_out["touch"] == "1",
        button: st_out["button"] == "1",
    };
    assert_eq!(
        c_gates,
        Reporting::POWER_ON,
        "{}: C never changes the gates",
        r.id()
    );
    let rblen = num(r.req("report_buffer_len")) as usize;
    let applies = r.req("kind") == "set_feature"
        && num(r.req("report_id")) == u64::from(REPORTID_FUNCSWITCH)
        && status(r.req("status")) == 0
        && r.req("userbuffer") != "null"
        && rblen >= 2;
    if !applies {
        return c_gates;
    }
    switches_from_byte(hex(r.req("buf_in"))[1])
}

/// The `Information` of a request the port completes like C: the report's length for a GET that
/// succeeds (KM-B13: C left it 0), 0 otherwise.
fn information(r: &Record) -> usize {
    let id = r.id();
    assert_eq!(
        num(r.req("info")),
        0,
        "{id}: C never set Information (KM-B13)"
    );
    if r.req("kind") != "get_feature" || status(r.req("status")) != 0 {
        return 0;
    }
    match u8::try_from(num(r.req("report_id"))) {
        // The device capabilities report, 0x07.
        Ok(0x07) => DEVICE_CAPS_REPORT.len(),
        Ok(REPORTID_PTPHQA) => HQA_REPORT_LEN,
        _ => panic!("{id}: another GET succeeded"),
    }
}

fn check(r: &Record, o: &Outcome) {
    let id = r.id();
    assert_eq!(r.req("completed"), "1", "{id}");
    assert_eq!(
        o.completion,
        Completion {
            status: status(r.req("status")),
            information: information(r),
        },
        "{id}"
    );
    let mut expected = hex(r.req("buf_out"));
    if r.req("kind") == "get_feature"
        && num(r.req("report_id")) == u64::from(REPORTID_PTPHQA)
        && status(r.req("status")) == 0
    {
        expected[..HQA_REPORT_LEN].copy_from_slice(&HQA_REPORT);
    }
    assert_eq!(to_hex(&o.buf_out), to_hex(&expected), "{id}: report buffer");
    let st_out = kv(r.req("st_out"));
    assert_eq!(o.wsm_out, st_out["wsm"] == "1", "{id}: wsm");
    assert_eq!(o.gates_out, expected_gates(r, &st_out), "{id}: gates");
    assert_eq!(o.wire, r.req("wire"), "{id}: wire");
    assert_eq!(o.ops, normalize_ops(r.req("ops")), "{id}: ops");
}

#[test]
fn feature_fixture() {
    let records = load("feature.txt");
    let mut tally = Tally::default();
    let mut ub_differs_from_c = 0;
    for r in &records {
        let id = r.id();
        if r.has_tag("ub_oob_read") {
            // SET_FEATURE 0x04 with reportBufferLen < 2: C read reportBuffer[1] past the report.
            // Step 2 (KM-B14): short (< 2-byte) 0x04 reports fail with STATUS_INVALID_BUFFER_SIZE.
            let rblen = num(r.req("report_buffer_len")) as usize;
            assert!(rblen < 2, "{id}");
            let o = run(r, None);
            assert_eq!(
                o.completion,
                Completion::status(STATUS_INVALID_BUFFER_SIZE),
                "{id}"
            );
            assert_eq!(o.wire, "-", "{id}");
            assert_eq!(o.wsm_out, kv(r.req("st_in"))["wsm"] == "1", "{id}");
            assert_eq!(to_hex(&o.buf_out), r.req("buf_in"), "{id}");
            if status(r.req("status")) != STATUS_NOT_SUPPORTED {
                ub_differs_from_c += 1;
            }
            // With byte 1 actually inside a 2-byte report: mode 3 reproduces C; mode 0 with wsm=0
            // succeeds without a transfer under Step 2 (KM-B14).
            let mut longer = Record::parse(
                r.line_no,
                &record_line(r)
                    .replace(&format!("report_buffer_len={rblen}"), "report_buffer_len=2"),
            );
            longer.fields.retain(|(k, _)| k != "tags");
            let longer_out = run(&longer, None);
            if hex(r.req("buf_in"))[1] == 0 {
                assert_eq!(longer_out.completion, Completion::status(0), "{id}");
                assert!(!longer_out.wsm_out, "{id}");
                assert_eq!(longer_out.wire, "-", "{id}");
            } else {
                check(&longer, &longer_out);
            }
            tally.add("b4_fixed/short_report_0x04");
            continue;
        }
        let o = run(r, None);
        let is_mode0_set = r.req("kind") == "set_feature"
            && num(r.req("inlen")) >= 16
            && r.req("userbuffer") != "null"
            && num(r.req("report_id")) == u64::from(REPORTID_REPORTMODE)
            && num(r.req("report_buffer_len")) >= 2
            && hex(r.req("buf_in"))[1] == 0;
        if is_mode0_set {
            // Step 2 (KM-B14): mode 0 (mouse collection) switches Wellspring mode off when on and
            // completes with STATUS_SUCCESS (C returned STATUS_NOT_SUPPORTED).
            assert_eq!(status(r.req("status")), STATUS_NOT_SUPPORTED, "{id}");
            assert_eq!(o.completion, Completion::status(0), "{id}");
            assert!(!o.wsm_out, "{id}: mode 0 leaves Wellspring mode off");
            assert_eq!(to_hex(&o.buf_out), r.req("buf_out"), "{id}");
            if kv(r.req("st_in"))["wsm"] == "1" {
                assert_eq!(
                    o.wire,
                    "in:a101020302000400:0200:00000000;out:2109020302000400:02000000:00000000",
                    "{id}"
                );
            } else {
                assert_eq!(o.wire, "-", "{id}");
            }
            tally.add("b4_fixed/mode0_switches_off");
            continue;
        }
        if r.has_tag("c_bugcheck_B4") {
            // The C driver's per-transfer WdfMemoryCreate failed. The port keeps one transfer
            // buffer, so there is no allocation to fail.
            assert!(r.req("inject").starts_with("mem_create:"), "{id}");
            tally.add("retired/c_transfer_allocation_B4");
            continue;
        }
        check(r, &o);
        let bucket = if r.has_tag("c_pool_overrun_B3") {
            // The transfer buffer is 4 bytes, as the C driver's wLength needs (it allocated 2).
            "driver/c_pool_overrun_B3_as_written"
        } else {
            assert!(r.tags().is_empty(), "{id}: unhandled tags");
            "driver"
        };
        tally.add(bucket);
    }
    // Two of the four ub_oob_read records (mode byte 3 past the report) had STATUS_SUCCESS in C.
    assert_eq!(ub_differs_from_c, 2);
    tally.assert_exact(
        "feature.txt",
        140,
        &[
            ("b4_fixed/mode0_switches_off", 4),
            ("b4_fixed/short_report_0x04", 4),
            ("driver", 124),
            ("driver/c_pool_overrun_B3_as_written", 6),
            ("retired/c_transfer_allocation_B4", 2),
        ],
    );
}

/// Re-serializes a record (for the `ub_oob_read` cross-check).
fn record_line(r: &Record) -> String {
    r.fields
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// KM-B16: a SET whose `reportBuffer` is NULL follows the rule all three drivers share. The ID is
/// checked first, then the NULL buffer fails where byte 1 is inside `reportBufferLen`; a shorter
/// length is decided as with a buffer. Nothing is sent and no gate changes. No C record has one.
#[test]
fn a_null_set_report_buffer_follows_the_shared_rule() {
    use amtptp_core::hid::status::{STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS};

    for (report_id, report_buffer_len, expected) in [
        (REPORTID_REPORTMODE, 2, STATUS_INVALID_DEVICE_REQUEST),
        (REPORTID_FUNCSWITCH, 2, STATUS_INVALID_DEVICE_REQUEST),
        (REPORTID_REPORTMODE, 1, STATUS_INVALID_BUFFER_SIZE),
        (REPORTID_FUNCSWITCH, 1, STATUS_SUCCESS),
        (0x09, 2, STATUS_NOT_SUPPORTED),
    ] {
        let (state, mut hw) = super::mode::started();
        let (mode, gates) = (state.mode(), state.reporting());
        let packet = SetFeaturePacket {
            report_id,
            report_buffer_len,
            report: None,
        };
        let completion = set_feature(16, || Some(packet), &state, &mut hw, &mut Usb::default());
        let case = format!("0x{report_id:02x} reportBufferLen {report_buffer_len}");
        assert_eq!(completion, Completion::status(expected), "{case}");
        assert_eq!(hw.take_logs().1, "-", "{case}: no transfer");
        assert_eq!((state.mode(), state.reporting()), (mode, gates), "{case}");
    }
}
