//! Replays `tests/usb/fixtures/ioctl.txt` (61 records): dispatcher routing for every code, `READ_REPORT`
//! pend / forward failure, FIFO service of pended reads, `EvtIoStop`, `ReadersFailed`.

use super::common;
use super::dispatch;
use amtptp_core::hid::ioctl::IOCTL_HID_GET_STRING;

use super::fake::FakeHw;
use super::model::framework::Upper;
use super::model::framework::requests::XferPacket;
use super::model::{Usb, UsbFramework, completion, with_parked_reads};
use amtptp_core::hid::ioctl::InternalIoctl;
use amtptp_core::hid::status::Completion;
use amtptp_usb_bt::usb::dispatch::{Dispatched, dispatch_internal_ioctl};
use amtptp_usb_bt::usb::lifecycle::{
    self, IoStopAction, MAX_READER_RESTARTS, ReaderFailureAction, io_stop, on_readers_failed,
};
use amtptp_usb_bt::usb::reader::{Escalation, interrupt_packet};
use amtptp_usb_bt::usb::state::DeviceState;
use common::{Record, Tally, c_ops, hex, kv, load, num, replay_descriptor_ioctl, status, to_hex};

fn completion_of(r: &Record) -> Completion {
    Completion {
        status: status(r.req("status")),
        information: num(r.req("info")) as usize,
    }
}

fn replay_route(r: &Record) -> &'static str {
    let id = r.id();
    let code = num(r.req("ioctl")) as u32;
    let outlen = r.get("outlen").map_or(0, |n| num(n) as usize);
    let state = DeviceState::new();
    match InternalIoctl::from_code(code) {
        InternalIoctl::GetDeviceDescriptor
        | InternalIoctl::GetReportDescriptor
        | InternalIoctl::GetDeviceAttributes => {
            let bucket = replay_descriptor_ioctl(r);
            assert_eq!(bucket, "ioctl/driver", "{id}");
            "route/descriptor"
        }
        InternalIoctl::ReadReport => {
            // The dispatcher parks the read (`park_upper_read`), with the record's injected status
            // for `WdfRequestForwardToIoQueue`.
            let mut io = Usb::new(UsbFramework::default());
            let upper = io.new_upper(vec![0xcc; outlen]);
            let inject = r.get("inject");
            io.faults.park =
                inject.map(|i| status(i.strip_prefix("fwd_to_queue:").expect("inject")));
            let Dispatched::Read(parked) =
                dispatch_internal_ioctl(&mut io, &state, upper, outlen, code)
            else {
                panic!("{id}: not parked");
            };
            assert_eq!(
                io.fw.parked.len(),
                num(r.req("qdepth_after")) as usize,
                "{id}"
            );
            if inject.is_none() {
                // Pending, not completed, one more queued request; its buffer untouched.
                assert!(parked, "{id}");
                assert_eq!(r.req("completed"), "0", "{id}");
                assert_eq!(r.req("qdepth_before"), "0", "{id}");
                assert_eq!(completion(&io, upper), None, "{id}");
                assert_eq!(
                    hex(r.req("out")),
                    io.fw.uppers[&upper].output,
                    "{id}: untouched"
                );
                assert_eq!(r.req("ops"), "fwd_to_queue:queue=1", "{id}");
                "route/read_report_pended"
            } else {
                // The forward failed with the framework's status: completed with it.
                assert!(!parked, "{id}");
                assert_eq!(r.req("completed"), "1", "{id}");
                assert_eq!(completion(&io, upper), Some(completion_of(r)), "{id}");
                "route/read_report_forward_failed"
            }
        }
        route @ (InternalIoctl::GetFeature | InternalIoctl::SetFeature) => {
            // A valid HID_XFER_PACKET with report id 0x55 (README "route").
            let report_id = num(r.req("xfer_report_id")) as u8;
            let inlen = num(r.req("inlen")) as usize;
            let packet = Some(XferPacket::new(report_id, 8, vec![0; 8]));
            let mut io = Usb::default();
            let (_, completion) = if route == InternalIoctl::GetFeature {
                dispatch::get_feature(&mut io, &state, outlen, packet)
            } else {
                let mut hw = FakeHw::new(0x027a);
                let answer = dispatch::set_feature(&mut io, &state, &mut hw, inlen, packet);
                assert_eq!(hw.take_logs(), (Vec::new(), "-".to_owned()), "{id}");
                answer
            };
            assert!(io.fw.packet_reads > 0, "{id}");
            assert_eq!(r.req("completed"), "1", "{id}");
            assert_eq!(completion, completion_of(r), "{id}");
            // C read the lengths with WdfRequestGetParameters; the port has them from the
            // callback. The move to the passive-level queue is the port's.
            let calls: Vec<String> = io
                .take_calls()
                .into_iter()
                .filter(|call| !call.ends_with(",passive)=00000000"))
                .collect();
            assert_eq!(
                r.req("ops"),
                format!("get_params|wdm_get_irp|{}", c_ops(&calls, outlen, |n| n)),
                "{id}"
            );
            "route/feature"
        }
        InternalIoctl::GetString => {
            assert_eq!(code, IOCTL_HID_GET_STRING);
            "route/string"
        }
        InternalIoctl::NotSupported => {
            let prefill = hex(r.req("prefill"))[0];
            let mut io = Usb::default();
            let request = io.new_upper(vec![prefill; outlen]);
            assert_eq!(
                dispatch_internal_ioctl(&mut io, &state, request, outlen, code),
                Dispatched::NotSupported,
                "{id}"
            );
            assert_eq!(r.req("completed"), "1", "{id}");
            assert_eq!(completion(&io, request), Some(completion_of(r)), "{id}");
            assert_eq!(c_ops(&io.take_calls(), outlen, |n| n), r.req("ops"), "{id}");
            assert_eq!(hex(r.req("out")), vec![prefill; outlen], "{id}: untouched");
            assert_eq!(io.fw.uppers[&request].output, vec![prefill; outlen], "{id}");
            assert_eq!(r.req("qdepth_after"), "0", "{id}");
            "route/not_supported"
        }
    }
}

