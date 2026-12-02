//! Replays `wire.txt`: `PrepareHardware` (lower `GET_DEVICE_ATTRIBUTES`, table lookup, `DesiredReportType`),
//! the mode-switch `SET_FEATURE` buffer and the lower `READ_REPORT` issue.
//!
//! `PrepareHardware` runs as the driver runs it ([`amtptp_core::spi::io::prepare_hardware`] on the
//! model, [`Device::prepare_hardware`]): its calls are compared with C's, and the configuration it
//! stored with C's fields. The registry is the KMDF model of the fixture README
//! ([`crate::model::SpiFramework::registry`]).

use super::common;
use crate::model::Device;

use amtptp_core::domain::FeatureChange;
use amtptp_core::hid::status::{NtStatus, STATUS_SUCCESS, STATUS_UNSUCCESSFUL};
use amtptp_core::io::read_tracker::ReadTracker;
use amtptp_core::spi::device::{DeviceConfig, ReportType};
use amtptp_core::spi::runtime::DeviceRuntime;
use amtptp_core::spi::session::{
    DeviceStatus, ModeSwitched, RECOVERY_TIMER_DUE_TIME, RecoveryAction, SpiSession,
};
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

const QPC_FREQUENCY: i64 = 10_000_000;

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

/// The 32 bytes of `HID_DEVICE_ATTRIBUTES` for `vid`, `pid` and `version`.
fn lower_attributes(vid: u16, pid: u16, version: u16) -> [u8; LOWER_ATTRIBUTES_LEN] {
    let mut lower = [0_u8; LOWER_ATTRIBUTES_LEN];
    lower[..4].copy_from_slice(&32_u32.to_le_bytes());
    lower[4..6].copy_from_slice(&vid.to_le_bytes());
    lower[6..8].copy_from_slice(&pid.to_le_bytes());
    lower[8..10].copy_from_slice(&version.to_le_bytes());
    lower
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

/// A device brought up like the harness: `PrepareHardware` with PID 0x0272 and no registry value, `D0Entry`.
fn bring_up() -> (DeviceConfig, DeviceRuntime, SpiSession) {
    let mut dev = Device::new();
    let lower = (STATUS_SUCCESS, lower_attributes(0x05ac, 0x0272, 0x0102));
    let cfg = dev.prepare_hardware(lower, "novalue").expect("0272");
    let rt = DeviceRuntime::new();
    rt.restart_clock(QPC_FREQUENCY);
    let mut session = SpiSession::new();
    session.enter_d0();
    (cfg, rt, session)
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
            let mut dev = Device::new();
            let lower = (
                STATUS_SUCCESS,
                lower_attributes(r.hex16("hid_vid"), r.hex16("hid_pid"), r.hex16("hid_ver")),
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
            let mut dev = Device::new();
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
            let (cfg, rt, mut session) = bring_up();
            check_config(r, &cfg, &ctx);
            assert_eq!(
                session.status() as u32,
                r.dec::<u32>("ds_in"),
                "{ctx}: ds_in"
            );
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
            let lower_status = match wdf_failures(r).first() {
                Some((f, s)) => {
                    assert_eq!(f, "WdfIoTargetSendInternalIoctlSynchronously", "{ctx}");
                    u32::from_str_radix(s, 16).unwrap() as i32
                }
                None => STATUS_SUCCESS,
            };
            let ev = r.get("ev");
            if ev.starts_with("SelfManagedIo") {
                let mut qpc = 0;
                let switched = session.mode_switched(&ReadTracker::<u32>::new(), lower_status);
                // The callback always returns STATUS_SUCCESS.
                assert_eq!(r.status("status"), STATUS_SUCCESS, "{ctx}");
                if let ModeSwitched::StartRecoveryTimer(due) = switched {
                    assert_eq!(due, RECOVERY_TIMER_DUE_TIME);
                    assert_eq!(r.get("timer_armed"), "1", "{ctx}");
                    assert_eq!(r.dec::<i64>("timer_due"), due, "{ctx}");
                    assert!(
                        ops.contains(&format!("WdfTimerStart(timer,due={due})")),
                        "{ctx}"
                    );
                } else {
                    // Configured: the reporting clock restarts with the QPC frequency.
                    qpc += 1;
                    rt.restart_clock(QPC_FREQUENCY);
                    assert!(!r.has("timer_armed"), "{ctx}");
                    assert_eq!(rt.qpc_frequency(), r.dec::<i64>("lrt_out"), "{ctx}");
                }
                assert_eq!(
                    qpc,
                    ops.matches("KeQueryPerformanceCounter").count(),
                    "{ctx}: QPC calls"
                );
            } else {
                assert_eq!(ev, "TimerCallback", "{ctx}");
                assert_eq!(r.get("status"), "-", "{ctx}");
                let tracker = ReadTracker::<u32>::new();
                // The timer runs after a failed SelfManagedIoInit started it.
                let _switched = session.mode_switched(&tracker, STATUS_UNSUCCESSFUL);
                let ticket = session
                    .begin_recovery(&tracker)
                    .expect("started, unconfigured device");
                assert_eq!(
                    session.finish_recovery(&tracker, ticket, lower_status),
                    RecoveryAction::Configured
                );
                // SPI-B12 (P3): the C callback issued exactly one read whatever was queued; the port
                // issues one per queued upstream read, and nothing is queued in this record.
                assert_eq!(r.dec::<u32>("lower_reads"), 1, "{ctx}: C lower_reads");
                assert_eq!(recovery_backlog(0), 0, "{ctx}: lower_reads");
                assert_eq!(recovery_backlog(1), 1, "{ctx}: lower_reads");
            }
            assert_eq!(
                session.status() as u32,
                r.dec::<u32>("ds_out"),
                "{ctx}: ds_out"
            );
            tally.add(SETSTATE);
        } else if case.starts_with("lower-read-") {
            let (_, _rt, mut session) = bring_up();
            assert_eq!(
                session.mode_switched(&ReadTracker::<u32>::new(), STATUS_SUCCESS),
                ModeSwitched::Configured
            );
            assert_eq!(session.status(), DeviceStatus::D0ActiveAndConfigured);
            assert_eq!(r.dec::<u32>("ds_in"), 1);
            assert_eq!(r.hex32("code"), LOWER_READ_IOCTL);
            // The upstream read is queued and the driver decides to issue a lower read.
            assert!(session.is_configured(), "{ctx}");
            assert_eq!(r.get("completed"), "queued", "{ctx}");
            assert_eq!(r.get("q_out"), "1", "{ctx}");
            let wdf = wdf_failures(r);
            if wdf.is_empty() {
                assert_eq!(r.hex32("lower_ioctl"), LOWER_READ_IOCTL, "{ctx}");
                assert_eq!(
                    r.dec::<usize>("lower_outlen"),
                    LOWER_READ_BUFFER_LEN,
                    "{ctx}"
                );
                assert_eq!(r.get("lower_reads"), "1", "{ctx}");
                tally.add(READ_ISSUE_OK);
            } else {
                assert_eq!(r.get("lower_reads"), "0", "{ctx}");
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
