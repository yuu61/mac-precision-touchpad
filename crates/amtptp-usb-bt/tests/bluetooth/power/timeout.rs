//! The short retry of the mode switch from a timeout on: the trackpad leaves a switch unanswered
//! after a reconnect, and refuses the ones that follow until it answers it late.

use std::rc::Rc;

use super::{start, timer_starts};
use crate::common::SEND_FAIL;
use crate::model::{Bt, device};
use amtptp_core::hid::status::{NtStatus, STATUS_IO_TIMEOUT};
use amtptp_usb_bt::bluetooth::DeviceState;
use amtptp_usb_bt::bluetooth::io::{
    d0_entry, d0_exit, recovery_timer, recovery_work_item, self_managed_io_restart,
};

/// `STATUS_DEVICE_NOT_READY`: the trackpad refused the switch.
const DEVICE_NOT_READY: NtStatus = 0xC000_00A3_u32 as i32;
/// `STATUS_DEVICE_BUSY`: the class driver had another request with the trackpad.
const DEVICE_BUSY: NtStatus = 0x8000_0011_u32 as i32;

/// The recovery timer's due time from a timeout on (300 ms), and otherwise (2 s).
const SHORT: &str = "WdfTimerStart(recovery,-3000000)";
const LONG: &str = "WdfTimerStart(recovery,-20000000)";

/// How many failures from a timeout on get the short retry.
const LIMIT: usize = 16;

/// A device whose first mode switch, at the start, failed with `status`: the due time it started
/// the timer with.
fn started(status: NtStatus) -> (Rc<DeviceState>, Bt, String) {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    m.ext.state = Some(Rc::clone(&state));
    m.ext.mode_switch_status = status;
    start(&state, &mut m);
    assert!(!state.device_configured());
    let due = timer_start(&mut m);
    (state, m, due)
}

/// The one timer start since the last `take_calls`.
fn timer_start(m: &mut Bt) -> String {
    let calls = m.take_calls();
    let starts: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("WdfTimerStart"))
        .collect();
    assert_eq!(starts.len(), 1, "{calls:#?}");
    starts[0].clone()
}

/// The timer fires and its switch fails with `status`: the due time it started the timer with.
fn fires_and_fails(state: &DeviceState, m: &mut Bt, status: NtStatus) -> String {
    m.ext.mode_switch_status = status;
    recovery_timer(m, state);
    timer_start(m)
}

/// The timer fires and its switch succeeds: the device is configured, and no timer is started.
fn fires_and_succeeds(state: &DeviceState, m: &mut Bt) {
    m.ext.mode_switch_status = 0;
    recovery_timer(m, state);
    assert!(state.device_configured());
    assert_eq!(timer_starts(m), 0);
}

/// A configuring switch that timed out is sent again after 300 ms, and so are the refusals that
/// follow while the trackpad still holds the first one, up to 16 failures in all; the failures past
/// them wait 2 s.
#[test]
fn from_a_timeout_on_the_failures_are_retried_after_300_ms_sixteen_times() {
    let (state, mut m, due) = started(STATUS_IO_TIMEOUT);
    assert_eq!(due, SHORT, "the timeout");
    for failure in 2..=LIMIT {
        assert_eq!(
            fires_and_fails(&state, &mut m, DEVICE_NOT_READY),
            SHORT,
            "failure {failure}"
        );
    }
    for failure in LIMIT + 1..=LIMIT + 3 {
        assert_eq!(
            fires_and_fails(&state, &mut m, DEVICE_NOT_READY),
            LONG,
            "failure {failure}"
        );
    }
    fires_and_succeeds(&state, &mut m);
}

/// Every kind of failure goes on with a run that a timeout started: a timeout, a refusal, a busy
/// class driver and a failed send.
#[test]
fn any_failure_goes_on_with_the_run() {
    let (state, mut m, due) = started(STATUS_IO_TIMEOUT);
    assert_eq!(due, SHORT);
    for status in [STATUS_IO_TIMEOUT, DEVICE_NOT_READY, DEVICE_BUSY, SEND_FAIL] {
        assert_eq!(
            fires_and_fails(&state, &mut m, status),
            SHORT,
            "{status:#x}"
        );
    }
    fires_and_succeeds(&state, &mut m);
}

/// A trackpad that is switched off times out every time: 16 short retries, then 2 s.
#[test]
fn a_trackpad_that_stays_off_falls_back_to_two_seconds() {
    let (state, mut m, due) = started(STATUS_IO_TIMEOUT);
    assert_eq!(due, SHORT);
    for _ in 2..=LIMIT {
        assert_eq!(fires_and_fails(&state, &mut m, STATUS_IO_TIMEOUT), SHORT);
    }
    assert_eq!(fires_and_fails(&state, &mut m, STATUS_IO_TIMEOUT), LONG);
}

/// A failure with no timeout before it waits 2 s, as before: a refusal, a busy class driver, or a
/// send that failed. A timeout after it starts a run.
#[test]
fn without_a_timeout_before_a_failure_waits_two_seconds() {
    for status in [DEVICE_NOT_READY, DEVICE_BUSY, SEND_FAIL] {
        let (state, mut m, due) = started(status);
        assert_eq!(due, LONG, "{status:#x}");
        assert_eq!(fires_and_fails(&state, &mut m, status), LONG, "{status:#x}");
        assert_eq!(fires_and_fails(&state, &mut m, STATUS_IO_TIMEOUT), SHORT);
        assert_eq!(
            fires_and_fails(&state, &mut m, status),
            SHORT,
            "{status:#x}"
        );
    }
}

/// The run belongs to its epoch: after a resume, a refusal waits 2 s again even though the run
/// before the suspend had gone past the limit, and a timeout starts a new run.
#[test]
fn a_resume_ends_the_run() {
    let (state, mut m, due) = started(STATUS_IO_TIMEOUT);
    assert_eq!(due, SHORT);
    for _ in 2..=LIMIT + 1 {
        let _due = fires_and_fails(&state, &mut m, STATUS_IO_TIMEOUT);
    }
    let resume = |m: &mut Bt, status| {
        let _exited = d0_exit(m, &state);
        assert_eq!(d0_entry(&state), 0);
        let _calls = m.take_calls();
        m.ext.mode_switch_status = status;
        assert_eq!(self_managed_io_restart(m, &state), 0);
        timer_start(m)
    };
    assert_eq!(resume(&mut m, DEVICE_NOT_READY), LONG);
    assert_eq!(resume(&mut m, STATUS_IO_TIMEOUT), SHORT);
}

/// A switch that only answers a report (the device is configured) starts no timer when it times
/// out: the next report asks again.
#[test]
fn a_switch_to_a_configured_device_that_times_out_starts_no_timer() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    start(&state, &mut m);
    assert!(state.device_configured());
    let _calls = m.take_calls();
    state.power().request_mode_switch();
    m.ext.mode_switch_status = STATUS_IO_TIMEOUT;
    assert_eq!(recovery_work_item(&mut m, &state), Some(STATUS_IO_TIMEOUT));
    assert_eq!(timer_starts(&m), 0);
    assert!(state.device_configured());
}
