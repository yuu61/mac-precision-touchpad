//! Continuous-reader callbacks (`EvtUsbTargetPipeReadComplete`, `EvtUsbTargetPipeReadersFailed`),
//! the reader watchdog and the mode-retry timer.
//!
//! What each callback does is one function of `amtptp_usb_bt::usb` ([`interrupt_packet`],
//! [`lifecycle::on_readers_failed`], [`lifecycle::reader_watchdog`], [`mode_retry_timer`]);
//! [`ReaderCalls`] makes the framework calls they ask for, and traces the device failures.

use core::slice;
use core::sync::atomic::Ordering;

use amtptp_core::io::pipeline::{Clock, Delivery, DeliveryStep, UpperReads};
use amtptp_usb_bt::usb::lifecycle::{self, ReaderFailureAction};
use amtptp_usb_bt::usb::mode::RecoveryClaim;
use amtptp_usb_bt::usb::reader::{
    Escalation, ModeRetried, Packet, ReaderIo, interrupt_packet, mode_retry_timer,
};
use tracelogging as tlg;
use wdf_support::device::fail_and_restart;
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_STATE};
use wdf_support::pipeline::{self, LockedQueue, RequestHandle};
use wdf_support::requests::Requests;
use wdf_support::time;
use wdk_sys::{
    BOOLEAN, NTSTATUS, USBD_STATUS, WDFCONTEXT, WDFMEMORY, WDFTIMER, WDFUSBPIPE,
    call_unsafe_wdf_function_binding,
};

use crate::PROVIDER;
use crate::context::DeviceContext;
use crate::trace::{KW_INPUT, KW_QUEUE};

/// The framework calls of the reader path and of the internal-IOCTL dispatchers
/// ([`crate::requests`]), for one callback.
pub(crate) struct ReaderCalls<'a> {
    pub(crate) context: &'a DeviceContext,
    /// The calls on a request from HIDCLASS that a dispatcher answers.
    pub(crate) requests: Requests,
}

impl<'a> ReaderCalls<'a> {
    /// The calls for the device `context` belongs to.
    ///
    /// # Safety
    /// `context` is the context of a live device set up by `create_device`, and the value is used
    /// inside one callback of that device, at IRQL <= `DISPATCH_LEVEL`. A request passed to its
    /// calls is the request of that callback, from HIDCLASS, which the driver owns until the core
    /// completes it or hands it on.
    pub(crate) const unsafe fn new(context: &'a DeviceContext) -> Self {
        Self {
            context,
            // SAFETY: caller contract.
            requests: unsafe { Requests::new() },
        }
    }
}

impl Clock for ReaderCalls<'_> {
    fn query_performance_counter(&mut self) -> i64 {
        time::query_performance_counter()
    }

    fn query_performance_frequency(&mut self) -> i64 {
        time::query_performance_frequency()
    }
}

impl UpperReads for ReaderCalls<'_> {
    type Upper = RequestHandle;
    type Locked = LockedQueue;

    fn park_read(&mut self, upper: RequestHandle) -> NTSTATUS {
        let queue = self.context.input_queue();
        if queue.is_null() {
            // Unreachable: a device without its `InputQueue` fails `AddDevice` (KM-X5).
            return STATUS_INVALID_DEVICE_STATE;
        }
        // SAFETY: the dispatcher handed over a request it owns; `InputQueue` is the device's manual
        // queue (`new`).
        let status = unsafe { pipeline::park_read(queue, upper) };
        if !NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "WdfRequestForwardToIoQueueFailed",
                level(Error),
                keyword(KW_QUEUE),
                win_ntstatus("Status", &status)
            );
        }
        status
    }

    fn complete_upper(&mut self, upper: RequestHandle, status: NTSTATUS) {
        // SAFETY: the core completes a request it owns (a `READ_REPORT` refused by the queue or
        // taken from it, or a request its dispatcher answered) exactly once, and never while it
        // holds the pipeline lock.
        unsafe { pipeline::complete_upper(upper, status) };
    }

    fn with_delivery<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut LockedQueue, &mut Delivery<RequestHandle>) -> T,
    {
        // SAFETY: the lock was created in `create_device`, the core never nests it, and
        // `InputQueue` is the device's manual queue (`new`).
        unsafe {
            pipeline::with_locked_queue(&self.context.pipeline, self.context.input_queue(), f)
        }
    }
}

