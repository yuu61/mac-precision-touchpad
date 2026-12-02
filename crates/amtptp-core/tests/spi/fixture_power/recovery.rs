//! Stop/resume and retry scenarios that supersede legacy power fixtures.

use crate::model::framework::Faults;
use crate::model::{Device, PKT1_REPORT};
use amtptp_core::hid::status::STATUS_NO_SUCH_DEVICE;
use amtptp_core::io::pipeline::CompletedRead;
use amtptp_core::spi::io::{Escalation, ReadCompletion, lower_read_completed, read_retry_timer};
use amtptp_core::spi::session::{
    DeviceStatus, MAX_READ_RETRIES, MAX_RECOVERY_RETRIES, READ_RETRY_INITIAL_DUE_TIME,
    READ_RETRY_MAX_DUE_TIME, RECOVERY_TIMER_DUE_TIME,
};

/// Runs `events` from a new device and checks the state after each one: `(event, status, hidq,
/// inflight, timer)`.
fn run(steps: &[(&str, DeviceStatus, &str, &str, &str)]) -> Device {
    let mut dev = Device::new();
    for (i, (ev, status, hidq, inflight, timer)) in steps.iter().enumerate() {
        let ctx = format!("step {i} {ev}");
        let _ret = dev.step(ev, &[]);
        assert_eq!(dev.status(), *status, "{ctx}: status");
        assert_eq!(dev.hidq(), *hidq, "{ctx}: hidq");
        assert_eq!(dev.inflight(), *inflight, "{ctx}: inflight");
        assert_eq!(dev.timer(), *timer, "{ctx}: timer");
    }
    dev
}

const ARMED: &str = "1:-50000000";
const FIRED: &str = "0:-50000000";
const OFF: &str = "0:0";
use DeviceStatus::{D0ActiveAndConfigured as ON, D0ActiveAndUnconfigured as UNCONF, D3};

const FAIL: &str = "c0000001";
const SEND_FAILS: &str = "WdfRequestSend";
/// No `WdfDeviceSetFailed` yet.
const NOT_FAILED: [Escalation; 0] = [];
/// A lower-read failure that does not say the device is gone (`STATUS_UNSUCCESSFUL`).
const FAILED: i32 = 0xC000_0001_u32 as i32;

fn smio(kind: &str, status: &str) -> String {
    format!("{kind}(lower_setfeature={status})")
}

/// One framework failure for a step, in the fixtures' `wdf` notation.
fn failing(function: &str) -> Vec<(String, String)> {
    vec![(function.to_owned(), "false".to_owned())]
}

/// `timer-fires-in-d3`: the timer armed by a failed `SelfManagedIoInit` is stopped by the suspend. A
/// callback that still runs afterwards does nothing: no mode switch, no read, the device stays in D3.
/// The restart then configures the device and serves the read queued meanwhile.
#[test]
fn recovery_timer_after_d0_exit_does_nothing() {
    let init = smio("SelfManagedIoInit", FAIL);
    let restart = smio("SelfManagedIoRestart", "00000000");
    let dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("D0Exit(target=D3)", D3, "-", "-", "0:-50000000"),
        (
            "TimerCallback(lower_setfeature=00000000)",
            D3,
            "-",
            "-",
            FIRED,
        ),
        ("READ_REPORT(u1,outlen=30)", D3, "u1", "-", FIRED),
        ("D0Entry(prev=D3)", UNCONF, "u1", "-", FIRED),
        (&restart, ON, "u1", "l1", FIRED),
        ("LowerReadComplete(l1,len=76,pkt=pkt1)", ON, "-", "-", FIRED),
    ]);
    // Only SelfManagedIoInit and the restart sent the switch to multitouch; D0Exit sent the one
    // back to mouse mode.
    assert_eq!(dev.io.ext.mode_switches, [true, false, true]);
    assert_eq!(dev.last_completed().as_deref(), Some("u1"));
    assert_eq!(dev.output("u1"), PKT1_REPORT);
}

