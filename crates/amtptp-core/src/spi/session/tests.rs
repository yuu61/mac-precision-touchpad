use super::*;
use crate::hid::status::STATUS_NO_SUCH_DEVICE;
use crate::hid::status::{STATUS_SUCCESS, STATUS_UNSUCCESSFUL};

type Tracker = ReadTracker<u32, 4>;

/// A session in D0 whose mode switch had `status`.
fn switched(tracker: &Tracker, status: NtStatus) -> SpiSession {
    let mut session = SpiSession::new();
    session.enter_d0();
    let _switched = session.mode_switched(tracker, status);
    session
}

#[test]
fn power_sequence() {
    let mut session = SpiSession::new();
    let mut tracker = Tracker::new();
    assert_eq!(session.status(), DeviceStatus::D3);
    session.enter_d0();
    assert_eq!(session.status(), DeviceStatus::D0ActiveAndUnconfigured);
    assert!(!session.is_configured());
    assert_eq!(
        session.mode_switched(&tracker, STATUS_UNSUCCESSFUL),
        ModeSwitched::StartRecoveryTimer(RECOVERY_TIMER_DUE_TIME)
    );
    let ticket = session.begin_recovery(&tracker).expect("waiting");
    assert_eq!(
        session.finish_recovery(&tracker, ticket, STATUS_SUCCESS),
        RecoveryAction::Configured
    );
    assert!(session.is_configured());
    let reads = session.suspend(&mut tracker);
    assert_eq!(reads.iter().count(), 0);
    assert_eq!(session.status(), DeviceStatus::D3);
}

#[test]
fn recovery_retries_then_escalates_and_ignores_stale_epoch() {
    let mut tracker = Tracker::new();
    let mut session = switched(&tracker, STATUS_UNSUCCESSFUL);
    let stale = session.begin_recovery(&tracker).expect("started");
    let _cancelled = session.suspend(&mut tracker);
    session.enter_d0();
    assert_eq!(
        session.finish_recovery(&tracker, stale, STATUS_SUCCESS),
        RecoveryAction::Ignored
    );

    let _switched = session.mode_switched(&tracker, STATUS_UNSUCCESSFUL);
    for _ in 1..MAX_RECOVERY_RETRIES {
        let ticket = session.begin_recovery(&tracker).expect("started");
        assert_eq!(
            session.finish_recovery(&tracker, ticket, STATUS_UNSUCCESSFUL),
            RecoveryAction::Retry(RECOVERY_TIMER_DUE_TIME)
        );
    }
    let last = session.begin_recovery(&tracker).expect("started");
    assert_eq!(
        session.finish_recovery(&tracker, last, STATUS_UNSUCCESSFUL),
        RecoveryAction::FailDevice
    );
    assert_eq!(session.begin_recovery(&tracker), None, "not started again");
}

/// A start of the recovery timer is consumed by one callback, and a start of an earlier epoch by
/// none (audit R5).
#[test]
fn a_recovery_start_serves_one_callback_of_its_epoch() {
    let mut tracker = Tracker::new();
    let mut session = SpiSession::new();
    session.enter_d0();
    assert_eq!(session.begin_recovery(&tracker), None, "never started");

    let _switched = session.mode_switched(&tracker, STATUS_UNSUCCESSFUL);
    assert!(session.begin_recovery(&tracker).is_some());
    assert_eq!(session.begin_recovery(&tracker), None, "consumed");

    let _switched = session.mode_switched(&tracker, STATUS_UNSUCCESSFUL);
    let _cancelled = session.suspend(&mut tracker);
    session.enter_d0();
    assert_eq!(
        session.begin_recovery(&tracker),
        None,
        "started before the suspend"
    );
}

/// One failed round: a read fails, and the read-retry timer runs.
fn failed_round(session: &mut SpiSession, tracker: &Tracker) -> ReplenishAction {
    let action = session.read_failed(tracker, ReadFailure::Issue);
    let _due = session.read_retry_due(tracker);
    action
}

