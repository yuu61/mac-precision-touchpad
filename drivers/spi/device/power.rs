//! SPI power transitions, the mode-recovery timer and the read-retry timer: the callbacks. What each
//! one does is in [`amtptp_core::spi::io`].

use amtptp_core::spi::io::{
    RecoveryTimer, d0_entry, d0_exit, read_retry_timer, recovery_timer,
    self_managed_io_init_or_restart, self_managed_io_suspend,
};
use amtptp_core::spi::session::RecoveryAction;
use tracelogging as tlg;
use wdf_support::ntstatus::{STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS};
use wdk_sys::{
    NTSTATUS, WDF_POWER_DEVICE_STATE, WDFDEVICE, WDFTIMER, call_unsafe_wdf_function_binding,
};

use super::device_context;
use crate::io::Io;
use crate::{PROVIDER, keyword};

/// `AmtPtpEvtDeviceD0Entry` (Device.c:319-351): `DeviceStatus = D0ActiveAndUnconfigured` and
/// initializes the reporting clock with the QPC frequency. No device I/O.
pub(super) unsafe extern "C" fn evt_device_d0_entry(
    device: WDFDEVICE,
    previous_state: WDF_POWER_DEVICE_STATE,
) -> NTSTATUS {
    // SAFETY: WDF supplies the live device to this D0 entry callback.
    let system_power_action =
        unsafe { call_unsafe_wdf_function_binding!(WdfDeviceGetSystemPowerAction, device) };
    tlg::write_event!(
        PROVIDER,
        "D0Entry",
        level(Informational),
        keyword(keyword::DRIVER),
        i32("PreviousState", &previous_state),
        i32("SystemPowerAction", &system_power_action)
    );
    // SAFETY: framework callback for one of our devices, at PASSIVE_LEVEL.
    let Some(context) = (unsafe { device_context(device) }) else {
        return STATUS_INVALID_DEVICE_STATE;
    };
    // SAFETY: the context of the live device this callback is for; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    d0_entry(&mut io, &context.runtime);
    STATUS_SUCCESS
}

/// `EvtDeviceSelfManagedIoSuspend` (not in C): runs before every `D0Exit` (power-down, resource
/// rebalance, removal and surprise removal). Marks the device suspended, cancels the lower reads in
/// flight and stops both timers, without waiting for any of them. Together with the epoch check in the
/// completion routine this fixes SPI-B12/B14 (P3).
pub(super) unsafe extern "C" fn evt_device_self_managed_io_suspend(device: WDFDEVICE) -> NTSTATUS {
    // SAFETY: framework callback for one of our devices, at PASSIVE_LEVEL.
    let Some(context) = (unsafe { device_context(device) }) else {
        return STATUS_INVALID_DEVICE_STATE;
    };
    // SAFETY: the context of the live device this callback is for; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    let suspended = self_managed_io_suspend(&mut io);
    tlg::write_event!(
        PROVIDER,
        "SelfManagedIoSuspend",
        level(Informational),
        keyword(keyword::DRIVER),
        u32("CancelledLowerReads", &count(suspended.cancelled)),
        bool8("TimerWasQueued", &suspended.timer_was_queued)
    );
    STATUS_SUCCESS
}

/// `AmtPtpEvtDeviceD0Exit`: suspends remaining in-flight reads, drains `HidQueue` with
/// `STATUS_CANCELLED`, and sends the best-effort switch back to mouse mode.
pub(super) unsafe extern "C" fn evt_device_d0_exit(
    device: WDFDEVICE,
    target_state: WDF_POWER_DEVICE_STATE,
) -> NTSTATUS {
    // SAFETY: WDF supplies the live device to this D0 exit callback.
    let system_power_action =
        unsafe { call_unsafe_wdf_function_binding!(WdfDeviceGetSystemPowerAction, device) };
    // SAFETY: framework callback for one of our devices, at PASSIVE_LEVEL.
    let Some(context) = (unsafe { device_context(device) }) else {
        return STATUS_INVALID_DEVICE_STATE;
    };
    // SAFETY: the context of the live device this callback is for; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    let exited = d0_exit(&mut io);
    tlg::write_event!(
        PROVIDER,
        "D0Exit",
        level(Informational),
        keyword(keyword::DRIVER),
        i32("TargetState", &target_state),
        i32("SystemPowerAction", &system_power_action),
        u32("CancelledReads", &count(exited.drained))
    );
    STATUS_SUCCESS
}