/// `reads-before-smio-stay-queued`: reads queued while unconfigured each get a lower read as soon as
/// `SelfManagedIoInit` configures the device.
#[test]
fn reads_queued_before_configuration_are_served() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        ("READ_REPORT(u1,outlen=30)", UNCONF, "u1", "-", OFF),
        ("READ_REPORT(u2,outlen=30)", UNCONF, "u1,u2", "-", OFF),
        (&init, ON, "u1,u2", "l1,l2", OFF),
        ("READ_REPORT(u3,outlen=30)", ON, "u1,u2,u3", "l1,l2,l3", OFF),
    ]);
    for (read, served) in [("l1", "u1"), ("l2", "u2"), ("l3", "u3")] {
        let _ret = dev.step(&format!("LowerReadComplete({read},len=76,pkt=pkt1)"), &[]);
        assert_eq!(
            dev.completions(),
            [format!("WdfRequestComplete({served},00000000,info=30)")]
        );
    }
    assert_eq!(dev.hidq(), "-");
    assert_eq!(dev.inflight(), "-");
}

/// `smio-fail-timer-ok-backlog`: a successful recovery timer issues one read per queued request
/// (the C driver issued exactly one), and restarts the reporting clock.
#[test]
fn recovery_timer_serves_the_whole_backlog() {
    let init = smio("SelfManagedIoInit", FAIL);
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("READ_REPORT(u1,outlen=30)", UNCONF, "u1", "-", ARMED),
        ("READ_REPORT(u2,outlen=30)", UNCONF, "u1,u2", "-", ARMED),
        ("READ_REPORT(u3,outlen=30)", UNCONF, "u1,u2,u3", "-", ARMED),
    ]);
    let _ret = dev.step("TimerCallback(lower_setfeature=00000000)", &[]);
    assert_eq!(dev.status(), ON);
    assert_eq!(dev.inflight(), "l1,l2,l3");
    assert_eq!(dev.qpc_calls(), 1, "the timer restarts the reporting clock");
    for (read, served) in [("l1", "u1"), ("l2", "u2"), ("l3", "u3")] {
        let _ret = dev.step(&format!("LowerReadComplete({read},len=76,pkt=pkt1)"), &[]);
        assert_eq!(dev.last_completed().as_deref(), Some(served));
    }
    let _ret = dev.step("READ_REPORT(u4,outlen=30)", &[]);
    assert_eq!(dev.inflight(), "l4");
    let _ret = dev.step("D0Exit(target=D3)", &[]);
    assert_eq!(
        dev.completions(),
        ["WdfRequestComplete(u4,c0000120,info=0)"]
    );
    assert_eq!(dev.io.cancelled_labels(), "l4");
}

/// `stale-timer-after-restart-ok`: the timer armed before `D0Exit` is stopped; a stale callback after
/// the successful restart neither sends the mode switch nor issues a read.
#[test]
fn stale_timer_after_successful_restart_does_nothing() {
    let init = smio("SelfManagedIoInit", FAIL);
    let restart = smio("SelfManagedIoRestart", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("D0Exit(target=D3)", D3, "-", "-", FIRED),
        ("D0Entry(prev=D3)", UNCONF, "-", "-", FIRED),
        (&restart, ON, "-", "-", FIRED),
        (
            "TimerCallback(lower_setfeature=00000000)",
            ON,
            "-",
            "-",
            FIRED,
        ),
        ("READ_REPORT(u1,outlen=30)", ON, "u1", "l1", FIRED),
    ]);
    assert_eq!(dev.mode_on_calls(), 2);
    let _ret = dev.step("LowerReadComplete(l1,len=76,pkt=pkt1)", &[]);
    assert_eq!(dev.last_completed().as_deref(), Some("u1"));
}

