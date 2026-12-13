//! Replays `feature.txt`: `IOCTL_HID_GET_FEATURE` / `IOCTL_HID_SET_FEATURE` handling.
//!
//! Each record runs the driver's dispatcher ([`amtptp_core::spi::io::dispatch_internal_ioctl`]) on
//! the recording model ([`Device`]), with the record's packet behind `UserBuffer` and its report
//! buffer as allocated (`rbuf`); the buffer afterwards is diffed against it (`chg`). Before a
//! record the flags `pio/prb/prt` are brought to `*_in` with SET requests through the same
//! dispatcher. No record has a `wdf` failure: every status here comes from driver code.
//!
//! The port sets `Information` to the report it wrote for a GET that succeeds (SPI-B4: C left it
//! 0), with one more call (`WdfRequestSetInformation`). SET 0x06 is fixed (P3, SPI-B2/B3): the
//! switches come from byte 1 (C read byte 2), bit 0 is the Surface Switch (`prt`) and bit 1 the
//! Button Switch (`prb`), and a report without byte 1 changes nothing. Those records are checked
//! against that rule instead of the C flags.

use super::common;
use crate::fixture_power::{c_calls, port_calls};
use crate::model::Device;
use crate::model::framework::requests::XferPacket;

use amtptp_core::hid::common::{REPORTID_FUNCSWITCH, REPORTID_PTPHQA};
use amtptp_core::hid::feature::{HQA_REPORT, HQA_REPORT_LEN, switches_from_byte};
use amtptp_core::hid::hidport::check_xfer_packet;
use amtptp_core::hid::ioctl::{IOCTL_HID_GET_FEATURE, IOCTL_HID_SET_FEATURE};
use amtptp_core::hid::status::{STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS};
use common::{Record, Tally, chg, load};

const GET_OK: &str = "GET: bytes written, success";
const GET_ERR: &str = "GET: driver error status";
const SET_OK: &str = "SET: success";
const SET_ERR: &str = "SET: driver error status";
const SET_SELECTIVE: &str = "P3: SET 0x06 decoded from byte 1 (Surface bit 0, Button bit 1)";

/// Brings the write-only flags to the record's `*_in` state through the driver's SET path.
fn preset(dev: &mut Device, r: &Record) {
    let pio = r.get("pio_in") == "1";
    let prb = r.get("prb_in") == "1";
    let prt = r.get("prt_in") == "1";
    let mode = if pio { 3_u8 } else { 0 };
    let bits = u8::from(prt) | (u8::from(prb) << 1);
    for report in [[4, mode], [6, bits]] {
        let packet = XferPacket::new(report[0], report.len(), report.to_vec());
        let (_, status) = dev.feature(IOCTL_HID_SET_FEATURE, 16, Some(packet));
        assert_eq!(status, STATUS_SUCCESS);
    }
    assert_eq!(flags(dev), (pio, prb, prt));
}

fn flags(dev: &Device) -> (bool, bool, bool) {
    let s = dev.rt.reporting();
    (s.input_on(), s.switches().button, s.switches().surface)
}

