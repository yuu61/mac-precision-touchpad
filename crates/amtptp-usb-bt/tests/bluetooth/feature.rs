//! Replays `fixtures/feature.txt`: `GET/SET_FEATURE` for all 256 report IDs, every SET payload byte
//! for 0x04 and 0x06, size and NULL edges, and the spec D.5 rows.
//!
//! SET 0x06 is fixed (P3): bit 0 of byte 1 is the Surface Switch (`PtpReportTouch`) and bit 1 the Button
//! Switch (`PtpReportButton`); C applied them the other way round. A report without byte 1 changes
//! nothing (C, and the P2 port, turned both off).
//!
//! A GET that succeeds sets `Information` to the report's length (HF-B21): C left it untouched.

use super::common;

use super::model::framework::requests::XferPacket;
use super::model::{completed, device, upper};
use amtptp_usb_bt::bluetooth::DeviceState;
use amtptp_usb_bt::bluetooth::io::dispatch_internal_ioctl;
use common::*;

use amtptp_core::hid::common::REPORTID_PTPHQA;
use amtptp_core::hid::feature::{DEVICE_CAPS_REPORT, HQA_REPORT, HQA_REPORT_LEN};
use amtptp_core::hid::status::STATUS_INVALID_BUFFER_SIZE;

const TOTAL: usize = 1588;
const P3_SWAPPED: &str = "P3: SET 0x06 Surface = bit 0, Button = bit 1 (C swapped)";
const P3_NO_BYTE: &str = "P3: SET 0x06 without byte 1 changes nothing (oob)";
const SHORT_04: &str =
    "HF-B23: SET 0x04 without byte 1 fails with STATUS_INVALID_BUFFER_SIZE (oob)";
/// Successful SET 0x06 records that carry byte 1.
const SWAPPED_06: usize = 516;
/// Successful GET records (0x07: 10, 0x08: 5).
const GETS: usize = 15;