/// `restart-fail-rearms-timer`: the suspend stops the timer, the failed restart arms it again, and
/// its successful callback serves the read queued meanwhile.
#[test]
fn failed_restart_rearms_the_timer() {
    let init = smio("SelfManagedIoInit", FAIL);
    let restart = smio("SelfManagedIoRestart", FAIL);
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("D0Exit(target=D3)", D3, "-", "-", FIRED),
        ("D0Entry(prev=D3)", UNCONF, "-", "-", FIRED),
        (&restart, UNCONF, "-", "-", ARMED),
        ("READ_REPORT(u1,outlen=30)", UNCONF, "u1", "-", ARMED),
        (
            "TimerCallback(lower_setfeature=00000000)",
            ON,
            "u1",
            "l1",
            FIRED,
        ),
    ]);
    let _ret = dev.step("LowerReadComplete(l1,len=76,pkt=pkt1)", &[]);
    assert_eq!(dev.last_completed().as_deref(), Some("u1"));
    assert_eq!(dev.output("u1"), PKT1_REPORT);
}

/// A read issued before the suspend completes after the resume: it is stale, so it does not consume
/// the upstream read queued after the resume; that one is served by its own read.
#[test]
fn read_in_flight_across_suspend_does_not_touch_the_new_queue() {
    let init = smio("SelfManagedIoInit", "00000000");
    let restart = smio("SelfManagedIoRestart", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
        ("READ_REPORT(u1,outlen=30)", ON, "u1", "l1", OFF),
        ("D0Exit(target=D3)", D3, "-", "l1", OFF),
        ("D0Entry(prev=D3)", UNCONF, "-", "l1", OFF),
        (&restart, ON, "-", "l1", OFF),
        ("READ_REPORT(u2,outlen=30)", ON, "u2", "l1,l2", OFF),
    ]);
    assert_eq!(dev.io.cancelled_labels(), "l1", "the suspend cancelled it");
    let _ret = dev.step("LowerReadComplete(l1,len=76,pkt=pkt1)", &[]);
    assert_eq!(dev.completion, Some(ReadCompletion::Stale));
    assert_eq!(
        dev.calls,
        ["WdfObjectDelete(l1)", "WdfObjectDelete(m1)"],
        "a stale read is neither converted nor served"
    );
    assert_eq!(dev.hidq(), "u2");
    let _ret = dev.step("LowerReadComplete(l2,len=76,pkt=pkt1)", &[]);
    assert_eq!(dev.last_completed().as_deref(), Some("u2"));
    assert_eq!(dev.output("u2"), PKT1_REPORT);
}

/// `D0Exit` cancels the queued reads; the recovery timer never re-arms in D3.
#[test]
fn suspend_disarms_a_pending_timer() {
    let init = smio("SelfManagedIoInit", FAIL);
    let dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("READ_REPORT(u1,outlen=30)", UNCONF, "u1", "-", ARMED),
        ("D0Exit(target=D3)", D3, "-", "-", FIRED),
    ]);
    assert_eq!(
        dev.completions(),
        ["WdfRequestComplete(u1,c0000120,info=0)"]
    );
    assert_eq!(RECOVERY_TIMER_DUE_TIME, -50_000_000);
}

/// `smio-fail-timer-fail`: failed recovery timer callbacks re-arm up to `MAX_RECOVERY_RETRIES - 1`
/// times and then escalate to `WdfDeviceSetFailed(AttemptRestart)` instead of stranding the device.
#[test]
fn failed_recovery_timer_retries_then_escalates() {
    let init = smio("SelfManagedIoInit", FAIL);
    let cb_fail = format!("TimerCallback(lower_setfeature={FAIL})");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, UNCONF, "-", "-", ARMED),
        ("READ_REPORT(u1,outlen=30)", UNCONF, "u1", "-", ARMED),
    ]);
    for _ in 1..MAX_RECOVERY_RETRIES {
        let _ret = dev.step(&cb_fail, &[]);
        assert_eq!(dev.io.ext.failed, NOT_FAILED);
        assert_eq!(dev.timer(), ARMED);
    }
    let _ret = dev.step(&cb_fail, &[]);
    assert_eq!(dev.io.ext.failed, [Escalation::ModeRecovery]);
    assert_eq!(dev.timer(), FIRED);
}

