use super::*;
use crate::hid::read_tracker::{LowerReadOrigin, PostSendAction};
use crate::spi::status::{STATUS_SUCCESS, STATUS_UNSUCCESSFUL};

type Tracker = ReadTracker<u32, 4>;

#[test]
fn power_sequence() {
    let mut session = SpiSession::new();
    let mut tracker = Tracker::new();
    assert_eq!(session.status(), DeviceStatus::D3);
    session.enter_d0();
    assert_eq!(session.status(), DeviceStatus::D0ActiveAndUnconfigured);
    assert!(!session.is_configured());
    assert_eq!(
        session.mode_switched(STATUS_UNSUCCESSFUL),
        ModeSwitched::StartRecoveryTimer(RECOVERY_TIMER_DUE_TIME)
    );
    let ticket = session.begin_recovery(&tracker).expect("waiting");
    assert_eq!(
        session.finish_recovery(&tracker, ticket, STATUS_SUCCESS),
        RecoveryAction::Configured
    );
    assert!(session.is_configured());
    assert_eq!(session.backlog_reads(&tracker, 3), 3);
    let reads = session.suspend(&mut tracker);
    assert_eq!(reads.iter().count(), 0);
    assert_eq!(session.status(), DeviceStatus::D3);
}

/// [`SpiSession::admit`] and a successful send, as the pipeline registers a read.
fn send(session: &SpiSession, tracker: &mut Tracker, read: u32) -> ReadTicket {
    let ticket = session.admit(tracker, read).expect("free slot");
    assert_eq!(
        tracker.complete_send(read, ticket, true),
        PostSendAction::None
    );
    ticket
}

#[test]
fn claims_need_a_configured_device_and_a_free_slot() {
    let mut session = SpiSession::new();
    let mut tracker = Tracker::new();
    assert_eq!(
        session.admit(&mut tracker, 1),
        Err(ClaimRefused::NotConfigured)
    );
    session.enter_d0();
    assert_eq!(
        session.mode_switched(STATUS_SUCCESS),
        ModeSwitched::Configured
    );
    let tickets = [1, 2, 3, 4].map(|read| send(&session, &mut tracker, read));
    assert_eq!(
        session.admit(&mut tracker, 5),
        Err(ClaimRefused::TooManyInFlight)
    );
    assert_eq!(tracker.in_flight(), 4);
    assert_eq!(session.backlog_reads(&tracker, 6), 2);
    assert_eq!(tracker.finish(2, tickets[1]), LowerReadOrigin::Current);
    let _reclaimed = send(&session, &mut tracker, 5);
}

#[test]
fn recovery_retries_then_escalates_and_ignores_stale_epoch() {
    let mut session = SpiSession::new();
    let mut tracker = Tracker::new();
    assert_eq!(session.begin_recovery(&tracker), None);

    session.enter_d0();
    let stale = session.begin_recovery(&tracker).expect("unconfigured");
    let _cancelled = session.suspend(&mut tracker);
    session.enter_d0();
    assert_eq!(
        session.finish_recovery(&tracker, stale, STATUS_SUCCESS),
        RecoveryAction::Ignored
    );

    for _ in 1..MAX_RECOVERY_RETRIES {
        let ticket = session.begin_recovery(&tracker).expect("unconfigured");
        assert_eq!(
            session.finish_recovery(&tracker, ticket, STATUS_UNSUCCESSFUL),
            RecoveryAction::Retry(RECOVERY_TIMER_DUE_TIME)
        );
    }
    let last = session.begin_recovery(&tracker).expect("unconfigured");
    assert_eq!(
        session.finish_recovery(&tracker, last, STATUS_UNSUCCESSFUL),
        RecoveryAction::FailDevice
    );
}

#[test]
fn read_failure_backoff_and_escalation() {
    let mut session = SpiSession::new();
    assert_eq!(session.read_failed(), ReplenishAction::None);

    session.enter_d0();
    let _configured = session.mode_switched(STATUS_SUCCESS);
    assert_eq!(
        session.read_failed(),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME)
    );
    assert_eq!(
        session.read_failed(),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME * 2)
    );
    session.read_succeeded();
    for _ in 0..MAX_READ_RETRIES {
        assert!(matches!(session.read_failed(), ReplenishAction::Retry(_)));
    }
    assert_eq!(session.read_failed(), ReplenishAction::FailDevice);
}