#[test]
fn replay_feature_reports() {
    let recs = load("feature.txt");
    assert_eq!(recs.len(), TOTAL);
    let mut tally = Tally::default();
    let mut gets = 0;
    for r in &recs {
        let mut snap = started();
        snap.ptp_input_on = r.get("inp_on_in") == "1";
        snap.ptp_report_touch = r.get("touch_in") == "1";
        snap.ptp_report_button = r.get("btn_in") == "1";
        let state = DeviceState::with(&snap);

        let rblen = r.num("rblen") as usize;
        let buf_in = r.bytes("buf_in");
        let oob = r.opt("oob") == Some("1");
        // The physical buffer is at least `rblen` bytes (README 4.3), except `oob` (rblen < 2) and
        // SET `set-mode-rblen300`, where only 2 bytes were allocated. The glue copies only the
        // first min(rblen, 2) bytes of a SET and writes a GET reply only inside `rblen`, so the
        // buffer is used as allocated.
        let buf = buf_in.clone();
        assert!(
            buf.len() >= rblen || r.get("op") == "set",
            "{}: GET buffer shorter than rblen",
            r.case()
        );
        let mut m = device();
        let req = upper(&mut m, 0, 0);
        if r.get("ub") == "1" {
            m.fw.packets
                .insert(req, XferPacket::new(r.num("rid") as u8, rblen, buf));
        }
        dispatch_internal_ioctl(
            &mut m,
            &state,
            req,
            r.num("outlen") as usize,
            r.num("inlen") as usize,
            r.num("ioctl") as u32,
        );

        // The framework calls are the completion and, for a GET that succeeds, the Information
        // (HF-B21: C never set it).
        let (s, info) = completed(&m, req).expect("completed");
        let got = (r.get("op") == "get" && s == 0).then(|| match r.num("rid") {
            0x07 => DEVICE_CAPS_REPORT.len(),
            0x08 => HQA_REPORT_LEN,
            rid => panic!("{}: GET 0x{rid:02x} succeeded", r.case()),
        });
        assert_eq!(
            m.fw.calls.len(),
            1 + usize::from(got.is_some()),
            "{}",
            r.case()
        );
        // HF-B23: a SET 0x04 without byte 1 fails, where C read past the report.
        let short_04 = oob && r.get("op") == "set" && r.num("rid") == 0x04;
        if short_04 {
            assert_eq!(r.get("status"), "0x00000000", "{}: C record", r.case());
            assert_eq!(s, STATUS_INVALID_BUFFER_SIZE, "{}", r.case());
        } else {
            assert_eq!(st(s), r.get("status"), "{}", r.case());
        }
        assert_eq!(r.num("info"), i128::from(INFO_IN as u32), "{}: C", r.case());
        if let Some(len) = got {
            assert_eq!(
                m.fw.calls[0],
                format!("WdfRequestSetInformation(u1,{len})"),
                "{}",
                r.case()
            );
            assert_eq!(info, len, "{}", r.case());
            gets += 1;
        } else {
            assert_eq!(info, INFO_IN, "{}", r.case());
        }
        let mut buf_out = r.bytes("buf_out");
        if r.get("op") == "get" && r.num("rid") == i128::from(REPORTID_PTPHQA) && s == 0 {
            buf_out[..HQA_REPORT_LEN].copy_from_slice(&HQA_REPORT);
        }
        if let Some(buffer) = m.report_buffer(req) {
            assert_eq!(buffer[..buf_out.len()], buf_out[..], "{}", r.case());
        } else {
            assert_eq!(buf_out, buf_in);
        }

        let out = state.snapshot();
        let (c_inp, c_touch, c_btn) = (
            r.get("inp_on_out") == "1",
            r.get("touch_out") == "1",
            r.get("btn_out") == "1",
        );
        let applied_06 = r.get("op") == "set" && r.num("rid") == 0x06 && s == 0;
        if applied_06 && !oob {
            // P3: the port's switches are the C switches exchanged.
            assert_eq!(out.ptp_input_on, c_inp, "{}", r.case());
            assert_eq!(
                (out.ptp_report_touch, out.ptp_report_button),
                (c_btn, c_touch),
                "{}",
                r.case()
            );
            tally.add(P3_SWAPPED);
        } else if oob && r.num("rid") == 0x06 {
            // HF-B23: C read reportBuffer[1] past reportBufferLen (it held 03 here). P3: no byte 1, no
            // change.
            assert_eq!(buf_in.get(1), Some(&0x03), "{}", r.case());
            assert!(c_touch && c_btn, "C read 03");
            assert_eq!(out.ptp_input_on, c_inp);
            assert_eq!(
                (out.ptp_report_touch, out.ptp_report_button),
                (snap.ptp_report_touch, snap.ptp_report_button),
                "{}",
                r.case()
            );
            tally.add(P3_NO_BYTE);
        } else if short_04 {
            // HF-B23: C read reportBuffer[1] past reportBufferLen (it held 03 here) and turned PTP
            // input on. HF-B23: the request fails with STATUS_INVALID_BUFFER_SIZE and changes nothing.
            assert_eq!(buf_in.get(1), Some(&0x03), "{}", r.case());
            assert!(c_inp, "C read 03");
            assert_eq!(out.ptp_input_on, snap.ptp_input_on, "{}", r.case());
            assert_eq!(
                (out.ptp_report_touch, out.ptp_report_button),
                (c_touch, c_btn)
            );
            tally.add(SHORT_04);
        } else {
            assert_eq!(
                (
                    out.ptp_input_on,
                    out.ptp_report_touch,
                    out.ptp_report_button
                ),
                (c_inp, c_touch, c_btn),
                "{}",
                r.case()
            );
            tally.add("exact");
        }
        // Nothing else in the device state changes.
        let mut rest = out;
        rest.ptp_input_on = snap.ptp_input_on;
        rest.ptp_report_touch = snap.ptp_report_touch;
        rest.ptp_report_button = snap.ptp_report_button;
        assert_eq!(rest, snap);
    }
    let total = tally.assert_counts(&[
        ("exact", 1584 - SWAPPED_06),
        (SHORT_04, 2),
        (P3_SWAPPED, SWAPPED_06),
        (P3_NO_BYTE, 2),
    ]);
    assert_eq!(total, TOTAL);
    assert_eq!(gets, GETS);
}