/// The read-retry timer runs with every send failing: it issues the backlog, and each read fails.
fn retry_with_failing_sends(dev: &mut Device) -> Option<usize> {
    dev.io.faults.send = true;
    let issued = read_retry_timer(&mut dev.io);
    dev.io.faults = Faults::default();
    dev.calls = dev.io.take_calls();
    issued
}

/// A lower read that cannot be sent leaves its upstream read queued and arms the read-retry timer.
/// The failures until the timer runs are one round: reads that fail meanwhile spend nothing and
/// start nothing (audit R8-7). Each round that fails again doubles the delay, and past
/// `MAX_READ_RETRIES` failed rounds the device is failed. A read that completes ends the run.
#[test]
fn lower_read_failure_replenishes_with_backoff_and_escalates() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
    ]);
    let _ret = dev.step("READ_REPORT(u1,outlen=30)", &failing(SEND_FAILS));
    assert_eq!(
        dev.calls.last().map(String::as_str),
        Some(format!("WdfTimerStart(retry,{READ_RETRY_INITIAL_DUE_TIME})").as_str())
    );
    // The same round: no further start.
    for upper in 2..=6 {
        let _ret = dev.step(
            &format!("READ_REPORT(u{upper},outlen=30)"),
            &failing(SEND_FAILS),
        );
        assert!(
            !dev.calls
                .iter()
                .any(|call| call.starts_with("WdfTimerStart")),
            "{:?}",
            dev.calls
        );
    }
    assert_eq!(dev.hidq(), "u1,u2,u3,u4,u5,u6");

    // Each run of the timer that fails is a round of its own. It tries a read for each parked read
    // and sends none.
    for round in 1..MAX_READ_RETRIES {
        assert_eq!(retry_with_failing_sends(&mut dev), Some(0));
        assert_eq!(
            dev.calls
                .iter()
                .filter(|call| call.starts_with("WdfRequestSend("))
                .count(),
            6,
            "round {round}"
        );
        let due = READ_RETRY_INITIAL_DUE_TIME * (1_i64 << round.min(5));
        let starts: Vec<_> = dev
            .calls
            .iter()
            .filter(|call| call.starts_with("WdfTimerStart"))
            .collect();
        assert_eq!(
            starts,
            [&format!("WdfTimerStart(retry,{due})")],
            "round {round}"
        );
        assert_eq!(dev.io.ext.failed, NOT_FAILED);
        assert_eq!(dev.inflight(), "-");
    }

    // The timer issues the reads the queued upstream reads are missing.
    let issued = read_retry_timer(&mut dev.io);
    assert_eq!(issued, Some(6));
    assert_eq!(dev.inflight().split(',').count(), 6);
    let first = dev.inflight().split(',').next().unwrap().to_owned();

    // A completed read resets the budget: the next failure starts from the initial delay.
    let _ret = dev.step(&format!("LowerReadComplete({first},len=76,pkt=pkt1)"), &[]);
    let _ret = dev.step("READ_REPORT(u7,outlen=30)", &failing(SEND_FAILS));
    assert_eq!(
        dev.calls.last().map(String::as_str),
        Some(format!("WdfTimerStart(retry,{READ_RETRY_INITIAL_DUE_TIME})").as_str())
    );

    // One failed round more than the budget fails the device.
    for _ in 1..MAX_READ_RETRIES {
        let _issued = retry_with_failing_sends(&mut dev);
    }
    assert_eq!(dev.io.ext.failed, NOT_FAILED);
    let _issued = retry_with_failing_sends(&mut dev);
    assert_eq!(dev.io.ext.failed, [Escalation::ReadReplenish]);
    assert!(
        dev.calls
            .iter()
            .any(|call| call == "WdfDeviceSetFailed(ReadReplenish)"),
        "{:?}",
        dev.calls
    );
}

