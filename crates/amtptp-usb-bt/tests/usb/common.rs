//! Shared fixture parsing and accounting for the oracle-fixture replay tests.
//!
//! Fixture format (tests/usb/fixtures/README.md): one record per line, fields separated by one space, each
//! field split at its first `=`; byte strings are lowercase hex, `-` = empty/none.
#![allow(
    dead_code,
    reason = "Each integration test target uses a different subset of these helpers"
)]

use std::collections::BTreeMap;

use amtptp_core::hid::descriptor::{FINGER_SEPARATOR_LEN, TOUCHPAD_TLC_HEADER_LEN};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::Completion;
use amtptp_core::io::requests::{Answer, Failure, Step};
use amtptp_usb_bt::ptp::descriptor::{FINGER_COLLECTION_U32_ID_LEN, FINGER_HEAD_U32_ID_LEN};
use amtptp_usb_bt::usb::config::{UsbModel, config_index_for_pid};
use amtptp_usb_bt::usb::dispatch::{Dispatched, dispatch_internal_ioctl};
use amtptp_usb_bt::usb::hid::{self, HID_DESCRIPTOR, REPORT_DESCRIPTOR_LEN};
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::state::{DeviceState, UsbDeviceIds};

use super::fake::FakeHw;
use super::model::{Usb, completion};

#[path = "../../../amtptp-core/tests/support/fixture.rs"]
mod format;
pub use format::{Tally, hex, to_hex};

#[path = "../../../amtptp-core/tests/support/legacy_descriptor.rs"]
mod legacy_descriptor;
use legacy_descriptor::undo_shared_fixes;

/// One fixture line.
pub struct Record {
    pub line_no: usize,
    pub fields: Vec<(String, String)>,
}

impl Record {
    pub fn parse(line_no: usize, line: &str) -> Self {
        Self {
            line_no,
            fields: format::fields(line_no, line),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn req(&self, key: &str) -> &str {
        self.get(key)
            .unwrap_or_else(|| panic!("line {}: missing field {key}", self.line_no))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.fields.iter().map(|(k, _)| k.as_str())
    }

    /// The `tags` field as a list (`-` = none).
    pub fn tags(&self) -> Vec<&str> {
        match self.get("tags") {
            None | Some("-") => Vec::new(),
            Some(t) => t.split(',').collect(),
        }
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags().contains(&tag)
    }

    /// `case=` or `scenario=`+`step=`, for messages.
    pub fn id(&self) -> String {
        match (self.get("case"), self.get("scenario"), self.get("step")) {
            (Some(c), _, _) => c.to_owned(),
            (None, Some(s), Some(st)) => format!("{s}#{st}"),
            _ => format!("line {}", self.line_no),
        }
    }
}

/// Loads `tests/usb/fixtures/<name>` (read-only).
pub fn load(name: &str) -> Vec<Record> {
    format::records(env!("CARGO_MANIFEST_DIR"), "usb", name)
        .into_iter()
        .map(|(line_no, fields)| Record { line_no, fields })
        .collect()
}

/// `0x...` hex or decimal, as u64.
pub fn num(s: &str) -> u64 {
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).expect("hex number"),
        None => s.parse().expect("decimal number"),
    }
}

/// `0x%08x` NTSTATUS → i32.
pub fn status(s: &str) -> i32 {
    num(s) as u32 as i32
}

/// NTSTATUS → `0x%08x`.
pub fn status_str(s: i32) -> String {
    format!("0x{:08x}", s as u32)
}

