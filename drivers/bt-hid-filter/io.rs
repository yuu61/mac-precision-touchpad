//! The framework calls of the filter (`Input.c`, `Hid.c` and the WDF calls of `Device.c`).
//!
//! [`amtptp_usb_bt::bluetooth::io`] decides what happens and in which order; [`Filter`] makes each
//! call it asks for, and traces the ones that fail. The lower-read completion is in [`completion`],
//! the calls on requests the dispatcher answers itself in [`upper`].

mod completion;
mod upper;

use core::mem::size_of;
use core::ptr::null_mut;

use amtptp_core::hid::ioctl::{IOCTL_HID_FLUSH_QUEUE, IOCTL_HID_SET_FEATURE};
use amtptp_core::hid::status::NtStatus;
use amtptp_core::io::pipeline::{Clock, Delivery, LowerReads, ReadPipeline, UpperReads};
use amtptp_core::io::read_tracker::ReadTicket;
use amtptp_usb_bt::bluetooth::ModeSwitch;
use amtptp_usb_bt::bluetooth::bth::PADDED_REPORT_LEN;
use amtptp_usb_bt::bluetooth::io::FilterIo;
use tracelogging as tlg;
use wdf_support::device::fail_and_restart;
use wdf_support::init::{memory_descriptor_init_buffer, sync_send_options};
use wdf_support::ntstatus::NT_SUCCESS;
use wdf_support::pipeline::{self, LockedQueue, MemoryHandle, RequestHandle};
use wdf_support::requests::Requests;
use wdf_support::time;
use wdk_sys::{
    _WDF_DEVICE_FAILED_ACTION, NTSTATUS, ULONG, ULONG_PTR, WDFIOTARGET, WDFMEMORY_OFFSET,
    call_unsafe_wdf_function_binding,
};

use crate::context::{DeviceContext, LOWER_READS};
use crate::{KW_DEVICE, KW_HID, KW_INPUT, PROVIDER};

const _: () = assert!(size_of::<ULONG_PTR>() == size_of::<usize>());

/// The device's framework calls, for one callback. Holds only a shared reference to the device
/// context (its state is atomic or behind the pipeline lock), so independent instances can coexist,
/// e.g. when a lower read completes synchronously inside `WdfRequestSend` on the dispatch path.
pub(crate) struct Filter<'a> {
    ctx: &'a DeviceContext,
    /// The calls on a request from HIDCLASS that the dispatcher answers (`upper`).
    requests: Requests,
}

impl<'a> Filter<'a> {
    /// The calls for the device `ctx` belongs to.
    ///
    /// The value is used inside one callback of that device (or of an object parented to it), at
    /// IRQL <= `DISPATCH_LEVEL`; `ctx` is the context of a live device set up by `create_device`.
    pub(crate) const fn new(ctx: &'a DeviceContext) -> Self {
        Self {
            ctx,
            // SAFETY: the core passes only the request of the dispatcher's callback to these
            // calls, which the driver owns until the core completes it; a feature request is
            // HIDCLASS's.
            requests: unsafe { Requests::new() },
        }
    }

    /// The device context.
    pub(crate) const fn context(&self) -> &'a DeviceContext {
        self.ctx
    }
}

impl Clock for Filter<'_> {
    fn query_performance_counter(&mut self) -> i64 {
        time::query_performance_counter()
    }

    fn query_performance_frequency(&mut self) -> i64 {
        time::query_performance_frequency()
    }
}

impl UpperReads for Filter<'_> {
    type Upper = RequestHandle;
    type Locked = LockedQueue;

    fn park_read(&mut self, upper: RequestHandle) -> NTSTATUS {
        // SAFETY: the dispatcher handed over a request it owns; `HidReadQueue` is this device's
        // manual queue (created in AddDevice, lives as long as the device).
        let status = unsafe { pipeline::park_read(self.ctx.hid_read_queue(), upper) };
        if !NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "ForwardToReadQueueFailed",
                level(Error),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        status
    }

    fn complete_upper(&mut self, upper: RequestHandle, status: NTSTATUS) {
        tlg::write_event!(
            PROVIDER,
            "RequestCompleted",
            level(Verbose),
            keyword(KW_HID),
            pointer("Request", &upper.get().addr()),
            win_ntstatus("Status", &status)
        );
        // SAFETY: the core completes a request it owns (presented to the dispatch callback, refused
        // by the queue or taken from it) exactly once, and never while it holds the pipeline lock
        // (the recording model of the host tests checks both).
        unsafe { pipeline::complete_upper(upper, status) };
    }

    fn with_delivery<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut LockedQueue, &mut Delivery<RequestHandle>) -> T,
    {
        self.with_pipeline(|locked, state| f(locked, &mut state.delivery))
    }
}