/// The lower driver fails every read in flight with `status`, oldest first. Returns the framework
/// calls of their completions.
fn fail_in_flight(dev: &mut Device, status: i32) -> Vec<String> {
    let mut calls = Vec::new();
    for label in dev.inflight().split(',') {
        let read: u32 = label
            .strip_prefix('l')
            .and_then(|n| n.parse().ok())
            .unwrap();
        let (memory, ticket) = dev.io.complete_lower(read);
        let completion = lower_read_completed(
            &mut dev.io,
            &dev.rt,
            &dev.config.trackpad_info(),
            CompletedRead {
                read,
                memory,
                ticket,
                status,
                information: 0,
                packet: &[],
            },
        );
        assert_eq!(completion, ReadCompletion::LowerFailed(status));
        calls.extend(dev.io.take_calls());
    }
    calls
}

/// `WdfDeviceSetFailed` calls among `calls`.
fn set_failed(calls: &[String]) -> usize {
    calls
        .iter()
        .filter(|call| call.starts_with("WdfDeviceSetFailed"))
        .count()
}

/// Every read in flight fails at once, as when the lower driver loses the device: one round, and a
/// status that says the device is gone spends nothing (audit R8-7). The reads are still retried, at
/// the longest delay; the device is not failed.
#[test]
fn reads_failing_together_spend_one_round_or_none() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
    ]);
    for upper in 1..=8 {
        let _ret = dev.step(&format!("READ_REPORT(u{upper},outlen=30)"), &[]);
    }
    assert_eq!(dev.inflight(), "l1,l2,l3,l4,l5,l6,l7,l8");
    for (status, due) in [
        (STATUS_NO_SUCH_DEVICE, READ_RETRY_MAX_DUE_TIME),
        (0xC000_0001_u32 as i32, READ_RETRY_INITIAL_DUE_TIME),
    ] {
        let starts: Vec<_> = fail_in_flight(&mut dev, status)
            .into_iter()
            .filter(|call| call.starts_with("WdfTimerStart"))
            .collect();
        assert_eq!(
            starts,
            [format!("WdfTimerStart(retry,{due})")],
            "{status:#x}"
        );
        assert_eq!(dev.io.ext.failed, NOT_FAILED);
        assert_eq!(read_retry_timer(&mut dev.io), Some(8));
        let _calls = dev.io.take_calls();
    }
}

/// A lower read the lower driver fails counts against the same budget, and leaves the upstream read
/// queued for the retry timer.
#[test]
fn a_failed_lower_read_arms_the_retry_timer() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
        ("READ_REPORT(u1,outlen=30)", ON, "u1", "l1", OFF),
    ]);
    let (memory, ticket) = dev.io.complete_lower(1);
    let failed = 0xC000_009C_u32 as i32;
    let completion = lower_read_completed(
        &mut dev.io,
        &dev.rt,
        &dev.config.trackpad_info(),
        CompletedRead {
            read: 1,
            memory,
            ticket,
            status: failed,
            information: 0,
            packet: &[],
        },
    );
    assert_eq!(completion, ReadCompletion::LowerFailed(failed));
    assert_eq!(
        dev.io.take_calls(),
        [
            format!("WdfTimerStart(retry,{READ_RETRY_INITIAL_DUE_TIME})"),
            "WdfObjectDelete(l1)".to_owned(),
            "WdfObjectDelete(m1)".to_owned(),
        ]
    );
    assert_eq!(dev.hidq(), "u1", "the upstream read waits for the retry");
}

