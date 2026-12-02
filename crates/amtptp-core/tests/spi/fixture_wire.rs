//! Replays `wire.txt`: `PrepareHardware` (lower `GET_DEVICE_ATTRIBUTES`, table lookup, `DesiredReportType`),
//! the mode-switch `SET_FEATURE` buffer and the lower `READ_REPORT` issue.
//!
//! Every record runs the driver's own callbacks on the model ([`Device`]), and its framework calls are
//! compared with C's `ops`. `PrepareHardware` ([`amtptp_core::spi::io::prepare_hardware`],
//! [`Device::prepare_hardware`]) is compared with the arguments the driver chooses and the statuses,
//! and the configuration it stored with C's fields; the registry is the KMDF model of the fixture
//! README ([`crate::model::SpiFramework::registry`]). The mode switch and the lower-read issue are
//! compared by name, apart from the listed differences (`fixture_power.rs`), on a device brought to
//! the record's `DeviceStatus` by its callbacks.

use super::common;
use crate::fixture_power::{c_calls, port_calls};
use crate::model::{Device, hid_attributes};

use crate::model::framework::st;
use amtptp_core::domain::FeatureChange;
use amtptp_core::hid::status::{NtStatus, STATUS_SUCCESS};
use amtptp_core::spi::device::{DeviceConfig, ReportType};
use amtptp_core::spi::session::RECOVERY_TIMER_DUE_TIME;
use amtptp_core::spi::wire::{
    LOWER_ATTRIBUTES_LEN, LOWER_READ_BUFFER_LEN, LOWER_READ_IOCTL, SET_STATE_IOCTL,
    SET_STATE_PACKET_LEN, with_set_state_packet,
};
use common::{Record, Tally, load, to_hex, wdf_failures};

const PREP: &str = "PrepareHardware (driver logic; lower/registry results from the record)";
const PREP_RESTART: &str = "PrepareHardware twice on one device (ReportType carried over)";
const SETSTATE: &str = "mode switch buffer + SMIO/timer decision";
const READ_ISSUE_OK: &str = "lower READ_REPORT issued";
const READ_ISSUE_FW: &str =
    "framework: lower READ_REPORT creation/format/send failed (request stays queued)";

/// The lower reads the mode-recovery timer sends when its switch succeeds, with `queued` upstream
/// reads parked while the device was unconfigured (SPI-B12).
fn recovery_backlog(queued: usize) -> usize {
    let mut dev = Device::new();
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let _ret = dev.step("SelfManagedIoInit(lower_setfeature=c0000001)", &[]);
    for upper in 1..=queued {
        let _ret = dev.step(&format!("READ_REPORT(u{upper},outlen=30)"), &[]);
    }
    let _ret = dev.step("TimerCallback(lower_setfeature=00000000)", &[]);
    dev.calls
        .iter()
        .filter(|call| call.starts_with("WdfRequestSend("))
        .count()
}

fn attrs(r: &Record) -> [u8; LOWER_ATTRIBUTES_LEN] {
    r.bytes("lower_attr")
        .try_into()
        .expect("32 attribute bytes")
}

/// The value of `key` in the arguments of a C call: up to the next `,` or `)`.
fn field<'a>(args: &'a str, key: &str) -> &'a str {
    let (_, rest) = args
        .split_once(key)
        .unwrap_or_else(|| panic!("{key} in {args}"));
    rest.split([',', ')']).next().unwrap_or(rest)
}