/// A packet whose `reportBuffer` is NULL follows the rule all three drivers share (the NULL
/// `reportBuffer` row of `docs/rust-port/hidfilter.md`): the ID and the length decide first, then the
/// NULL buffer fails where a byte of the report would be touched. Nothing is written, applied or set as `Information`. No C record has one
/// (C dereferenced it).
#[test]
fn a_null_report_buffer_follows_the_shared_rule() {
    use amtptp_core::hid::ioctl::{IOCTL_HID_GET_FEATURE, IOCTL_HID_SET_FEATURE};
    use amtptp_core::hid::status::{STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS};

    for (ioctl, rid, rblen, status) in [
        (
            IOCTL_HID_GET_FEATURE,
            0x07,
            3,
            STATUS_INVALID_DEVICE_REQUEST,
        ),
        (
            IOCTL_HID_GET_FEATURE,
            0x08,
            257,
            STATUS_INVALID_DEVICE_REQUEST,
        ),
        (IOCTL_HID_GET_FEATURE, 0x07, 2, STATUS_INVALID_BUFFER_SIZE),
        (
            IOCTL_HID_SET_FEATURE,
            0x04,
            2,
            STATUS_INVALID_DEVICE_REQUEST,
        ),
        (
            IOCTL_HID_SET_FEATURE,
            0x06,
            2,
            STATUS_INVALID_DEVICE_REQUEST,
        ),
        (IOCTL_HID_SET_FEATURE, 0x04, 1, STATUS_INVALID_BUFFER_SIZE),
        (IOCTL_HID_SET_FEATURE, 0x06, 1, STATUS_SUCCESS),
    ] {
        let snap = started();
        let state = DeviceState::with(&snap);
        let mut m = device();
        let req = upper(&mut m, 0, 0);
        m.fw.packets
            .insert(req, XferPacket::null_report_buffer(rid, rblen));
        dispatch_internal_ioctl(&mut m, &state, req, 16, 16, ioctl);
        let case = format!("0x{ioctl:08x} 0x{rid:02x} rblen {rblen}");
        assert_eq!(completed(&m, req), Some((status, INFO_IN)), "{case}");
        assert_eq!(m.fw.calls.len(), 1, "{case}: only the completion");
        assert_eq!(state.snapshot(), snap, "{case}: nothing applied");
    }
}

/// A reply the glue could not write fails the request with `STATUS_INVALID_DEVICE_REQUEST` and no
/// `Information` (not reachable: the rule replies only for a report buffer that is there and holds
/// the report; here the model's buffer is shorter than the length it declares).
#[test]
fn a_reply_that_could_not_be_written_fails() {
    use amtptp_core::hid::ioctl::IOCTL_HID_GET_FEATURE;
    use amtptp_core::hid::status::STATUS_INVALID_DEVICE_REQUEST;

    let state = DeviceState::with(&started());
    let mut m = device();
    let req = upper(&mut m, 0, 0);
    m.fw.packets
        .insert(req, XferPacket::new(0x07, 3, vec![0xAA; 2]));
    dispatch_internal_ioctl(&mut m, &state, req, 16, 16, IOCTL_HID_GET_FEATURE);
    assert_eq!(
        completed(&m, req),
        Some((STATUS_INVALID_DEVICE_REQUEST, INFO_IN))
    );
    assert_eq!(m.fw.calls.len(), 1, "only the completion");
    assert_eq!(m.report_buffer(req), Some(&[0xAA; 2][..]));
}

/// A `SET_FEATURE` that turns surface reports off (mouse mode, or the Surface Switch off) forgets
/// the contacts the host last saw, as the host is sent none then; one that leaves them on keeps
/// them, and so does one that does not decode, even with surface reports off (as before C01).
#[test]
fn surface_reports_off_forget_the_contacts() {
    use amtptp_core::domain::{Contact, ContactMatching, Reporting, report_input};
    use amtptp_core::hid::ioctl::IOCTL_HID_SET_FEATURE;
    use amtptp_core::hid::status::{STATUS_NOT_SUPPORTED, STATUS_SUCCESS};

    for (surface_on, report, status, forgotten) in [
        (true, &[6_u8, 0][..], STATUS_SUCCESS, true),
        (true, &[6, 2], STATUS_SUCCESS, true),
        (true, &[6, 1], STATUS_SUCCESS, false),
        (true, &[6, 3], STATUS_SUCCESS, false),
        (true, &[4, 0], STATUS_SUCCESS, true),
        (true, &[4, 3], STATUS_SUCCESS, false),
        (false, &[9, 0], STATUS_NOT_SUPPORTED, false),
    ] {
        let state = DeviceState::with(&started());
        if !surface_on {
            state
                .reporting()
                .apply(amtptp_core::domain::FeatureChange::SelectiveReporting(
                    Reporting {
                        surface: false,
                        button: false,
                    },
                ));
        }
        let mut m = device();
        let _frame = report_input(
            &mut m.pipeline.delivery.contacts,
            ContactMatching::Position,
            &[Contact {
                tip_switch: true,
                confidence: true,
                ..Contact::EMPTY
            }],
            false,
            Reporting::POWER_ON,
        );
        assert!(m.pipeline.delivery.contacts.has_active_contacts());
        let req = upper(&mut m, 0, 0);
        m.fw.packets.insert(
            req,
            XferPacket::new(report[0], report.len(), report.to_vec()),
        );
        dispatch_internal_ioctl(&mut m, &state, req, 16, 16, IOCTL_HID_SET_FEATURE);
        assert_eq!(completed(&m, req), Some((status, INFO_IN)), "{report:?}");
        assert_eq!(
            m.pipeline.delivery.contacts.has_active_contacts(),
            !forgotten,
            "{report:?}"
        );
    }
}
