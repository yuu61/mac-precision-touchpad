//! Stop/resume and retry scenarios that supersede legacy power fixtures.

use crate::model::{Device, PKT1_REPORT};
use amtptp_core::hid::pipeline::CompletedRead;
use amtptp_core::spi::io::{Escalation, ReadCompletion, lower_read_completed, read_retry_timer};
use amtptp_core::spi::runtime::{
    DeviceStatus, MAX_READ_RETRIES, MAX_RECOVERY_RETRIES, READ_RETRY_INITIAL_DUE_TIME,
    RECOVERY_TIMER_DUE_TIME,
};

/// Runs `events` from a new device and checks the state after each one: `(event, status, hidq,
/// inflight, timer)`.
fn run(steps: &[(&str, DeviceStatus, &str, &str, &str)]) -> Device {
    let mut dev = Device::new();
    for (i, (ev, status, hidq, inflight, timer)) in steps.iter().enumerate() {
        let ctx = format!("step {i} {ev}");
        let _ret = dev.step(ev, &[]);
        assert_eq!(dev.rt.device_status(), *status, "{ctx}: status");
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
    assert_eq!(dev.rt.device_status(), ON);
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
        assert_eq!(dev.io.ext.failed, None);
        assert_eq!(dev.timer(), ARMED);
    }
    let _ret = dev.step(&cb_fail, &[]);
    assert_eq!(dev.io.ext.failed, Some(Escalation::ModeRecovery));
    assert_eq!(dev.timer(), FIRED);
}

/// A lower read that cannot be sent leaves its upstream read queued and arms the read-retry timer
/// with a growing delay. Past `MAX_READ_RETRIES` failures in a row the device is failed. A read that
/// completes ends the run.
#[test]
fn lower_read_failure_replenishes_with_backoff_and_escalates() {
    let init = smio("SelfManagedIoInit", "00000000");
    let mut dev = run(&[
        ("D0Entry(prev=D3)", UNCONF, "-", "-", OFF),
        (&init, ON, "-", "-", OFF),
    ]);
    for attempt in 0..MAX_READ_RETRIES {
        let upper = attempt + 1;
        let _ret = dev.step(
            &format!("READ_REPORT(u{upper},outlen=30)"),
            &failing(SEND_FAILS),
        );
        let due = READ_RETRY_INITIAL_DUE_TIME * (1_i64 << attempt.min(5));
        assert_eq!(
            dev.calls.last().map(String::as_str),
            Some(format!("WdfTimerStart(retry,{due})").as_str())
        );
        assert_eq!(dev.io.ext.failed, None);
        assert_eq!(dev.inflight(), "-");
    }
    assert_eq!(dev.hidq(), "u1,u2,u3,u4,u5,u6");

    // The retry timer issues the reads the queued upstream reads are missing.
    let issued = read_retry_timer(&mut dev.io, &dev.rt);
    assert_eq!(issued, 6);
    assert_eq!(dev.inflight(), "l7,l8,l9,l10,l11,l12");

    // A completed read resets the budget: the next failure starts from the initial delay.
    let _ret = dev.step("LowerReadComplete(l7,len=76,pkt=pkt1)", &[]);
    let _ret = dev.step("READ_REPORT(u7,outlen=30)", &failing(SEND_FAILS));
    assert_eq!(
        dev.calls.last().map(String::as_str),
        Some(format!("WdfTimerStart(retry,{READ_RETRY_INITIAL_DUE_TIME})").as_str())
    );

    // One failure more than the budget fails the device.
    for attempt in 1..=MAX_READ_RETRIES {
        let upper = 7 + attempt;
        let _ret = dev.step(
            &format!("READ_REPORT(u{upper},outlen=30)"),
            &failing(SEND_FAILS),
        );
    }
    assert_eq!(dev.io.ext.failed, Some(Escalation::ReadReplenish));
    assert_eq!(
        dev.calls.last().map(String::as_str),
        Some("WdfDeviceSetFailed(ReadReplenish)")
    );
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
        dev.trackpad,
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