/// The FIFO records are one scenario: three `READ_REPORTs` (50 bytes of 0xcc) pended, then four 1-finger
/// packets, one per record; each record shows all three requests after its packet. The device is PID
/// 0x027a (the outputs use x.min -6243 / y.max 7685).
struct Fifo {
    state: DeviceState,
    io: Usb,
    reqs: Vec<Upper>,
}

impl Fifo {
    fn new() -> Self {
        let state = DeviceState::new();
        state.on_device_create();
        let mut hw = FakeHw::new(0x027a);
        assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
        assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);
        let (io, reqs) = with_parked_reads(vec![vec![0xcc; 50]; 3]);
        Self { state, io, reqs }
    }

    fn deliver(&mut self, packet: &[u8]) {
        let _outcome = interrupt_packet(&mut self.io, &self.state, packet);
    }

    fn check(&self, r: &Record) {
        let id = r.id();
        for (i, upper) in self.reqs.iter().enumerate() {
            let req = kv(r.req(&format!("req{}", i + 1)));
            let buf = &self.io.fw.uppers[upper].output;
            assert_eq!(
                self.io.fw.parked.contains(upper),
                req["queued"] == "1",
                "{id} req{}",
                i + 1
            );
            if let Some(c) = completion(&self.io, *upper) {
                assert_eq!(req["completed"], "1", "{id} req{}", i + 1);
                assert_eq!(status(&req["status"]), c.status, "{id}");
                assert_eq!(num(&req["info"]) as usize, c.information, "{id}");
                assert_eq!(req["queued"], "0", "{id}");
            } else {
                assert_eq!(req["completed"], "0", "{id} req{}", i + 1);
                assert_eq!(req["queued"], "1", "{id}");
            }
            assert_eq!(
                to_hex(buf),
                r.req(&format!("out{}", i + 1)),
                "{id} out{}",
                i + 1
            );
        }
    }
}

#[test]
fn ioctl_fixture() {
    let records = load("ioctl.txt");
    let mut tally = Tally::default();
    let mut fifo = Fifo::new();
    let mut fifo_next = 0;
    for r in &records {
        let id = r.id();
        match r.req("kind") {
            "route" => tally.add(replay_route(r)),
            "fifo" => {
                assert_eq!(
                    r.req("case"),
                    format!("fifo-packet-{fifo_next}"),
                    "{id}: order"
                );
                fifo_next += 1;
                let packet = hex(r.req("in"));
                assert_eq!(packet.len() as u64, num(r.req("n")));
                fifo.deliver(&packet);
                fifo.check(r);
                tally.add("fifo");
            }
            "io_stop" => {
                // EvtIoStop: no WDF call, the request is neither completed nor acknowledged.
                let flags = num(r.req("action_flags")) as u32;
                assert_eq!(io_stop(flags), IoStopAction::None, "{id}");
                assert_eq!(r.req("completed"), "0", "{id}");
                assert_eq!(r.req("queued"), "1", "{id}");
                assert_eq!(r.req("ops"), "-", "{id}");
                tally.add("io_stop");
            }
            "readers_failed" => {
                let st = status(r.req("status"));
                let usbd = status(r.req("usbd_status"));
                let state = DeviceState::new();
                let mut io = Usb::default();
                assert_eq!(r.req("ret"), "1", "{id}: C restarted unconditionally");
                if st == 0xc000_009d_u32 as i32 {
                    assert_eq!(
                        on_readers_failed(&mut io, &state, st, usbd),
                        ReaderFailureAction::Stop,
                        "{id}"
                    );
                    assert_eq!(io.take_calls(), Vec::<String>::new(), "{id}");
                } else {
                    for _ in 0..MAX_READER_RESTARTS {
                        assert_eq!(
                            on_readers_failed(&mut io, &state, st, usbd),
                            ReaderFailureAction::Restart,
                            "{id}"
                        );
                        assert_eq!(io.take_calls(), ["WdfTimerStart(watchdog)"], "{id}");
                    }
                    assert_eq!(
                        on_readers_failed(&mut io, &state, st, usbd),
                        ReaderFailureAction::FailDevice,
                        "{id}"
                    );
                    assert_eq!(io.ext.escalations, [Escalation::ReaderRestarts(st)], "{id}");
                }
                // The watchdog and the failure are the port's (KM-X8); C made no WDF call.
                assert_eq!(r.req("ops"), "-", "{id}");
                tally.add("readers_failed");
            }
            other => panic!("{id}: unknown kind {other}"),
        }
    }
    tally.assert_exact(
        "ioctl.txt",
        61,
        &[
            ("fifo", 4),
            ("io_stop", 4),
            ("readers_failed", 3),
            ("route/descriptor", 3),
            ("route/feature", 2),
            ("route/not_supported", 38),
            ("route/string", 1),
            ("route/read_report_forward_failed", 3),
            ("route/read_report_pended", 3),
        ],
    );
}