impl LowerReads for Filter<'_> {
    type Target = WDFIOTARGET;
    type Read = RequestHandle;
    type Memory = MemoryHandle;
    type LockedReads = LockedQueue;
    type Session = ();

    fn create_read(&mut self, target: WDFIOTARGET) -> Result<RequestHandle, NTSTATUS> {
        // SAFETY: a live device; `target` is the source's remote target, which the driver never
        // deletes (it lives as long as the device, open or closed).
        let created = unsafe { LOWER_READS.create(self.ctx.device(), target) };
        if let Err(status) = created {
            // "This can fail for Bluetooth devices" (Input.c:59): the core starts the 3 s timer.
            tlg::write_event!(
                PROVIDER,
                "LowerReadCreateFailed",
                level(Error),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status)
            );
        }
        created
    }

    fn create_read_memory(&mut self, _read: RequestHandle) -> Result<MemoryHandle, NTSTATUS> {
        // SAFETY: the lookaside list was created in AddDevice (parent = device, HF-B15) and lives
        // as long as the device.
        let created = unsafe { pipeline::lookaside_memory(self.ctx.hid_read_buffer_lookaside()) };
        if let Err(status) = created {
            tlg::write_event!(
                PROVIDER,
                "LowerReadMemoryFailed",
                level(Error),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status)
            );
        }
        created
    }

    fn format_read(
        &mut self,
        target: WDFIOTARGET,
        read: RequestHandle,
        memory: MemoryHandle,
    ) -> NTSTATUS {
        // One padded report: HIDCLASS completes a read with as many whole reports as fit.
        let mut offset = WDFMEMORY_OFFSET {
            BufferOffset: 0,
            BufferLength: PADDED_REPORT_LEN,
        };
        // SAFETY: `read` is a driver-created request for `target`; `memory` is its 1024-byte
        // lookaside buffer, of which the first PADDED_REPORT_LEN bytes are read into; no device
        // offset.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetFormatRequestForRead,
                target,
                read.get(),
                memory.get(),
                &raw mut offset,
                null_mut()
            )
        };
        if !NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "LowerReadFormatFailed",
                level(Error),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status)
            );
        }
        status
    }

    fn set_read_completion(&mut self, read: RequestHandle, memory: MemoryHandle) {
        // SAFETY: `read` was created by `create_read` as a child of this context's device and is
        // not sent yet; `memory` is the memory it was formatted with.
        unsafe { LOWER_READS.set_completion(read, self.ctx, memory) };
    }

    fn send_read(&mut self, target: WDFIOTARGET, read: RequestHandle, ticket: ReadTicket) -> bool {
        // SAFETY: formatted for `target` and armed above; the core sends outside the pipeline lock.
        let sent = unsafe { LOWER_READS.send(read, target, ticket) };
        if !sent {
            tlg::write_event!(
                PROVIDER,
                "LowerReadSendFailed",
                level(Error),
                keyword(KW_DEVICE)
            );
        }
        sent
    }

    fn cancel_read(&mut self, read: RequestHandle) {
        // SAFETY: the core referenced `read` under the lock and has released the lock; the read
        // was sent.
        unsafe { pipeline::cancel_read(read) };
    }

    fn delete_read(&mut self, read: RequestHandle) {
        // SAFETY: a request this driver created, never sent or already completed, and no longer in
        // the read tracker (the core unregisters it first).
        unsafe { pipeline::delete(read) };
    }

    fn delete_read_memory(&mut self, memory: MemoryHandle) {
        // SAFETY: the lookaside memory of a request that is not pending; deleted after the request
        // (HF-B10: its handle was read from the request context before the request was deleted).
        unsafe { pipeline::delete(memory) };
    }

    fn with_pipeline<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut LockedQueue, &mut ReadPipeline<RequestHandle, RequestHandle>) -> T,
    {
        // SAFETY: the lock was created in `create_device`, the core never nests it, and
        // `HidReadQueue` is the device's manual queue; IRQL <= DISPATCH_LEVEL (`new`).
        unsafe { pipeline::with_locked_queue(&self.ctx.pipeline, self.ctx.hid_read_queue(), f) }
    }
}

