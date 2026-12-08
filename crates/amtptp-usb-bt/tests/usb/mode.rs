//! The mode the driver tracks across power transitions, failed switches and mode recoveries (KM-X10,
//! KM-B11): `D0Entry` that does not fail on a failed switch, `SET_FEATURE` 0x04 outside D0, the unknown
//! mode after a failed switch, the mode-retry timer and the recovery budget.

use super::fake::FakeHw;
use super::model::{Usb, UsbFramework, with_parked_reads};
use amtptp_core::hid::hidport::XferPacket as SetFeaturePacket;
use amtptp_core::hid::status::{Completion, STATUS_SUCCESS};
use amtptp_usb_bt::usb::feature::set_feature;
use amtptp_usb_bt::usb::lifecycle;
use amtptp_usb_bt::usb::mode::{AppliedMode, MAX_MODE_RECOVERIES, ModeState, RecoveryClaim};
use amtptp_usb_bt::usb::reader::{
    Escalation, ModeRetried, Packet, interrupt_packet, mode_recovery_work_item, mode_retry_timer,
};
use amtptp_usb_bt::usb::state::DeviceState;
use amtptp_usb_bt::usb::wellspring::Recovered;

pub(super) const FAILED: i32 = 0xC000_0001_u32 as i32;
pub(super) const MOUSE_PACKET: [u8; 8] = [0; 8];

/// A Type4 frame without fingers.
pub(super) const FRAME: [u8; 46] = [0; 46];

/// A prepared T2 trackpad (0x027a), not yet in D0.
pub(super) fn prepared() -> (DeviceState, FakeHw) {
    let state = DeviceState::new();
    state.on_device_create();
    let mut hw = FakeHw::new(0x027a);
    assert_eq!(lifecycle::prepare_hardware(&state, &mut hw), 0);
    let _logs = hw.take_logs();
    (state, hw)
}

/// A T2 trackpad in D0 with raw frames on.
pub(super) fn started() -> (DeviceState, FakeHw) {
    let (state, mut hw) = prepared();
    assert_eq!(lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()), 0);
    let _logs = hw.take_logs();
    (state, hw)
}

/// `SET_FEATURE` 0x04 with input mode `mode`.
pub(super) fn set_input_mode(state: &DeviceState, hw: &mut FakeHw, mode: u8) -> Completion {
    let report = [4, mode];
    set_feature(
        16,
        || {
            Some(SetFeaturePacket {
                report_id: 4,
                report_buffer: &report,
            })
        },
        state,
        hw,
        &mut Usb::default(),
    )
}

pub(super) const fn mode(in_d0: bool, raw_requested: bool, applied: AppliedMode) -> ModeState {
    ModeState {
        in_d0,
        raw_requested,
        applied,
    }
}

/// KM-B11 / KM-X9: a failed switch does not fail `D0Entry`. The reader starts, the mode is unknown,
/// and the mode-retry timer is started.
#[test]
fn d0_entry_starts_the_reader_after_a_failed_switch() {
    let (state, mut hw) = prepared();
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    let (ops, _wire) = hw.take_logs();
    assert_eq!(
        ops[1..],
        ["qpc", "iotarget_start:pipe=0", "timer_start:mode_retry"]
    );
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Unknown));
    assert!(state.mode().owes_raw_switch());
}

/// `D0Entry` that fails to start the reader leaves D0 itself (no `D0Exit` follows it), so a queued
/// recovery sends nothing.
#[test]
fn a_failed_d0_entry_leaves_d0() {
    let (state, mut hw) = prepared();
    hw.set_inject("iotarget_start", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        FAILED
    );
    assert!(!state.mode().in_d0);
    let _logs = hw.take_logs();
    assert_eq!(
        mode_recovery_work_item(&mut hw, &state).recovered,
        Recovered::Skipped
    );
    assert_eq!(hw.take_logs().1, "-", "no transfer out of D0");
}

/// KM-X10: out of D0, `SET_FEATURE` 0x04 records the request and sends nothing; `D0Entry` then
/// switches to raw frames, as it always does.
#[test]
fn input_mode_out_of_d0_is_recorded_without_a_transfer() {
    let (state, mut hw) = prepared();
    assert_eq!(set_input_mode(&state, &mut hw, 3), Completion::success(0));
    assert_eq!(hw.take_logs(), (Vec::new(), "-".to_owned()));
    assert_eq!(state.mode(), mode(false, true, AppliedMode::Mouse));

    let (state, mut hw) = started();
    let _exit = lifecycle::d0_exit(&state, &mut hw, &mut Usb::default());
    let _logs = hw.take_logs();
    for input_mode in [3, 0, 3] {
        assert_eq!(
            set_input_mode(&state, &mut hw, input_mode),
            Completion::success(0)
        );
    }
    assert_eq!(hw.take_logs().1, "-", "no transfer in Dx");
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));
}

/// KM-X10: a failed switch leaves the mode unknown, so the next request switches again. C kept
/// `IsWellspringModeOn` after a failed OFF transfer and answered the next mode 3 without a transfer.
#[test]
fn a_failed_switch_is_sent_again() {
    let (state, mut hw) = started();
    hw.set_inject("ctl_write", FAILED);
    assert_eq!(
        set_input_mode(&state, &mut hw, 0),
        Completion::status(FAILED)
    );
    assert_eq!(state.mode(), mode(true, false, AppliedMode::Unknown));
    hw.set_inject("ctl_write", 0);
    let _logs = hw.take_logs();
    assert_eq!(set_input_mode(&state, &mut hw, 3), Completion::success(0));
    let (_ops, wire) = hw.take_logs();
    assert!(
        wire.ends_with("out:2109020302000400:02010000:00000000"),
        "{wire}"
    );
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));

    // The same after a failed D0Exit.
    hw.set_inject("ctl_write", FAILED);
    let exit = lifecycle::d0_exit(&state, &mut hw, &mut Usb::default());
    assert_eq!(exit.mode_switch_status, FAILED);
    assert_eq!(state.mode(), mode(false, false, AppliedMode::Unknown));
    assert!(!state.wellspring_mode_on());
}