#[test]
fn feature_reports() {
    let recs = load("feature.txt");
    assert_eq!(recs.len(), 572);
    let mut tally = Tally::default();
    let (mut gets, mut sets) = (0, 0);
    for r in &recs {
        let ctx = format!("feature.txt:{} {}", r.line, r.case());
        assert_eq!(r.get("wdf"), "-", "{ctx}");
        assert_eq!(r.get("completed"), "1", "{ctx}");
        assert_eq!(r.get("info"), "0", "{ctx}: C never set Information");
        assert_eq!(r.get("infoset"), "0", "{ctx}");

        let mut dev = Device::unprepared();
        preset(&mut dev, r);
        let before = flags(&dev);

        let user_buffer = r.get("ub") == "1";
        let report_id: u8 = r.dec("rid");
        let blen: usize = r.dec("blen");
        let rb_present = r.get("rb") == "1";
        let rbuf = r.bytes("rbuf");
        assert!(
            rb_present || rbuf.is_empty(),
            "{ctx}: a NULL reportBuffer has no bytes"
        );
        let packet = user_buffer.then(|| {
            if rb_present {
                XferPacket::new(report_id, blen, rbuf.clone())
            } else {
                XferPacket::null_report_buffer(report_id, blen)
            }
        });

        let (code, length) = match r.get("op") {
            "get" => {
                gets += 1;
                (IOCTL_HID_GET_FEATURE, r.dec::<usize>("outlen"))
            }
            "set" => {
                sets += 1;
                (IOCTL_HID_SET_FEATURE, r.dec::<usize>("inlen"))
            }
            other => panic!("{ctx}: op {other}"),
        };
        assert_eq!(r.hex32("code"), code, "{ctx}");
        let (request, status) = dev.feature(code, length, packet);
        let after = dev.io.report_buffer(request).unwrap_or(&rbuf).to_vec();
        let information = dev.io.fw.uppers[&request].information;
        let mut expected_calls = c_calls(r.get("ops"), None);

        if code == IOCTL_HID_GET_FEATURE {
            // Information is the whole report on success (SPI-B4: C left it 0), nothing otherwise.
            let expected = match (status, report_id) {
                (STATUS_SUCCESS, 0x07) => 3,
                (STATUS_SUCCESS, 0x08) => 257,
                (STATUS_SUCCESS, _) => panic!("{ctx}: another GET succeeded"),
                _ => 0,
            };
            assert_eq!(information, expected, "{ctx}: Information");
            if status == STATUS_SUCCESS {
                expected_calls.insert(0, "WdfRequestSetInformation".to_owned());
            }
            tally.add(if status == STATUS_SUCCESS {
                GET_OK
            } else {
                GET_ERR
            });
        } else {
            assert_eq!(information, 0, "{ctx}: Information");
        }
        assert_eq!(port_calls(&dev), expected_calls, "{ctx}: calls");

        if code == IOCTL_HID_SET_FEATURE {
            if report_id == REPORTID_FUNCSWITCH && check_xfer_packet(length, user_buffer).is_ok() {
                // P3: byte 1 decides; no byte 1 -> no change; byte 1 behind a NULL buffer -> error.
                let expected = if blen < 2 || rb_present {
                    STATUS_SUCCESS
                } else {
                    STATUS_INVALID_DEVICE_REQUEST
                };
                assert_eq!(status, expected, "{ctx}: status");
                let (pio, _, _) = before;
                let flags_after = if status == STATUS_SUCCESS && blen >= 2 {
                    let switches = switches_from_byte(rbuf[1]);
                    (pio, switches.button, switches.surface)
                } else {
                    before
                };
                assert_eq!(flags(&dev), flags_after, "{ctx}: flags");
                assert_eq!(chg(&rbuf, &after), r.get("chg"), "{ctx}: chg");
                tally.add(SET_SELECTIVE);
                continue;
            }
            tally.add(if status == STATUS_SUCCESS {
                SET_OK
            } else {
                SET_ERR
            });
        }
        assert_eq!(status, r.status("status"), "{ctx}: status");
        if code == IOCTL_HID_GET_FEATURE && report_id == REPORTID_PTPHQA && status == STATUS_SUCCESS
        {
            let mut expected = rbuf;
            expected[..HQA_REPORT_LEN].copy_from_slice(&HQA_REPORT);
            assert_eq!(after, expected, "{ctx}: certification report");
        } else {
            assert_eq!(chg(&rbuf, &after), r.get("chg"), "{ctx}: chg");
        }
        let expect_flags = (
            r.get("pio_out") == "1",
            r.get("prb_out") == "1",
            r.get("prt_out") == "1",
        );
        assert_eq!(
            flags(&dev),
            expect_flags,
            "{ctx}: flags (before {before:?})"
        );
    }
    assert_eq!((gets, sets), (278, 294));
    assert_eq!(tally.get(SET_SELECTIVE), 13);
    assert_eq!(tally.get(GET_OK), 12);
    assert_eq!(tally.get(GET_ERR), 266);
    assert_eq!(tally.get(SET_OK), 21);
    assert_eq!(tally.get(SET_ERR), 260);
    assert_eq!(tally.total(), 572);
}