/// `k:v,k:v` → map (`st_in` / `st_out` / `ctx_out` / req fields).
pub fn kv(s: &str) -> BTreeMap<String, String> {
    s.split(',')
        .map(|p| {
            let (k, v) = p
                .split_once(':')
                .unwrap_or_else(|| panic!("bad kv item {p:?}"));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

/// Whether C's `UsbKm` table had a row of its own for this model. It held only the T2 rows, which are
/// the ones with the minor-axis tip threshold; C answered the other product IDs with its fallback row
/// (`cfg:0xffff` in the records).
pub fn in_c_table(model: &UsbModel) -> bool {
    model.minor_tip.is_some()
}

pub const C_REPORT_DESCRIPTOR_LEN: usize = 493;
pub const REPORT_DESCRIPTOR_DELTA: usize = REPORT_DESCRIPTOR_LEN - C_REPORT_DESCRIPTOR_LEN;

/// Projects a clean 511-byte T2 report descriptor back to the 493-byte C descriptor.
pub fn to_legacy_c_u32(bytes: &[u8], is_t2_13: bool) -> Vec<u8> {
    let mut patched = bytes.to_vec();
    let step = FINGER_COLLECTION_U32_ID_LEN + FINGER_SEPARATOR_LEN;
    if is_t2_13 {
        // Step 2 (KM-B21): 13-inch T2 (0x027a/0x027b) uses 12992x7855 (1352x836); C used 20000x12000.
        for finger in 0..5 {
            let base = TOUCHPAD_TLC_HEADER_LEN + finger * step + FINGER_HEAD_U32_ID_LEN;
            assert_eq!(&patched[base + 3..base + 5], &12992_u16.to_le_bytes());
            patched[base + 3..base + 5].copy_from_slice(&20000_u16.to_le_bytes());
            assert_eq!(&patched[base + 14..base + 16], &1352_u16.to_le_bytes());
            patched[base + 14..base + 16].copy_from_slice(&1300_u16.to_le_bytes());
            assert_eq!(&patched[base + 21..base + 23], &836_u16.to_le_bytes());
            patched[base + 21..base + 23].copy_from_slice(&850_u16.to_le_bytes());
            assert_eq!(&patched[base + 24..base + 26], &7855_u16.to_le_bytes());
            patched[base + 24..base + 26].copy_from_slice(&12000_u16.to_le_bytes());
        }
    }
    undo_shared_fixes(&patched, FINGER_COLLECTION_U32_ID_LEN)
}

/// The calls of the model in the records' notation (README "ops"): `c_outlen` is the record's
/// output length, and `c_len` gives C's length for one of the port's (the report descriptor's).
pub fn c_ops(calls: &[String], c_outlen: usize, c_len: impl Fn(usize) -> usize) -> String {
    calls
        .iter()
        .map(|call| {
            let (name, rest) = call.split_once('(').expect("a call");
            let (args, result) = rest.split_once(')').expect("a call");
            let args: Vec<&str> = args.split(',').collect();
            let result = result.strip_prefix('=').unwrap_or_default();
            let ok = result == "00000000";
            let arg = |key: &str| {
                args.iter()
                    .find_map(|a| a.strip_prefix(key)?.parse::<usize>().ok())
                    .unwrap_or_else(|| panic!("{call}: {key}"))
            };
            match name {
                "WdfRequestRetrieveOutputMemory" if ok => format!("retrieve_outmem:len={c_outlen}"),
                "WdfRequestRetrieveOutputMemory" => format!("retrieve_outmem:st=0x{result}"),
                "WdfRequestRetrieveOutputBuffer" if ok => {
                    format!("retrieve_outbuf:min={},len={c_outlen}", arg("min="))
                }
                "WdfRequestRetrieveOutputBuffer" => {
                    format!("retrieve_outbuf:min={},st=0x{result}", arg("min="))
                }
                "WdfMemoryCopyFromBuffer" => {
                    format!("mem_copy_from:off=0,n={},st=0x{result}", c_len(arg("len=")))
                }
                "WdfRequestSetInformation" => format!("set_info:{}", c_len(arg(""))),
                "WdfRequestComplete" => {
                    format!("complete:st=0x{},info={}", args[1], c_len(arg("info=")))
                }
                other => panic!("{other}: not a call of the records"),
            }
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Replays one descriptor/attributes IOCTL through the dispatcher on the model. Returns the bucket.
///
/// The output-buffer retrieval is the framework's: `WdfRequestRetrieveOutputMemory` fails with
/// `STATUS_BUFFER_TOO_SMALL` for a zero-length buffer, `WdfRequestRetrieveOutputBuffer(.., 32, ..)` below
/// 32 bytes (README "Fake framework"); the model does the same.
pub fn replay_descriptor_ioctl(r: &Record) -> &'static str {
    let id = r.id();
    let code = num(r.req("ioctl")) as u32;
    let route = InternalIoctl::from_code(code);
    let c_outlen = num(r.req("outlen")) as usize;
    let outlen = if route == InternalIoctl::GetReportDescriptor
        && (C_REPORT_DESCRIPTOR_LEN - 1..=C_REPORT_DESCRIPTOR_LEN + 1).contains(&c_outlen)
    {
        c_outlen + REPORT_DESCRIPTOR_DELTA
    } else {
        c_outlen
    };
    let prefill = hex(r.req("prefill"))[0];
    let state = DeviceState::new();
    state.on_device_create();
    if r.req("prepared") == "1" {
        // Bring-up to D0 with the record's device descriptor, through the core lifecycle.
        let mut hw = FakeHw::new(0);
        hw.ids = UsbDeviceIds {
            vendor_id: num(r.req("vid")) as u16,
            product_id: num(r.req("pid")) as u16,
            bcd_device: num(r.req("bcd")) as u16,
        };
        assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0, "{id}");
        assert_eq!(
            lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
            0,
            "{id}"
        );
        assert_eq!(state.usb_device_ids(), hw.ids, "{id}");
        assert_eq!(
            state.config_index(),
            Some(config_index_for_pid(hw.ids.product_id)),
            "{id}"
        );
    }
    let mut io = Usb::default();
    let request = io.new_upper(vec![prefill; outlen]);
    let dispatched = dispatch_internal_ioctl(&mut io, &state, request, outlen, code);
    let Dispatched::Answered(Answer::Output(answer)) = dispatched else {
        panic!("{id}: {dispatched:?}");
    };
    let completion = completion(&io, request).expect("completed");
    let out = io.fw.uppers[&request].output.clone();
    let c_len = |n| {
        if route == InternalIoctl::GetReportDescriptor && n == REPORT_DESCRIPTOR_LEN {
            C_REPORT_DESCRIPTOR_LEN
        } else {
            n
        }
    };
    assert_eq!(
        c_ops(&io.take_calls(), c_outlen, c_len),
        r.req("ops"),
        "{id}: ops"
    );
    let framework = matches!(
        answer,
        Err(Failure {
            step: Step::RetrieveOutputMemory | Step::RetrieveOutputBuffer,
            ..
        })
    );
    assert_eq!(r.req("completed"), "1", "{id}");
    let expected_info = if completion.status == 0 && route == InternalIoctl::GetReportDescriptor {
        num(r.req("info")) as usize + REPORT_DESCRIPTOR_DELTA
    } else {
        num(r.req("info")) as usize
    };
    assert_eq!(
        completion,
        Completion {
            status: status(r.req("status")),
            information: expected_info
        },
        "{id}"
    );
    let mut expected = hex(r.req("out"));
    match (completion.status, route) {
        (0, InternalIoctl::GetDeviceAttributes) => {
            expected[10..32].fill(0);
            assert_eq!(out, expected, "{id}: output buffer");
        }
        (0, InternalIoctl::GetDeviceDescriptor) => {
            assert_eq!(&out[..9], &HID_DESCRIPTOR, "{id}: HID descriptor");
            expected[7..9].copy_from_slice(&(REPORT_DESCRIPTOR_LEN as u16).to_le_bytes());
            assert_eq!(out, expected, "{id}: output buffer");
        }
        (0, InternalIoctl::GetReportDescriptor) => {
            assert_eq!(
                &out[..REPORT_DESCRIPTOR_LEN],
                hid::report_descriptor_for(state.config()),
                "{id}: report descriptor"
            );
            let is_t2_13 = matches!(state.config().identification, 0x027a | 0x027b);
            if in_c_table(state.config()) {
                assert_eq!(
                    to_legacy_c_u32(&out[..REPORT_DESCRIPTOR_LEN], is_t2_13),
                    expected[..C_REPORT_DESCRIPTOR_LEN],
                    "{id}: legacy C projection"
                );
            } else {
                assert_eq!(&out[..REPORT_DESCRIPTOR_LEN], &state.config().descriptor);
            }

            assert!(
                out[REPORT_DESCRIPTOR_LEN..].iter().all(|&b| b == prefill)
                    && expected[C_REPORT_DESCRIPTOR_LEN..]
                        .iter()
                        .all(|&b| b == prefill),
                "{id}: trailing prefill"
            );
        }
        (_, InternalIoctl::GetReportDescriptor) => {
            assert!(
                out.iter().all(|&b| b == prefill) && expected.iter().all(|&b| b == prefill),
                "{id}: untouched prefill"
            );
        }
        _ => {
            assert_eq!(out, expected, "{id}: output buffer");
        }
    }
    assert_eq!(r.req("qdepth_before"), "0", "{id}");
    assert_eq!(r.req("qdepth_after"), "0", "{id}");
    if framework {
        "ioctl/framework_retrieval_status"
    } else {
        "ioctl/driver"
    }
}
