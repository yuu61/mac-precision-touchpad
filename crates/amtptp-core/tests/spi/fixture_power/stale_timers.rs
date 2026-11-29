//! Timer callbacks that run after a suspend and a resume (audit R5).
//!
//! The driver stops both timers without waiting. A callback that was already queued or running, or
//! a timer that was started outside the lock just after the suspend stopped it, still runs, and it
//! may run after the next `D0Entry`. It must not act on the new power cycle.

use crate::model::{Device, Spi};
use amtptp_core::spi::io::read_retry_timer;

const FAIL: &str = "c0000001";

fn smio(kind: &str, status: &str) -> String {
    format!("{kind}(lower_setfeature={status})")
}

/// One framework failure for a step, in the fixtures' `wdf` notation.
fn failing(function: &str) -> Vec<(String, String)> {
    vec![(function.to_owned(), "false".to_owned())]
}

/// The mode-recovery timer of a failed `SelfManagedIoInit` runs after the suspend and the next
/// `D0Entry`, before `SelfManagedIoRestart` (which KMDF runs right after `D0Entry`, so this is the
/// timer running alongside its mode switch). It sends no mode switch: the restart sends the only
/// one.
#[test]
fn a_recovery_timer_from_before_the_suspend_sends_no_mode_switch() {
    let mut dev = Device::new();
    for ev in [
        "D0Entry(prev=D3)",
        &smio("SelfManagedIoInit", FAIL),
        "D0Exit(target=D3)",
        "D0Entry(prev=D3)",
        // The callback was already queued when the suspend stopped the timer.
        "TimerCallback(lower_setfeature=00000000)",
    ] {
        let _ret = dev.step(ev, &[]);
    }
    assert!(
        !dev.calls
            .iter()
            .any(|call| call.starts_with("WdfIoTargetSendInternalIoctlSynchronously")),
        "{:?}",
        dev.calls
    );
    let _ret = dev.step(&smio("SelfManagedIoRestart", "00000000"), &[]);
    // SelfManagedIoInit, D0Exit (back to mouse mode), SelfManagedIoRestart.
    assert_eq!(dev.io.ext.mode_switches, [true, false, true]);
}

/// The read-retry timer armed before the suspend runs while `SelfManagedIoRestart` issues the
/// backlog. It issues nothing, so every parked read has one lower read in flight, not more.
#[test]
fn a_read_retry_timer_from_before_the_suspend_issues_nothing() {
    let mut dev = Device::new();
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let _ret = dev.step(&smio("SelfManagedIoInit", "00000000"), &[]);
    // The send fails: the read-retry timer is started.
    let _ret = dev.step("READ_REPORT(u1,outlen=30)", &failing("WdfRequestSend"));
    assert!(dev.io.ext.read_retry_timer.armed);
    let _ret = dev.step("D0Exit(target=D3)", &[]);
    for ev in [
        "READ_REPORT(u2,outlen=30)",
        "READ_REPORT(u3,outlen=30)",
        "D0Entry(prev=D3)",
    ] {
        let _ret = dev.step(ev, &[]);
    }
    assert_eq!(dev.hidq(), "u2,u3");
    // The callback runs once the restart has sent its first backlog read.
    dev.io.during_send = Some(|io: &mut Spi, _, _, _| {
        io.during_send = None;
        let _issued = read_retry_timer(io);
    });
    let _ret = dev.step(&smio("SelfManagedIoRestart", "00000000"), &[]);
    assert_eq!(dev.hidq(), "u2,u3");
    assert_eq!(dev.inflight(), "l2,l3", "one lower read per parked read");
}
