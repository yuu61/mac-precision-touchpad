//! Replays `power.txt`: 12 event sequences over `D0Entry`, SelfManagedIoInit/Restart, the recovery timer,
//! upstream reads, lower completions, `D0Exit` and framework cancellation.
//!
//! The events run the driver's own callbacks (`amtptp_core::spi::io`) on the recording framework
//! model (`model`), so the order of the framework calls is the driver's. After each step the
//! snapshot (`out_*`), the completed request and its bytes, and the framework calls are compared with
//! the record. The calls are compared by name and in order with what the C driver made (`ops`),
//! apart from the listed deliberate differences ([`PORT_ONLY_CALLS`], [`c_calls`]).
//!
//! Every `D0Exit` is preceded by `SelfManagedIoSuspend`, as KMDF calls it: it stops the recovery timer
//! and cancels the reads in flight (their completions are then stale and leave `HidQueue` alone). Five
//! sequences recorded the C driver's stop/resume defects (SPI-B12/B13: a timer that fires in D3 or after
//! a successful restart, and queued reads that wait for a lower read nobody issues). They are not
//! replayed; the tests in `recovery` run the same event scripts against the corrected
//! behaviour.

mod owed_reads;
mod recovery;
mod stale_timers;

use super::common::{Record, Tally, load, wdf_failures};
use super::model::{Device, call};
use amtptp_core::spi::io::ReadCompletion;

/// The sequences whose C behaviour was a defect (see the module docs), with their record counts.
const SUPERSEDED: [(&str, usize); 6] = [
    ("smio-fail-timer-ok-backlog", 12),
    ("smio-fail-timer-fail", 6),
    ("timer-fires-in-d3", 6),
    ("restart-fail-rearms-timer", 8),
    ("stale-timer-after-restart-ok", 9),
    ("reads-before-smio-stay-queued", 9),
];
const REPLAYED: &str = "replayed";
const REWRITTEN: &str = "superseded (SPI-B12/B13, rewritten below)";

/// Framework calls the port makes and the C driver did not, or that the C harness did not record.
const PORT_ONLY_CALLS: [&str; 9] = [
    // The backlog after a transition to configured (SPI-B13).
    "WdfIoQueueGetState",
    // SelfManagedIoSuspend stops the timers and cancels the reads in flight (SPI-B12/B14).
    "WdfTimerStop",
    "WdfObjectReference",
    "WdfRequestCancelSentRequest",
    // The read-retry timer after a lower read could not be issued.
    "WdfTimerStart(retry",
    // D0Exit switches the trackpad back to mouse mode.
    "WdfIoTargetSendInternalIoctlSynchronously(enabled=0)",
    // Made by the C driver too, but not recorded by its harness.
    "WdfRequestRetrieveOutputMemory",
    "WdfRequestRetrieveOutputBuffer",
    "WdfMemoryCopyFromBuffer",
];

/// The name of a framework call: the text before its arguments or its result.
fn name(call: &str) -> &str {
    call.split(['(', '=']).next().unwrap_or(call)
}

/// The names of the calls the port made in a step that the C driver's record can contain.
pub(super) fn port_calls(dev: &Device) -> Vec<String> {
    dev.calls
        .iter()
        .filter(|call| !PORT_ONLY_CALLS.iter().any(|only| call.starts_with(only)))
        .map(|call| name(call).to_owned())
        .collect()
}

/// The names of the calls the C driver made in a step (`ops`), as the port is expected to make them.
///
/// A read sent before the last suspend is stale in the port: its completion leaves `HidQueue` alone,
/// where the C driver went on to the queue (SPI-B14). In every replayed record the queue was empty
/// then, so the only trace of it is that one failed retrieve.
pub(super) fn c_calls(ops: &str, completion: Option<ReadCompletion>) -> Vec<String> {
    if ops == "-" {
        return Vec::new();
    }
    let mut calls: Vec<String> = ops.split(';').map(|op| name(op).to_owned()).collect();
    if completion == Some(ReadCompletion::Stale) {
        assert_eq!(
            ops.split(';').next(),
            Some("WdfIoQueueRetrieveNextRequest(hidq)=8000001a"),
            "a stale read found the queue empty in C"
        );
        calls.remove(0);
    }
    calls
}