/// `AmtPtpEvtDeviceSelfManagedIoInitOrRestart` (Device.c:397-427), registered for both
/// `SelfManagedIoInit` and `SelfManagedIoRestart`; `PASSIVE_LEVEL`.
///
/// Runs the mode switch. Success: `DeviceStatus = D0ActiveAndConfigured`, a new reporting session, and
/// one lower read for every upstream read already waiting in `HidQueue` (P3 fix of SPI-B13). Failure:
/// start the 5 s recovery timer. Always `STATUS_SUCCESS`.
pub(super) unsafe extern "C" fn evt_device_self_managed_io_init_or_restart(
    device: WDFDEVICE,
) -> NTSTATUS {
    // SAFETY: framework callback for one of our devices, at PASSIVE_LEVEL.
    let Some(context) = (unsafe { device_context(device) }) else {
        return STATUS_INVALID_DEVICE_STATE;
    };
    // SAFETY: the context of the live device this callback is for; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    let outcome = self_managed_io_init_or_restart(&mut io, &context.runtime);
    if let Some(issued) = outcome.configured {
        trace_configured(b"SelfManagedIo", issued);
    }
    if outcome.recovery_timer_started {
        tlg::write_event!(
            PROVIDER,
            "SetStateFailedRetryIn5s",
            level(Error),
            keyword(keyword::DRIVER),
            win_ntstatus("Status", &outcome.set_state)
        );
    }
    STATUS_SUCCESS
}

/// `AmtPtpPowerRecoveryTimerCallback` (Device.c:541-562): the passive-level timer callback (a framework
/// work item), 5 s after a failed mode switch.
///
/// Only while the device is in D0 and still waiting for the mode switch (P3 fix of SPI-B12: the C
/// callback also ran in D3 and after a successful restart), and only for a timer started in the
/// current power cycle (audit R5): run the mode switch again. Success, unless
/// the device was suspended meanwhile: `DeviceStatus = D0ActiveAndConfigured`, a new reporting session,
/// and one lower read for every queued upstream read. Failure: the timer again, then the device fails.
pub(super) unsafe extern "C" fn power_recovery_timer_callback(timer: WDFTIMER) {
    // SAFETY: `timer` is the framework's timer handle for this callback.
    let device: WDFDEVICE =
        unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) }.cast();
    // SAFETY: the timer's parent is the device it was created for (AddDevice);
    // the callback runs at PASSIVE_LEVEL.
    let Some(context) = (unsafe { device_context(device) }) else {
        return;
    };
    // SAFETY: the context of the timer's live parent device; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    match recovery_timer(&mut io, &context.runtime) {
        RecoveryTimer::Skipped(device_status) => {
            tlg::write_event!(
                PROVIDER,
                "PowerRecoveryTimerSkipped",
                level(Informational),
                keyword(keyword::DRIVER),
                u32("DeviceStatus", &(device_status as u32))
            );
        }
        RecoveryTimer::Ran {
            set_state,
            action,
            issued,
        } => {
            tlg::write_event!(
                PROVIDER,
                "PowerRecoveryTimer",
                level(Informational),
                keyword(keyword::DRIVER),
                win_ntstatus("Status", &set_state),
                bool8("Configured", &(action == RecoveryAction::Configured)),
                u32("ReadsIssued", &count(issued))
            );
        }
    }
}

/// Passive-level replenishment callback that issues missing lower reads after a transient issue or
/// lower-completion failure. A timer started before the last suspend does nothing (audit R5).
pub(super) unsafe extern "C" fn read_retry_timer_callback(timer: WDFTIMER) {
    // SAFETY: `timer` was created with `device` as parent in `initialize_device`.
    let device: WDFDEVICE =
        unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) }.cast();
    // SAFETY: live device at `PASSIVE_LEVEL`.
    let Some(context) = (unsafe { device_context(device) }) else {
        return;
    };
    // SAFETY: the context of the timer's live parent device; PASSIVE_LEVEL.
    let mut io = unsafe { Io::new(context) };
    if read_retry_timer(&mut io).is_none() {
        tlg::write_event!(
            PROVIDER,
            "ReadRetryTimerSkipped",
            level(Informational),
            keyword(keyword::DRIVER)
        );
    }
}

/// A count as the `u32` trace field it has always been.
fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Trace for a transition to configured and the backlog reads issued for it.
fn trace_configured(source: &[u8], issued: usize) {
    tlg::write_event!(
        PROVIDER,
        "Configured",
        level(Informational),
        keyword(keyword::DRIVER),
        str8("Source", source),
        u32("BacklogReadsIssued", &count(issued))
    );
}