impl ReaderIo for ReaderCalls<'_> {
    fn enqueue_mode_recovery(&mut self) {
        // SAFETY: the work item was created in `create_device` (parent: the device); callable at
        // IRQL <= DISPATCH_LEVEL.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfWorkItemEnqueue,
                self.context.mode_recovery.load(Ordering::Acquire)
            );
        }
    }

    fn flush_mode_recovery(&mut self) {
        // SAFETY: as above. The core flushes only from `D0Exit`, at PASSIVE_LEVEL, with no mode
        // lock held.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfWorkItemFlush,
                self.context.mode_recovery.load(Ordering::Acquire)
            );
        }
    }

    fn stop_mode_retry_timer(&mut self) {
        let timer = self.context.mode_retry_timer.load(Ordering::Acquire);
        if timer.is_null() {
            return;
        }
        // SAFETY: the device's timer (created in DeviceAdd); the core stops it only from `D0Exit`,
        // at PASSIVE_LEVEL and outside the timer's callback, so Wait = TRUE is allowed.
        let _was_queued = unsafe { call_unsafe_wdf_function_binding!(WdfTimerStop, timer, 1) };
    }

    fn start_reader_watchdog(&mut self) {
        let watchdog = self.context.reader_watchdog.load(Ordering::Acquire);
        if watchdog.is_null() {
            return;
        }
        tlg::write_event!(
            PROVIDER,
            "ReaderWatchdogStarted",
            level(Informational),
            keyword(KW_INPUT)
        );
        // SAFETY: the device's timer (created in DeviceAdd); callable at <= DISPATCH_LEVEL.
        let _was_queued = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStart,
                watchdog,
                lifecycle::READER_WATCHDOG_DUE_TIME
            )
        };
    }

    fn stop_reader_watchdog(&mut self) {
        let watchdog = self.context.reader_watchdog.load(Ordering::Acquire);
        if watchdog.is_null() {
            return;
        }
        // SAFETY: the device's timer (created in DeviceAdd); the core stops it only from `D0Exit`,
        // at PASSIVE_LEVEL and outside the timer's callback, so Wait = TRUE is allowed.
        let _was_queued = unsafe { call_unsafe_wdf_function_binding!(WdfTimerStop, watchdog, 1) };
    }

    fn fail_device(&mut self, reason: Escalation) {
        match reason {
            Escalation::ModeRecovery => {
                tlg::write_event!(
                    PROVIDER,
                    "ModeRecoveryEscalated",
                    level(Error),
                    keyword(KW_INPUT),
                    u32("ModeRecoveries", &self.context.state.mode_recoveries())
                );
            }
            Escalation::ReaderRestarts(status) => {
                tlg::write_event!(
                    PROVIDER,
                    "ReadersFailedEscalated",
                    level(Error),
                    keyword(KW_INPUT),
                    win_ntstatus("Status", &status)
                );
            }
            Escalation::ReaderStall(failures) => {
                tlg::write_event!(
                    PROVIDER,
                    "ReaderStallRestart",
                    level(Error),
                    keyword(KW_INPUT),
                    u32("ReaderFailures", &failures)
                );
            }
        }
        // SAFETY: the parent device of this context is live; IRQL <= DISPATCH_LEVEL.
        unsafe { fail_and_restart(self.context.device()) };
    }
}

