use super::*;

#[test]
fn read_events_back_off_and_reset_after_success() {
    let state = DeviceState::new();
    state.power().enter_d0();
    let failed = LowerReadClass::Failed { status: -1 };
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(state.on_read(failed), ReadAction::Retry);
    }
    assert_eq!(state.on_read(failed), ReadAction::ArmTimer);
    assert_eq!(
        state.on_read(LowerReadClass::OtherReport { report_id: 1 }),
        ReadAction::Retry
    );
    assert_eq!(state.on_read(failed), ReadAction::Retry);
    assert_eq!(
        state.on_read(LowerReadClass::Report { length: 13 }),
        ReadAction::Deliver(13)
    );
}

#[test]
fn state_round_trip() {
    let s = DeviceSnapshot {
        source_open: true,
        qpc_frequency: -5,
        ptp_report_touch: true,
        ..DeviceSnapshot::default()
    };
    assert_eq!(DeviceState::with(&s).snapshot(), s);
    assert_eq!(
        DeviceState::new().snapshot(),
        DeviceSnapshot {
            ptp_input_on: true,
            ptp_report_touch: true,
            ptp_report_button: true,
            ..DeviceSnapshot::default()
        }
    );
}