/// C's `ops` of a `PrepareHardware` record in the model's notation: the call, the arguments the
/// driver chooses, and the status.
fn c_prepare_calls(ops: &str) -> Vec<String> {
    ops.split(';')
        .map(|op| {
            let (name, args) = op.split_once('(').expect("a call");
            let status = args.rsplit_once(")=").map(|(_, status)| status);
            let kept = match name {
                "WdfIoTargetSendInternalIoctlSynchronously" => format!(
                    "ioctl={},out={}",
                    field(args, "ioctl="),
                    field(args, "out=buf(len=")
                ),
                "WdfDriverOpenParametersRegistryKey" => {
                    format!("access={}", field(args, "access="))
                }
                "WdfRegistryQueryValue" => {
                    format!("name={},len={}", field(args, "name="), field(args, "len="))
                }
                "WdfRegistryClose" => return name.to_owned(),
                other => panic!("call {other}"),
            };
            format!("{name}({kept})={}", status.expect("a status"))
        })
        .collect()
}

fn check_config(r: &Record, cfg: &DeviceConfig, ctx: &str) {
    assert_eq!(cfg.hid_vendor_id, r.hex16("hid_vid"), "{ctx}: hid_vid");
    assert_eq!(cfg.hid_product_id, r.hex16("hid_pid"), "{ctx}: hid_pid");
    assert_eq!(cfg.hid_version_number, r.hex16("hid_ver"), "{ctx}: hid_ver");
    let t = cfg.trackpad_info;
    let ti = format!(
        "{:04x},{:04x},{},{},{},{}",
        t.vendor_id, t.product_id, t.x_min, t.x_max, t.y_min, t.y_max
    );
    assert_eq!(ti, r.get("ti"), "{ctx}: ti");
    assert_eq!(
        cfg.report_type,
        ReportType(r.dec("rt_out")),
        "{ctx}: rt_out"
    );
}

/// Checks what `PrepareHardware` left on `dev` against the record: the stored configuration, and
/// `DeviceStatus`, which it leaves alone (D3 from `CreateDevice`).
fn check_prepared(r: &Record, dev: &Device, ctx: &str) {
    check_config(r, &dev.config.load(), ctx);
    assert_eq!(dev.status() as u32, r.dec::<u32>("ds_out"), "{ctx}: ds_out");
    assert_eq!(dev.calls, c_prepare_calls(r.get("ops")), "{ctx}: calls");
}

/// The status of `PrepareHardware` on `dev`. A success returns what it stored; the selective
/// reporting switches, turned off before, are back on only after a success.
fn prepare(
    dev: &mut Device,
    lower: (NtStatus, [u8; LOWER_ATTRIBUTES_LEN]),
    registry: &str,
    ctx: &str,
) -> NtStatus {
    dev.rt.reporting().apply(FeatureChange::InputMode {
        ptp_input_on: false,
    });
    let prepared = dev.prepare_hardware(lower, registry);
    assert_eq!(
        dev.rt.reporting().input_on(),
        prepared.is_ok(),
        "{ctx}: reporting reset"
    );
    match prepared {
        Ok(config) => {
            assert_eq!(config, dev.config.load(), "{ctx}: stored");
            STATUS_SUCCESS
        }
        Err(status) => status,
    }
}

/// The status of the mode switch in a `setstate` record: the injected failure of the synchronous
/// send, if any.
fn set_state_status(r: &Record, ctx: &str) -> NtStatus {
    match wdf_failures(r).first() {
        Some((f, s)) => {
            assert_eq!(f, "WdfIoTargetSendInternalIoctlSynchronously", "{ctx}");
            u32::from_str_radix(s, 16).expect("a status") as NtStatus
        }
        None => STATUS_SUCCESS,
    }
}

/// Brings `dev` to the record's `ds_in` (2: in D0, unconfigured) the way the C harness did, and
/// returns the record's event in the model's notation.
fn setstate_event(dev: &mut Device, r: &Record, status: NtStatus) -> String {
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let ev = r.get("ev");
    let name = if ev == "SelfManagedIoInit" {
        "SelfManagedIoInit"
    } else if ev.starts_with("SelfManagedIoRestart") {
        // A restart after the D0Exit and D0Entry of a configured device.
        let _ret = dev.step("SelfManagedIoInit(lower_setfeature=00000000)", &[]);
        let _ret = dev.step("D0Exit(target=D3)", &[]);
        let _ret = dev.step("D0Entry(prev=D3)", &[]);
        "SelfManagedIoRestart"
    } else {
        assert_eq!(ev, "TimerCallback");
        // The timer runs after a failed SelfManagedIoInit started it.
        let _ret = dev.step("SelfManagedIoInit(lower_setfeature=c0000001)", &[]);
        "TimerCallback"
    };
    format!("{name}(lower_setfeature={})", st(status))
}

