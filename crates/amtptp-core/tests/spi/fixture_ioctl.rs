//! Replays `ioctl.txt`: internal-IOCTL routing, unsupported codes, `IOCTL_HID_GET_STRING` forwarding and
//! `IOCTL_HID_READ_REPORT` dispatch per `DeviceStatus`.
//!
//! Every record runs the driver's dispatcher ([`amtptp_core::spi::io::dispatch_internal_ioctl`]) on
//! the recording model ([`Device`]), on a device brought to the record's `DeviceStatus` by its own
//! callbacks, and its framework calls are compared with C's.

use super::common;
use crate::fixture_power::{c_calls, port_calls};
use crate::model::Device;

use amtptp_core::hid::status::STATUS_NOT_SUPPORTED;
use amtptp_core::spi::io::{Dispatched, ReadReport};
use common::{Record, Tally, load, prefill, wdf_failures};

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
        let mut dev = device_in(r.dec("ds_in"));
        let outlen: usize = r.dec("outlen");
        let upper = dev.io.new_upper(prefill(outlen));
        assert_eq!(upper, 1, "{ctx}: u1");
        dev.inject(&wdf);
        if wdf.iter().any(|(function, _)| function == "WdfRequestSend") {
            dev.io.ext.forward_status = get_status_from_ops(r);
        }
        let dispatched = dev.ioctl(upper, r.hex32("code"), outlen, r.dec("inlen"));
        assert_eq!(
            port_calls(&dev),
            c_calls(r.get("ops"), None),
            "{ctx}: calls {:?}",
            dev.calls
        );
        let status = dev.io.fw.uppers[&upper].completed;
        let parked = usize::from(dev.hidq() == "u1");
        let sent = u32::from(dev.inflight() == "l1");
        let (completed, q_out, lower_reads) = match dispatched {
            Dispatched::NotSupported => {
                assert!(wdf.is_empty(), "{ctx}");
                assert_eq!(status, Some(STATUS_NOT_SUPPORTED), "{ctx}");
                tally.add(UNSUPPORTED);
                ("1", q_in, 0)
            }
            Dispatched::Forwarded if status.is_none() => {
                assert!(wdf.is_empty(), "{ctx}");
                assert_eq!(dev.io.ext.forwarded, [upper], "{ctx}");
                tally.add(STRING_FWD);
                ("fwd", q_in, 0)
            }
            Dispatched::Forwarded => {
                assert_eq!(wdf[0].0, "WdfRequestSend", "{ctx}");
                tally.add(STRING_FAIL);
                ("1", q_in, 0)
            }
            Dispatched::Read(ReadReport::NotParked) => {
                assert_eq!(wdf[0].0, "WdfRequestForwardToIoQueue", "{ctx}");
                tally.add(READ_FWD_FAIL);
                ("1", parked, sent)
            }
            Dispatched::Read(_) => {
                assert!(wdf.is_empty(), "{ctx}");
                assert_eq!(status, None, "{ctx}");
                tally.add(READ_QUEUED);
                ("queued", parked, sent)
            }
            Dispatched::Answered(answer) => panic!("{ctx}: unexpected {answer:?}"),
        };
        assert_eq!(r.get("completed"), completed, "{ctx}: completed");
        match status {
            Some(s) => assert_eq!(r.status("status"), s, "{ctx}: status"),
            None => assert_eq!(r.get("status"), "-", "{ctx}"),
        }
        assert_eq!(
            dev.io.fw.uppers[&upper].output,
            prefill(outlen),
            "{ctx}: untouched"
        );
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
