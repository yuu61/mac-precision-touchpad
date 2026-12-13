//! Replays `fixtures/ioctl.txt`: `FilterEvtIoIntDeviceControl` routing for every probed internal
//! IOCTL code on a started Bluetooth device.
//!
//! `IOCTL_HID_GET_STRING` changed with the data source: C forwarded it to the PDO (through the detour),
//! the port answers it from the strings it read from the vendor collection (`string.rs`).

use super::common;

use super::model::{Feature, completed, device, hid_strings, upper};
use amtptp_usb_bt::bluetooth::io::dispatch_internal_ioctl;
use amtptp_usb_bt::bluetooth::{DeviceState, REPORT_DESCRIPTOR};
use common::*;

use amtptp_core::hid::ioctl::{
    IOCTL_HID_GET_FEATURE, IOCTL_HID_GET_REPORT_DESCRIPTOR, IOCTL_HID_GET_STRING,
    IOCTL_HID_SET_FEATURE,
};

const TOTAL: usize = 519;

#[test]
fn replay_ioctl_routing() {
    let recs = load("ioctl.txt");
    assert_eq!(recs.len(), TOTAL);
    let mut tally = Tally::default();
    for r in &recs {
        let code = r.num("code") as u32;
        let outlen = r.num("outlen") as usize;
        let inlen = r.num("inlen") as usize;
        let state = DeviceState::with(&started());
        let mut m = device();
        // The output buffer is `outlen` bytes prefilled with 0xCC.
        let req = upper(&mut m, outlen, 0xCC);
        let feature = match code {
            IOCTL_HID_GET_FEATURE => Some(Feature {
                rid: 0x07,
                buf: vec![0; 3],
                rblen: 3,
            }),
            IOCTL_HID_SET_FEATURE => Some(Feature {
                rid: 0x04,
                buf: vec![0x04, 0x03],
                rblen: 2,
            }),
            _ => None,
        };
        if let Some(feature) = feature {
            m.ext.features.insert(req, feature);
        }
        if code == IOCTL_HID_GET_STRING {
            // The source's product string, "Magic Trackpad" and its NUL in UTF-16: 30 bytes.
            m.ext.strings = Some(hid_strings("Maker", "Magic Trackpad", "SERIAL"));
            m.ext.string_request = 0x0409_000F;
            dispatch_internal_ioctl(&mut m, &state, req, outlen, inlen, code);
            assert_eq!(r.get("disp"), "forwarded", "{}", r.case());
            assert_eq!(
                m.fw.calls,
                [
                    "WdfRequestGetParameters(u1)",
                    "WdfSpinLockAcquire(strings)",
                    "WdfSpinLockRelease(strings)",
                    "WdfRequestRetrieveOutputBuffer(u1,min=30)=00000000",
                    "WdfRequestSetInformation(u1,30)",
                    "WdfRequestComplete(u1,00000000,info=30)",
                ],
                "{}",
                r.case()
            );
            assert_eq!(completed(&m, req), Some((0, 30)), "{}", r.case());
            tally.add("GET_STRING answered from the data source");
            continue;
        }
        dispatch_internal_ioctl(&mut m, &state, req, outlen, inlen, code);

        let done = completed(&m, req);
        let disp = match (done, m.fw.parked.contains(&req)) {
            (Some(_), false) => "completed",
            (None, true) => "queued",
            (None, false) => panic!("{}: neither completed nor queued", r.case()),
            (Some(_), true) => panic!("{}: completed and queued", r.case()),
        };
        assert_eq!(disp, r.get("disp"), "{}", r.case());
        if let Some((s, info)) = done {
            assert_eq!(st(s), r.get("status"), "{}", r.case());
            let want_info = if code == IOCTL_HID_GET_REPORT_DESCRIPTOR && s == 0 {
                REPORT_DESCRIPTOR.len() as i128
            } else if code == IOCTL_HID_GET_FEATURE && s == 0 {
                // HF-B21: the 3 bytes of report 0x07 (C left Information untouched).
                3
            } else {
                r.num("info")
            };
            assert_eq!(info as i128, want_info, "{}", r.case());
        } else {
            assert_eq!(r.get("status"), "-");
            assert_eq!(r.get("info"), "-");
        }
        if let Some(changed) = r.opt("out_changed") {
            let any = m.fw.uppers[&req].output.iter().any(|&b| b != 0xCC);
            assert_eq!(u8::from(any).to_string(), changed, "{}", r.case());
        }
        if r.opt("ev").is_some() {
            let want_ev: Vec<String> = events(r)
                .into_iter()
                .flat_map(|ev| {
                    if code == IOCTL_HID_GET_REPORT_DESCRIPTOR {
                        vec![
                            ev.replace("len=493", "len=511")
                                .replace("info=493", "info=511"),
                        ]
                    } else if code == IOCTL_HID_GET_FEATURE
                        && ev == "WdfRequestComplete(req=upper1,status=0x00000000,info=23130)"
                    {
                        vec![
                            "WdfRequestSetInformation(req=upper1,info=3)".to_owned(),
                            ev.replace("info=23130", "info=3"),
                        ]
                    } else {
                        vec![ev]
                    }
                })
                .collect();
            assert_eq!(port_calls(&m.fw.calls), c_calls(&want_ev), "{}", r.case());
            tally.add("routing + ev");
        } else {
            // Sweep codes record no ev: the only call must be the NOT_SUPPORTED completion.
            assert_eq!(m.fw.calls.len(), 1, "{}", r.case());
            tally.add("routing (sweep, no ev)");
        }
    }
    let total = tally.assert_counts(&[
        ("routing + ev", 27),
        ("GET_STRING answered from the data source", 1),
        ("routing (sweep, no ev)", 491),
    ]);
    assert_eq!(total, TOTAL);
}