/// While the mode is unknown and raw frames are requested, a frame proves raw mode and is
/// delivered.
#[test]
fn frames_are_delivered_while_the_mode_is_unknown() {
    let (state, mut hw) = prepared();
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    let (mut io, _uppers) = with_parked_reads(vec![vec![0; 50]]);
    assert!(matches!(
        interrupt_packet(&mut io, &state, &FRAME),
        Packet::Delivered { failure: None, .. }
    ));
}

/// A frame proves raw mode: after a failed switch, the first frame ends the retries, even while
/// every transfer keeps failing. (Before, each frame gave the budget back and the timer switched a
/// working trackpad off and on again every second, without end.)
#[test]
fn a_frame_ends_the_mode_retries() {
    let (state, mut hw) = prepared();
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    let (mut io, _uppers) = with_parked_reads(vec![vec![0; 50]; 8]);
    assert_eq!(
        mode_retry_timer(&mut io, &state),
        ModeRetried::Claimed(RecoveryClaim::Queue)
    );
    assert!(mode_recovery_work_item(&mut hw, &state).retry_started);
    assert!(matches!(
        interrupt_packet(&mut io, &state, &FRAME),
        Packet::Delivered { failure: None, .. }
    ));
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));
    assert_eq!(mode_retry_timer(&mut io, &state), ModeRetried::NotOwed);
    assert_eq!(io.ext.escalations, []);
}

/// The mode-retry timer queues a recovery while the switch is owed; a recovery that fails again
/// starts the timer again; one that succeeds ends it.
#[test]
fn the_mode_retry_timer_retries_until_the_switch_succeeds() {
    let (state, mut hw) = prepared();
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut Usb::default()),
        STATUS_SUCCESS
    );
    let _logs = hw.take_logs();
    let mut io = Usb::new(UsbFramework::default());

    assert_eq!(
        mode_retry_timer(&mut io, &state),
        ModeRetried::Claimed(RecoveryClaim::Queue)
    );
    assert_eq!(io.take_calls(), ["WdfWorkItemEnqueue"]);
    let recovery = mode_recovery_work_item(&mut hw, &state);
    assert_eq!(recovery.recovered, Recovered::Failed(FAILED));
    assert!(recovery.retry_started);
    assert_eq!(
        hw.take_logs().0.last().map(String::as_str),
        Some("timer_start:mode_retry")
    );

    hw.set_inject("ctl_read", 0);
    assert_eq!(
        mode_retry_timer(&mut io, &state),
        ModeRetried::Claimed(RecoveryClaim::Queue)
    );
    let recovery = mode_recovery_work_item(&mut hw, &state);
    assert_eq!(recovery.recovered, Recovered::Switched);
    assert!(!recovery.retry_started);
    assert_eq!(state.mode(), mode(true, true, AppliedMode::Raw));
    assert_eq!(mode_retry_timer(&mut io, &state), ModeRetried::NotOwed);

    // A timer that fires after D0Exit finds nothing owed.
    hw.set_inject("ctl_read", FAILED);
    assert_eq!(
        set_input_mode(&state, &mut hw, 0),
        Completion::status(FAILED)
    );
    let _exit = lifecycle::d0_exit(&state, &mut hw, &mut io);
    assert_eq!(mode_retry_timer(&mut io, &state), ModeRetried::NotOwed);
}

/// Mouse packets keep coming after every recovery: past `MAX_MODE_RECOVERIES` claims in a row the
/// device is failed, once. A valid frame gives the budget back.
#[test]
fn recoveries_without_a_frame_fail_the_device_once() {
    let (state, mut hw) = started();
    let (mut io, _uppers) = with_parked_reads(vec![vec![0; 50]; 2]);
    let recover = |io: &mut Usb, hw: &mut FakeHw| {
        let outcome = interrupt_packet(io, &state, &MOUSE_PACKET);
        if outcome == Packet::RecoveryQueued {
            let _recovery = mode_recovery_work_item(hw, &state);
        }
        outcome
    };
    for _ in 0..MAX_MODE_RECOVERIES {
        assert_eq!(recover(&mut io, &mut hw), Packet::RecoveryQueued);
    }
    // A frame in between gives the budget back.
    assert!(matches!(
        interrupt_packet(&mut io, &state, &FRAME),
        Packet::Delivered { .. }
    ));
    assert_eq!(state.mode_recoveries(), 0);
    for _ in 0..MAX_MODE_RECOVERIES {
        assert_eq!(recover(&mut io, &mut hw), Packet::RecoveryQueued);
    }
    assert_eq!(io.ext.escalations, []);
    assert_eq!(recover(&mut io, &mut hw), Packet::RecoveryExhausted);
    assert_eq!(io.ext.escalations, [Escalation::ModeRecovery]);
    assert_eq!(recover(&mut io, &mut hw), Packet::RecoveryPending);
    assert_eq!(
        io.ext.escalations,
        [Escalation::ModeRecovery],
        "the device is failed once"
    );

    // D0Entry (after the restart) gives the budget back.
    let _exit = lifecycle::d0_exit(&state, &mut hw, &mut io);
    assert_eq!(
        lifecycle::d0_entry(&state, &mut hw, &mut io),
        STATUS_SUCCESS
    );
    assert_eq!(recover(&mut io, &mut hw), Packet::RecoveryQueued);
}