impl FilterIo for Filter<'_> {
    /// The data source's target object, created in `AddDevice`. The core asks only while the power
    /// word says the source is open; a target that closed meanwhile is still valid (the driver
    /// never deletes it), so its requests fail.
    fn source_target(&mut self) -> WDFIOTARGET {
        self.ctx.source_target()
    }

    fn start_recovery_timer(&mut self, due_time: i64) {
        tlg::write_event!(
            PROVIDER,
            "RecoveryTimerStarted",
            level(Informational),
            keyword(KW_DEVICE),
            i64("DueTime", &due_time)
        );
        // SAFETY: the timer was created in AddDevice (parent = device); WdfTimerStart is callable at
        // <= DISPATCH_LEVEL. Its BOOLEAN (already queued) is ignored, as in C.
        let _was_queued = unsafe {
            call_unsafe_wdf_function_binding!(WdfTimerStart, self.ctx.recovery_timer(), due_time)
        };
    }

    fn stop_recovery_timer(&mut self) -> bool {
        // SAFETY: the timer was created in AddDevice (parent = device); Wait = FALSE is allowed at
        // <= DISPATCH_LEVEL. A callback that is already running is not waited for (its mode switch
        // can block up to SYNC_IO_TIMEOUT); it finds the device out of D0 and stops.
        let was_queued = unsafe {
            call_unsafe_wdf_function_binding!(WdfTimerStop, self.ctx.recovery_timer(), 0)
        } != 0;
        tlg::write_event!(
            PROVIDER,
            "RecoveryTimerStopped",
            level(Informational),
            keyword(KW_DEVICE),
            bool8("WasQueued", &was_queued)
        );
        was_queued
    }

    fn enqueue_recovery_work_item(&mut self) {
        // SAFETY: the work item was created in AddDevice (parent = device); WdfWorkItemEnqueue is
        // callable at <= DISPATCH_LEVEL (a no-op if already queued).
        unsafe {
            call_unsafe_wdf_function_binding!(WdfWorkItemEnqueue, self.ctx.recovery_work_item());
        };
    }

    /// The mode switch (Device.c:371-418, reworked for the data source): the class
    /// `IOCTL_HID_SET_FEATURE` with the report as input, sent synchronously, bounded by
    /// `SYNC_IO_TIMEOUT` (HF-B27). A shorter timeout would not end it sooner: the stack below
    /// ignores the cancel and fails a switch the trackpad leaves unanswered 5.0 s after it was sent
    /// (with a 1 s timeout on hardware, 2026-12-13).
    fn send_mode_switch(&mut self, target: WDFIOTARGET, report: ModeSwitch) -> NtStatus {
        let mut input = memory_descriptor_init_buffer(
            report.payload.as_ptr().cast_mut().cast(),
            report.payload.len() as ULONG,
        );
        let mut options = sync_send_options(0);
        let started = time::query_performance_counter();
        // SAFETY: the class IOCTL only reads the static report; the target is the source's, valid
        // as long as the device; the core sends the mode switch only from the PnP, timer and
        // work-item callbacks, which run at PASSIVE_LEVEL.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetSendIoctlSynchronously,
                target,
                null_mut(),
                IOCTL_HID_SET_FEATURE,
                &raw mut input,
                null_mut(),
                &raw mut options,
                null_mut()
            )
        };
        let elapsed_ms = elapsed_ms_since(started);
        if NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "MultitouchModeSet",
                level(Informational),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status),
                u64("ElapsedMs", &elapsed_ms)
            );
        } else {
            tlg::write_event!(
                PROVIDER,
                "MultitouchModeSendFailed",
                level(Error),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status),
                u64("ElapsedMs", &elapsed_ms)
            );
        }
        status
    }

    /// `IOCTL_HID_FLUSH_QUEUE` without buffers, sent synchronously to the source's handle, bounded
    /// by `SYNC_IO_TIMEOUT`. A failure is a warning: the core goes on, and the first reads return
    /// the stale reports as they did before the flush.
    fn flush_source_queue(&mut self, target: WDFIOTARGET) -> NtStatus {
        let mut options = sync_send_options(0);
        let started = time::query_performance_counter();
        // SAFETY: no buffers; the target is the source's, valid as long as the device; the core
        // flushes only after a mode switch, from the PnP, timer and work-item callbacks, which run
        // at PASSIVE_LEVEL.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetSendIoctlSynchronously,
                target,
                null_mut(),
                IOCTL_HID_FLUSH_QUEUE,
                null_mut(),
                null_mut(),
                &raw mut options,
                null_mut()
            )
        };
        let elapsed_ms = elapsed_ms_since(started);
        if NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "SourceQueueFlushed",
                level(Informational),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status),
                u64("ElapsedMs", &elapsed_ms)
            );
        } else {
            tlg::write_event!(
                PROVIDER,
                "SourceQueueFlushFailed",
                level(Warning),
                keyword(KW_DEVICE),
                win_ntstatus("Status", &status),
                u64("ElapsedMs", &elapsed_ms)
            );
        }
        status
    }

    fn fail_device(&mut self) {
        let failed_action = _WDF_DEVICE_FAILED_ACTION::WdfDeviceFailedAttemptRestart;
        tlg::write_event!(
            PROVIDER,
            "DeviceSetFailed",
            level(Error),
            keyword(KW_INPUT),
            i32("Action", &failed_action)
        );
        // SAFETY: live device; IRQL <= DISPATCH_LEVEL.
        unsafe { fail_and_restart(self.ctx.device()) };
    }
}

/// Milliseconds since the performance-counter value `since` (0 if the counter is unusable).
fn elapsed_ms_since(since: i64) -> u64 {
    let frequency = time::query_performance_frequency();
    let now = time::query_performance_counter();
    match (u64::try_from(now - since), u64::try_from(frequency)) {
        (Ok(ticks), Ok(frequency)) if frequency > 0 => ticks.saturating_mul(1000) / frequency,
        _ => 0,
    }
}