#[test]
fn read_failure_backoff_and_escalation() {
    let mut tracker = Tracker::new();
    assert_eq!(
        SpiSession::new().read_failed(&tracker, ReadFailure::Issue),
        ReplenishAction::None
    );

    let mut session = switched(&tracker, STATUS_SUCCESS);
    assert_eq!(
        failed_round(&mut session, &tracker),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME)
    );
    assert_eq!(
        failed_round(&mut session, &tracker),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME * 2)
    );
    session.read_succeeded();
    for _ in 0..MAX_READ_RETRIES {
        assert!(matches!(
            failed_round(&mut session, &tracker),
            ReplenishAction::Retry(_)
        ));
    }
    assert_eq!(
        failed_round(&mut session, &tracker),
        ReplenishAction::FailDevice
    );

    let mut session = switched(&tracker, STATUS_SUCCESS);
    let _retry = session.read_failed(&tracker, ReadFailure::Issue);
    let _cancelled = session.suspend(&mut tracker);
    session.enter_d0();
    let _switched = session.mode_switched(&tracker, STATUS_SUCCESS);
    assert!(
        !session.read_retry_due(&tracker),
        "started before the suspend"
    );
}

#[test]
fn a_read_retry_start_serves_one_callback() {
    let tracker = Tracker::new();
    let mut session = switched(&tracker, STATUS_SUCCESS);
    assert!(!session.read_retry_due(&tracker), "never started");
    let _retry = session.read_failed(&tracker, ReadFailure::Issue);
    assert!(session.read_retry_due(&tracker));
    assert!(!session.read_retry_due(&tracker), "consumed");
}

/// The failures before the read-retry timer runs are one round, however many reads fail (audit
/// R8-7).
#[test]
fn failures_before_the_retry_belong_to_one_round() {
    let tracker = Tracker::new();
    let mut session = switched(&tracker, STATUS_SUCCESS);
    let failed = ReadFailure::Lower(STATUS_UNSUCCESSFUL);
    assert_eq!(
        session.read_failed(&tracker, failed),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME)
    );
    for _ in 0..2 * MAX_READ_RETRIES {
        assert_eq!(
            session.read_failed(&tracker, failed),
            ReplenishAction::Scheduled
        );
    }
    assert_eq!(session.phase(), Phase::Configured { read_failures: 1 });
    assert!(session.read_retry_due(&tracker));
    assert_eq!(
        session.read_failed(&tracker, failed),
        ReplenishAction::Retry(READ_RETRY_INITIAL_DUE_TIME * 2)
    );
}

/// A failure that says the device is gone spends nothing and is retried at the longest delay.
#[test]
fn device_gone_failures_are_retried_without_spending_the_budget() {
    let tracker = Tracker::new();
    let mut session = switched(&tracker, STATUS_SUCCESS);
    for _ in 0..2 * MAX_READ_RETRIES {
        assert_eq!(
            session.read_failed(&tracker, ReadFailure::Lower(STATUS_NO_SUCH_DEVICE)),
            ReplenishAction::Retry(READ_RETRY_MAX_DUE_TIME)
        );
        assert!(session.read_retry_due(&tracker));
    }
    assert_eq!(session.phase(), Phase::Configured { read_failures: 0 });
}

/// The failure that spends the read-retry budget fails the device once: the device takes no lower
/// reads, and the failures that follow (of its round, or of reads still in flight) ask for nothing,
/// until a suspend and the next `D0Entry`.
#[test]
fn a_failed_device_escalates_once() {
    let mut tracker = Tracker::new();
    let mut session = switched(&tracker, STATUS_SUCCESS);
    for _ in 0..MAX_READ_RETRIES {
        assert!(matches!(
            failed_round(&mut session, &tracker),
            ReplenishAction::Retry(_)
        ));
    }
    assert_eq!(
        session.read_failed(&tracker, ReadFailure::Issue),
        ReplenishAction::FailDevice
    );
    assert_eq!(session.phase(), Phase::Failed);
    assert!(!session.is_configured());
    assert_eq!(session.status(), DeviceStatus::D0ActiveAndUnconfigured);
    for failure in [
        ReadFailure::Issue,
        ReadFailure::Lower(STATUS_UNSUCCESSFUL),
        ReadFailure::Lower(STATUS_NO_SUCH_DEVICE),
    ] {
        assert_eq!(
            session.read_failed(&tracker, failure),
            ReplenishAction::None
        );
    }
    assert!(!session.read_retry_due(&tracker));
    assert_eq!(session.begin_recovery(&tracker), None);

    let _cancelled = session.suspend(&mut tracker);
    session.enter_d0();
    let _switched = session.mode_switched(&tracker, STATUS_SUCCESS);
    assert_eq!(session.phase(), Phase::Configured { read_failures: 0 });
}