/// `EvtUsbTargetPipeReadComplete` of the continuous reader. IRQL <= `DISPATCH_LEVEL`, non-paged.
pub(crate) unsafe extern "C" fn evt_usb_interrupt_pipe_read_complete(
    _pipe: WDFUSBPIPE,
    buffer: WDFMEMORY,
    num_bytes_transferred: usize,
    context: WDFCONTEXT,
) {
    // SAFETY: `context` is the `DeviceContext` pointer configured on the continuous reader, alive
    // until `D0Exit` stops the pipe before device deletion.
    let Some(context) = (unsafe { context.cast::<DeviceContext>().cast_const().as_ref() }) else {
        return;
    };

    let mut size: usize = 0;
    // SAFETY: `buffer` is the reader's live `WDFMEMORY` for the duration of this callback.
    let data =
        unsafe { call_unsafe_wdf_function_binding!(WdfMemoryGetBuffer, buffer, &raw mut size) };
    if data.is_null() {
        tlg::write_event!(
            PROVIDER,
            "ReaderBufferMissing",
            level(Informational),
            keyword(KW_INPUT)
        );
        return;
    }
    // SAFETY: WDF's reader buffer of `size` bytes, read-only during this callback.
    let whole = unsafe { slice::from_raw_parts(data.cast::<u8>().cast_const(), size) };
    let Some(packet) = whole.get(..num_bytes_transferred) else {
        trace_malformed(num_bytes_transferred);
        return;
    };

    if context.input_queue().is_null() {
        // Unreachable: a device without its `InputQueue` fails `AddDevice` (KM-X5).
        return;
    }
    // SAFETY: the context of the live device whose reader completed; IRQL <= DISPATCH_LEVEL.
    let mut io = unsafe { ReaderCalls::new(context) };
    match interrupt_packet(&mut io, &context.state, packet) {
        Packet::RecoveryQueued => {
            tlg::write_event!(
                PROVIDER,
                "ModeRecoveryQueued",
                level(Informational),
                keyword(KW_INPUT),
                u32("ModeRecoveries", &context.state.mode_recoveries())
            );
        }
        Packet::RecoveryPending | Packet::RecoveryExhausted | Packet::ModeOff => {}
        Packet::Malformed => trace_malformed(num_bytes_transferred),
        Packet::NoParkedRead => {
            tlg::write_event!(
                PROVIDER,
                "NoPendingReadReport",
                level(Verbose),
                keyword(KW_INPUT)
            );
        }
        Packet::Delivered {
            contact_count,
            button,
            failure: None,
        } => {
            tlg::write_event!(
                PROVIDER,
                "InputReport",
                level(Verbose),
                keyword(KW_INPUT),
                u8("ContactCount", &contact_count),
                u8("Button", &button)
            );
        }
        Packet::Delivered {
            failure: Some((step, status)),
            ..
        } => {
            if step == DeliveryStep::OutputMemory {
                tlg::write_event!(
                    PROVIDER,
                    "ReadReportRetrieveOutputMemoryFailed",
                    level(Error),
                    keyword(KW_INPUT),
                    win_ntstatus("Status", &status)
                );
            }
            tlg::write_event!(
                PROVIDER,
                "ReadReportCompletionFailed",
                level(Error),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
    }
}

/// Traces a packet that is not a frame of the device's format.
fn trace_malformed(length: usize) {
    tlg::write_event!(
        PROVIDER,
        "MalformedInput",
        level(Informational),
        keyword(KW_INPUT),
        usize("Length", &length)
    );
}

/// `EvtUsbTargetPipeReadersFailed`: bounds pipe-reset retries and escalates persistent hardware
/// faults to `WdfDeviceSetFailed(AttemptRestart)` instead of spinning forever.
pub(crate) unsafe extern "C" fn evt_usb_interrupt_readers_failed(
    pipe: WDFUSBPIPE,
    status: NTSTATUS,
    usbd_status: USBD_STATUS,
) -> BOOLEAN {
    tlg::write_event!(
        PROVIDER,
        "ReadersFailed",
        level(Warning),
        keyword(KW_INPUT),
        win_ntstatus("Status", &status),
        i32_hex("UsbdStatus", &usbd_status)
    );
    let target = crate::usb::pipe_io_target(pipe);
    if target.is_null() {
        return BOOLEAN::from(false);
    }
    // SAFETY: `pipe` (and its I/O target) is a live object owned by one of this driver's `WDFDEVICE`s.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetGetDevice, target) };
    // SAFETY: `device` belongs to this driver; IRQL <= `DISPATCH_LEVEL`.
    let Some(context) = (unsafe { DeviceContext::of(device) }) else {
        return BOOLEAN::from(false);
    };
    // SAFETY: the context of the live device whose reader failed; IRQL <= DISPATCH_LEVEL.
    let mut io = unsafe { ReaderCalls::new(context) };
    let action = lifecycle::on_readers_failed(&mut io, &context.state, status, usbd_status);
    BOOLEAN::from(action == ReaderFailureAction::Restart)
}

/// The reader watchdog (not in C), `READER_WATCHDOG_DUE_TIME` after a reader restart, at
/// `DISPATCH_LEVEL`: restarts the device when no valid packet arrived since the failure
/// ([`lifecycle::reader_watchdog`], KM-X8).
pub(crate) unsafe extern "C" fn evt_reader_watchdog(timer: WDFTIMER) {
    // SAFETY: DeviceAdd created this timer with the WDFDEVICE as its parent.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) };
    // SAFETY: the parent device is alive while its child timer runs.
    let Some(context) = (unsafe { DeviceContext::of(device) }) else {
        return;
    };
    // SAFETY: the context of the timer's live parent device; IRQL <= DISPATCH_LEVEL.
    let mut io = unsafe { ReaderCalls::new(context) };
    if !lifecycle::reader_watchdog(&mut io, &context.state) {
        tlg::write_event!(
            PROVIDER,
            "ReaderWatchdogPassed",
            level(Informational),
            keyword(KW_INPUT)
        );
    }
}

/// The mode-retry timer (not in C, KM-X9), `MODE_RETRY_DUE_TIME` after a switch to raw frames
/// failed, at `DISPATCH_LEVEL`: queues a mode recovery while the switch is still owed
/// ([`mode_retry_timer`]).
pub(crate) unsafe extern "C" fn evt_mode_retry_timer(timer: WDFTIMER) {
    // SAFETY: DeviceAdd created this timer with the WDFDEVICE as its parent.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) };
    // SAFETY: the parent device is alive while its child timer runs.
    let Some(context) = (unsafe { DeviceContext::of(device) }) else {
        return;
    };
    // SAFETY: the context of the timer's live parent device; IRQL <= DISPATCH_LEVEL.
    let mut io = unsafe { ReaderCalls::new(context) };
    let retried = mode_retry_timer(&mut io, &context.state);
    tlg::write_event!(
        PROVIDER,
        "ModeRetryTimer",
        level(Informational),
        keyword(KW_INPUT),
        bool8("Owed", &(retried != ModeRetried::NotOwed)),
        bool8(
            "Queued",
            &(retried == ModeRetried::Claimed(RecoveryClaim::Queue))
        ),
        u32("ModeRecoveries", &context.state.mode_recoveries())
    );
}
