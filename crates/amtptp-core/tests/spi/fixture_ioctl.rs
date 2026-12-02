//! Replays `ioctl.txt`: internal-IOCTL routing, unsupported codes, `IOCTL_HID_GET_STRING` forwarding and
//! `IOCTL_HID_READ_REPORT` dispatch per `DeviceStatus`.
//!
//! The routing and `GET_STRING` are the driver crate's dispatch, checked against
//! [`classify_internal_ioctl`]. `READ_REPORT` runs [`amtptp_core::spi::io::read_report`] on the model
//! ([`Device`]), on a device brought to the record's `DeviceStatus` by its own callbacks, and its
//! framework calls are compared with C's.

use super::common;
use crate::fixture_power::{c_calls, port_calls};
use crate::model::Device;

use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::spi::ioctl::{NOT_SUPPORTED_STATUS, classify_internal_ioctl};
use common::{Record, Tally, load, wdf_failures};

const UNSUPPORTED: &str = "driver: NotSupported -> c00000bb";
const STRING_FWD: &str = "GET_STRING forwarded (send-and-forget accepted)";
const STRING_FAIL: &str =
    "framework: GET_STRING WdfRequestSend FALSE -> completed with WdfRequestGetStatus";
const READ_QUEUED: &str = "READ_REPORT queued; lower read decided by DeviceStatus";
const READ_FWD_FAIL: &str = "framework: WdfRequestForwardToIoQueue failed -> completed with it";

/// A device in the record's `ds_in` state, reached through its callbacks: 0 (D3) after
/// `PrepareHardware`, 2 (unconfigured) after `D0Entry`, 1 (configured) after a successful mode
/// switch.
fn device_in(ds: u32) -> Device {
    let mut dev = Device::new();
    if ds != 0 {
        let _ret = dev.step("D0Entry(prev=D3)", &[]);
    }
    if ds == 1 {
        let _ret = dev.step("SelfManagedIoInit(lower_setfeature=00000000)", &[]);
    }
    assert_eq!(dev.status() as u32, ds);
    dev
}

fn get_status_from_ops(r: &Record) -> i32 {
    let ops = r.get("ops");
    let tail = ops
        .split(';')
        .find_map(|op| op.strip_prefix("WdfRequestGetStatus(u1)="))
        .expect("WdfRequestGetStatus in ops");
    u32::from_str_radix(tail, 16).expect("status") as i32
}

#[test]
fn internal_ioctl_routing() {
    let recs = load("ioctl.txt");
    assert_eq!(recs.len(), 76);
    let mut tally = Tally::default();
    for r in &recs {
        let ctx = format!("ioctl.txt:{} {}", r.line, r.case());
        let q_in: usize = r.dec("q_in");
        let wdf = wdf_failures(r);
        let (completed, status, q_out, lower_reads): (&str, Option<i32>, usize, u32) =
            match classify_internal_ioctl(r.hex32("code")) {
                InternalIoctl::NotSupported => {
                    assert!(wdf.is_empty(), "{ctx}");
                    tally.add(UNSUPPORTED);
                    ("1", Some(NOT_SUPPORTED_STATUS), q_in, 0)
                }
                InternalIoctl::GetString => {
                    if wdf.is_empty() {
                        tally.add(STRING_FWD);
                        ("fwd", None, q_in, 0)
                    } else {
                        assert_eq!(wdf[0].0, "WdfRequestSend", "{ctx}");
                        tally.add(STRING_FAIL);
                        ("1", Some(get_status_from_ops(r)), q_in, 0)
                    }
                }
                InternalIoctl::ReadReport => {
                    assert_eq!(q_in, 0, "{ctx}");
                    let mut dev = device_in(r.dec("ds_in"));
                    let outlen: usize = r.dec("outlen");
                    let _ret = dev.step(&format!("READ_REPORT(u1,outlen={outlen})"), &wdf);
                    assert_eq!(
                        port_calls(&dev),
                        c_calls(r.get("ops"), None),
                        "{ctx}: calls {:?}",
                        dev.calls
                    );
                    let parked = usize::from(dev.hidq() == "u1");
                    let sent = u32::from(dev.inflight() == "l1");
                    if let Some(status) = dev.io.fw.uppers[&1].completed {
                        assert_eq!(wdf[0].0, "WdfRequestForwardToIoQueue", "{ctx}");
                        tally.add(READ_FWD_FAIL);
                        ("1", Some(status), parked, sent)
                    } else {
                        assert!(wdf.is_empty(), "{ctx}");
                        tally.add(READ_QUEUED);
                        ("queued", None, parked, sent)
                    }
                }
                other @ (InternalIoctl::GetDeviceDescriptor
                | InternalIoctl::GetReportDescriptor
                | InternalIoctl::GetDeviceAttributes
                | InternalIoctl::GetFeature
                | InternalIoctl::SetFeature) => panic!("{ctx}: unexpected {other:?}"),
            };
        assert_eq!(r.get("completed"), completed, "{ctx}: completed");
        match status {
            Some(s) => assert_eq!(r.status("status"), s, "{ctx}: status"),
            None => assert_eq!(r.get("status"), "-", "{ctx}"),
        }
        assert_eq!(r.get("info"), "0", "{ctx}");
        assert_eq!(r.get("infoset"), "0", "{ctx}");
        assert_eq!(r.get("chg"), "-", "{ctx}");
        assert_eq!(r.dec::<usize>("q_out"), q_out, "{ctx}: q_out");
        assert_eq!(
            r.dec::<u32>("lower_reads"),
            lower_reads,
            "{ctx}: lower_reads"
        );
    }
    assert_eq!(tally.get(UNSUPPORTED), 64);
    assert_eq!(tally.get(STRING_FWD), 2);
    assert_eq!(tally.get(STRING_FAIL), 4);
    assert_eq!(tally.get(READ_QUEUED), 4);
    assert_eq!(tally.get(READ_FWD_FAIL), 2);
    assert_eq!(tally.total(), 76);
}