#[test]
fn wire_records() {
    let recs = load("wire.txt");
    assert_eq!(recs.len(), 46);
    let mut tally = Tally::default();
    for r in &recs {
        let ctx = format!("wire.txt:{} {}", r.line, r.case());
        let case = r.case();
        if case.starts_with("prep-restart-") {
            // These records carry no `lower_attr`: the lower device answers with the recorded IDs.
            let mut dev = Device::unprepared();
            let lower = (
                STATUS_SUCCESS,
                hid_attributes(r.hex16("hid_vid"), r.hex16("hid_pid"), r.hex16("hid_ver")),
            );
            let status1 = prepare(&mut dev, lower, r.get("reg1"), &ctx);
            assert_eq!(status1, r.status("status1"), "{ctx}: status1");
            assert_eq!(
                dev.config.load().report_type,
                ReportType(r.dec("rt_in")),
                "{ctx}: rt_in"
            );
            let status = prepare(&mut dev, lower, r.get("reg"), &ctx);
            assert_eq!(status, r.status("status"), "{ctx}: status");
            check_prepared(r, &dev, &ctx);
            tally.add(PREP_RESTART);
        } else if case.starts_with("prep-") {
            let mut dev = Device::unprepared();
            assert_eq!(
                dev.config.load().report_type,
                ReportType(r.dec("rt_in")),
                "{ctx}: rt_in"
            );
            let lower = (r.status("lower_st"), attrs(r));
            let status = prepare(&mut dev, lower, r.get("reg"), &ctx);
            assert_eq!(status, r.status("status"), "{ctx}: status");
            check_prepared(r, &dev, &ctx);
            tally.add(PREP);
        } else if case.starts_with("setstate-") {
            let mut dev = Device::new();
            check_config(r, &dev.config.load(), &ctx);
            let status = set_state_status(r, &ctx);
            let event = setstate_event(&mut dev, r, status);
            assert_eq!(dev.status() as u32, r.dec::<u32>("ds_in"), "{ctx}: ds_in");
            let ret = dev.step(&event, &[]);
            // SelfManagedIoInit/Restart return STATUS_SUCCESS whatever the switch did; the timer
            // returns nothing.
            assert_eq!(ret, r.get("status"), "{ctx}: status");
            assert_eq!(dev.io.ext.mode_switches.last(), Some(&true), "{ctx}");
            // The 255-byte SET_FEATURE input buffer; bytes 0..8 are recorded as the offset from the buffer
            // start, so build the image for a buffer at address 0.
            let image = with_set_state_packet(true, |bytes| {
                let mut image = *bytes;
                let pointer = u64::from_le_bytes(image[..8].try_into().unwrap());
                assert_eq!(pointer, bytes.as_ptr() as u64 + 16);
                image[..8].copy_from_slice(&16_u64.to_le_bytes());
                image
            })
            .unwrap();
            assert_eq!(
                to_hex(&image),
                r.get("setfeature_in"),
                "{ctx}: setfeature_in"
            );
            let ops = r.get("ops");
            assert!(
                ops.starts_with(&format!(
                    "WdfIoTargetSendInternalIoctlSynchronously(target=lower,req=null,ioctl={SET_STATE_IOCTL:08x},in=buf(len={SET_STATE_PACKET_LEN},"
                )),
                "{ctx}"
            );
            assert!(ops.contains("relptr=0>16"), "{ctx}: self-pointer");
            let mut c = c_calls(ops, None);
            if event.starts_with("TimerCallback") {
                // SPI-B12 (P3): the C callback issued one lower read whatever was queued; the port
                // issues one per queued upstream read, and nothing is queued in this record.
                assert_eq!(r.dec::<u32>("lower_reads"), 1, "{ctx}: C lower_reads");
                let issue = c.iter().position(|call| call == "WdfRequestCreate");
                c.truncate(issue.expect("C's lower read"));
                // SPI-B8: a recovery that configures the device restarts the reporting clock.
                c.push("KeQueryPerformanceCounter".to_owned());
                assert_eq!(dev.inflight(), "-", "{ctx}: lower_reads");
                assert_eq!(recovery_backlog(0), 0, "{ctx}: lower_reads");
                assert_eq!(recovery_backlog(1), 1, "{ctx}: lower_reads");
            }
            assert_eq!(port_calls(&dev), c, "{ctx}: calls {:?}", dev.calls);
            if r.has("timer_armed") {
                let timer = format!("{}:{}", r.get("timer_armed"), r.get("timer_due"));
                assert_eq!(dev.timer(), timer, "{ctx}: timer");
                assert_eq!(r.dec::<i64>("timer_due"), RECOVERY_TIMER_DUE_TIME, "{ctx}");
            } else {
                assert!(!dev.io.ext.recovery_timer.armed, "{ctx}: timer");
            }
            if r.has("lrt_out") {
                assert_eq!(dev.rt.qpc_frequency(), r.dec::<i64>("lrt_out"), "{ctx}");
            }
            assert_eq!(dev.status() as u32, r.dec::<u32>("ds_out"), "{ctx}: ds_out");
            tally.add(SETSTATE);
        } else if case.starts_with("lower-read-") {
            let mut dev = Device::new();
            let _ret = dev.step("D0Entry(prev=D3)", &[]);
            let _ret = dev.step("SelfManagedIoInit(lower_setfeature=00000000)", &[]);
            assert_eq!(dev.status() as u32, r.dec::<u32>("ds_in"), "{ctx}: ds_in");
            assert_eq!(r.hex32("code"), LOWER_READ_IOCTL);
            let wdf = wdf_failures(r);
            let ret = dev.step("READ_REPORT(u1,outlen=30)", &wdf);
            assert_eq!(ret, r.get("completed"), "{ctx}: completed");
            assert_eq!(dev.hidq(), "u1", "{ctx}: q_out");
            assert_eq!(r.get("q_out"), "1", "{ctx}");
            assert_eq!(
                port_calls(&dev),
                c_calls(r.get("ops"), None),
                "{ctx}: calls {:?}",
                dev.calls
            );
            if wdf.is_empty() {
                assert_eq!(r.hex32("lower_ioctl"), LOWER_READ_IOCTL, "{ctx}");
                assert_eq!(
                    r.dec::<usize>("lower_outlen"),
                    LOWER_READ_BUFFER_LEN,
                    "{ctx}"
                );
                assert_eq!(r.get("lower_reads"), "1", "{ctx}");
                assert_eq!(dev.inflight(), "l1", "{ctx}: lower_reads");
                tally.add(READ_ISSUE_OK);
            } else {
                assert_eq!(r.get("lower_reads"), "0", "{ctx}");
                assert_eq!(dev.inflight(), "-", "{ctx}: lower_reads");
                tally.add(READ_ISSUE_FW);
            }
        } else {
            panic!("{ctx}: unknown record kind");
        }
    }
    assert_eq!(tally.get(PREP), 28);
    assert_eq!(tally.get(PREP_RESTART), 10);
    assert_eq!(tally.get(SETSTATE), 3);
    assert_eq!(tally.get(READ_ISSUE_OK), 1);
    assert_eq!(tally.get(READ_ISSUE_FW), 4);
    assert_eq!(tally.total(), 46);
}