fn check(dev: &Device, r: &Record, prefix: &str, ctx: &str) {
    assert_eq!(
        dev.status() as u32,
        r.dec::<u32>(&format!("{prefix}_ds")),
        "{ctx}: {prefix}_ds"
    );
    assert_eq!(
        dev.rt.qpc_frequency(),
        r.dec::<i64>(&format!("{prefix}_lrt")),
        "{ctx}: {prefix}_lrt"
    );
    assert_eq!(
        dev.hidq(),
        r.get(&format!("{prefix}_hidq")),
        "{ctx}: {prefix}_hidq"
    );
    assert_eq!(
        dev.inflight(),
        r.get(&format!("{prefix}_inflight")),
        "{ctx}: {prefix}_inflight"
    );
    assert_eq!(
        dev.timer(),
        r.get(&format!("{prefix}_timer")),
        "{ctx}: {prefix}_timer"
    );
}

#[test]
fn power_sequences() {
    let recs = load("power.txt");
    assert_eq!(recs.len(), 100);
    let mut tally = Tally::default();
    let mut events = Tally::default();
    let mut stale = 0;
    let mut seqs = 0;
    let mut dev = Device::new();
    for r in &recs {
        let ctx = format!("power.txt:{} {} step {}", r.line, r.case(), r.get("step"));
        if r.get("step") == "0" {
            seqs += 1;
            dev = Device::new();
        }
        if SUPERSEDED.iter().any(|(seq, _)| *seq == r.case()) {
            tally.add(REWRITTEN);
            continue;
        }
        check(&dev, r, "in", &ctx);
        let wdf = wdf_failures(r);
        let ev = r.get("ev");
        let ret = dev.step(ev, &wdf);
        events.add(match call(ev).0 {
            "D0Entry" => "D0Entry",
            "SelfManagedIoInit" | "SelfManagedIoRestart" => "SelfManagedIoInit/Restart",
            "TimerCallback" => "TimerCallback",
            "READ_REPORT" => "READ_REPORT",
            "LowerReadComplete" => "LowerReadComplete",
            "D0Exit" => "D0Exit",
            _ => "FrameworkCancelsQueued (framework action)",
        });
        assert_eq!(ret, r.get("ret"), "{ctx}: ret");
        check(&dev, r, "out", &ctx);
        match dev.last_completed() {
            Some(up) => {
                assert_eq!(r.get("completed_req"), up, "{ctx}: completed_req");
                assert_eq!(
                    dev.output(&up),
                    r.get("completed_out"),
                    "{ctx}: completed_out"
                );
            }
            None => assert!(!r.has("completed_req"), "{ctx}"),
        }
        let ops = r.get("ops");
        let c_completions: Vec<&str> = ops
            .split(';')
            .filter(|op| op.starts_with("WdfRequestComplete("))
            .collect();
        assert_eq!(dev.completions(), c_completions, "{ctx}: completions");
        assert_eq!(
            port_calls(&dev),
            c_calls(ops, dev.completion),
            "{ctx}: framework calls, port {:?}",
            dev.calls
        );
        if dev.completion == Some(ReadCompletion::Stale) {
            stale += 1;
        }
        tally.add(REPLAYED);
    }
    assert_eq!(seqs, 12);
    assert_eq!(
        tally.get(REWRITTEN),
        SUPERSEDED.iter().map(|(_, n)| n).sum::<usize>()
    );
    assert_eq!(tally.get(REPLAYED), 50);
    assert_eq!(tally.total(), 100);
    assert_eq!(events.get("D0Entry"), 7);
    assert_eq!(events.get("D0Exit"), 5);
    assert_eq!(events.get("SelfManagedIoInit/Restart"), 7);
    assert_eq!(events.get("TimerCallback"), 0);
    assert_eq!(events.get("READ_REPORT"), 17);
    assert_eq!(events.get("LowerReadComplete"), 13);
    assert_eq!(events.get("FrameworkCancelsQueued (framework action)"), 1);
    assert_eq!(stale, 5, "stale completions among the replayed records");
}