/// The round past the budget fails the device once, however many reads fail in it: each call of
/// `WdfDeviceSetFailed(AttemptRestart)` can spend one of the restarts KMDF allows in a short time. The
/// failed device sends no more lower reads and arms no timer until the next `D0Entry`, which starts
/// with a full budget.
#[test]
fn the_round_past_the_budget_fails_the_device_once() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
    ]);
    for upper in 1..=8 {
        let _ret = dev.step(&format!("READ_REPORT(u{upper},outlen=30)"), &[]);
    }
    for round in 1..=MAX_READ_RETRIES {
        let calls = fail_in_flight(&mut dev, FAILED);
        assert_eq!(set_failed(&calls), 0, "round {round}");
        assert_eq!(read_retry_timer(&mut dev.io), Some(8), "round {round}");
        let _calls = dev.io.take_calls();
    }

    // Every read of the last round fails: the first spends the budget, the others find the device
    // failed.
    let calls = fail_in_flight(&mut dev, FAILED);
    assert_eq!(set_failed(&calls), 1, "{calls:?}");
    assert_eq!(dev.io.ext.failed, [Escalation::ReadReplenish]);
    assert!(
        !calls.iter().any(|call| call.starts_with("WdfTimerStart")),
        "{calls:?}"
    );
    assert_eq!(dev.status(), UNCONF);
    assert_eq!(read_retry_timer(&mut dev.io), None);

    // A read that arrives now is parked without a lower read.
    let _ret = dev.step("READ_REPORT(u9,outlen=30)", &[]);
    assert_eq!(dev.calls, ["WdfRequestForwardToIoQueue(u9)=00000000"]);
    assert_eq!(dev.hidq(), "u1,u2,u3,u4,u5,u6,u7,u8,u9");
    assert_eq!(dev.inflight(), "-");

    // `D0Exit` drains the parked reads; the next power cycle has its budget again.
    let _ret = dev.step("D0Exit(target=D3)", &[]);
    let completions = dev.completions();
    assert_eq!(completions.len(), 9);
    assert!(
        completions
            .iter()
            .all(|call| call.contains(",c0000120,info=0)")),
        "{completions:?}"
    );
    assert_eq!(dev.hidq(), "-");
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let _ret = dev.step(&smio("SelfManagedIoRestart", "00000000"), &[]);
    assert_eq!(dev.status(), ON);
    let _ret = dev.step("READ_REPORT(u10,outlen=30)", &[]);
    assert_eq!(dev.inflight().split(',').count(), 1);
    let calls = fail_in_flight(&mut dev, FAILED);
    assert_eq!(
        calls.first().map(String::as_str),
        Some(format!("WdfTimerStart(retry,{READ_RETRY_INITIAL_DUE_TIME})").as_str())
    );
    assert_eq!(dev.io.ext.failed, [Escalation::ReadReplenish]);
}

/// The same through the backlog: the read-retry timer of the round past the budget issues a lower
/// read for each parked upper read, and every send fails.
#[test]
fn the_backlog_of_the_round_past_the_budget_fails_the_device_once() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
    ]);
    for upper in 1..=6 {
        let _ret = dev.step(
            &format!("READ_REPORT(u{upper},outlen=30)"),
            &failing(SEND_FAILS),
        );
    }
    for _ in 1..MAX_READ_RETRIES {
        let _issued = retry_with_failing_sends(&mut dev);
    }
    assert_eq!(dev.io.ext.failed, NOT_FAILED);

    // The first read fails the device, and the backlog stops there.
    assert_eq!(retry_with_failing_sends(&mut dev), Some(0));
    assert_eq!(set_failed(&dev.calls), 1, "{:?}", dev.calls);
    assert_eq!(
        dev.calls.last().map(String::as_str),
        Some("WdfDeviceSetFailed(ReadReplenish)")
    );
    assert_eq!(
        dev.calls
            .iter()
            .filter(|call| call.starts_with("WdfRequestCreate"))
            .count(),
        1
    );
    assert_eq!(dev.io.ext.failed, [Escalation::ReadReplenish]);
    assert_eq!(dev.hidq(), "u1,u2,u3,u4,u5,u6");
}
