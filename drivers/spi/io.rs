//! The framework calls of the read path and of power management (`Input.c`, `Device.c`).
//!
//! [`amtptp_core::spi::io`] decides what happens and in which order; [`Io`] makes each call it asks
//! for, and traces the ones that fail.

use core::ptr::null_mut;

use amtptp_core::io::pipeline::{
    Clock, CompletedRead, Delivery, DeliveryStep, Issued, LowerReads, ReadRefused, UpperReads,
};
use amtptp_core::io::read_tracker::ReadTicket;
use amtptp_core::spi::device::DESIRED_REPORT_TYPE_VALUE_LEN;
use amtptp_core::spi::io::{Escalation, ReadCompletion, SpiIo, lower_read_completed};
use amtptp_core::spi::session::SpiSession;
use amtptp_core::spi::wire::{
    LOWER_ATTRIBUTES_LEN, LOWER_READ_IOCTL, SET_STATE_IOCTL, SET_STATE_PACKET_LEN,
    with_set_state_packet,
};
use tracelogging as tlg;
use wdf_support::device::fail_and_restart;
use wdf_support::init::{memory_descriptor_init_buffer, sync_send_options};
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_STATE};
use wdf_support::pipeline::{
    self, LockedQueue, LowerReadCompletion, LowerReadOwner, MemoryHandle, RequestHandle,
};
use wdf_support::requests::Requests;
use wdf_support::time;
use wdk_sys::{NTSTATUS, ULONG, call_unsafe_wdf_function_binding};

use crate::device::{DeviceContext, LOWER_READS, SpiPipeline, identify};
use crate::{PROVIDER, keyword};

/// The device's framework calls, for one callback.
pub(crate) struct Io<'a> {
    ctx: &'a DeviceContext,
    /// The calls on a request from HIDCLASS that the dispatcher answers ([`crate::hid`]).
    pub(crate) requests: Requests,
}

impl<'a> Io<'a> {
    /// The calls for the device `ctx` belongs to.
    ///
    /// # Safety
    /// `ctx` is the context of a live device set up by `create_device`, and the value is used inside
    /// one callback of that device (or of an object parented to it), at IRQL <= `DISPATCH_LEVEL`.
    /// The requests the core passes to [`Io::requests`] are the one its dispatcher was given, which
    /// the driver owns until the core completes it ([`Requests::new`]).
    pub(crate) const unsafe fn new(ctx: &'a DeviceContext) -> Self {
        Self {
            ctx,
            // SAFETY: caller contract.
            requests: unsafe { Requests::new() },
        }
    }
}

impl Clock for Io<'_> {
    fn query_performance_counter(&mut self) -> i64 {
        time::query_performance_counter()
    }

    fn query_performance_frequency(&mut self) -> i64 {
        time::query_performance_frequency()
    }
}

impl UpperReads for Io<'_> {
    type Upper = RequestHandle;
    type Locked = LockedQueue;

    fn park_read(&mut self, upper: RequestHandle) -> NTSTATUS {
        // SAFETY: the dispatcher handed over a request it owns; `hid_queue` is the device's manual
        // queue (`new`).
        let status = unsafe { pipeline::park_read(self.ctx.hid_queue.get(), upper) };
        if !NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "ForwardToHidQueueFailed",
                level(Error),
                keyword(keyword::DRIVER),
                win_ntstatus("Status", &status)
            );
        }
        status
    }

    fn complete_upper(&mut self, upper: RequestHandle, status: NTSTATUS) {
        // SAFETY: the core completes an upper read it owns (refused by the queue, or taken from it)
        // exactly once, and never while it holds the pipeline lock.
        unsafe { pipeline::complete_upper(upper, status) };
    }

    fn with_delivery<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut LockedQueue, &mut Delivery<RequestHandle>) -> T,
    {
        self.with_pipeline(|locked, state| f(locked, &mut state.delivery))
    }
}

/// Traces a lower read that could not be issued.
fn trace_issue_failure(step: &[u8], status: NTSTATUS) {
    tlg::write_event!(
        PROVIDER,
        "LowerReadIssueFailed",
        level(Warning),
        keyword(keyword::DEVICE),
        str8("Step", step),
        win_ntstatus("Status", &status)
    );
}

impl LowerReads for Io<'_> {
    type Target = ();
    type Read = RequestHandle;
    type Memory = MemoryHandle;
    type LockedReads = LockedQueue;
    type Session = SpiSession;

    fn create_read(&mut self, (): ()) -> Result<RequestHandle, NTSTATUS> {
        // SAFETY: a live device and its local I/O target (`new`).
        let created = unsafe {
            LOWER_READS.create(self.ctx.device.get(), self.ctx.spi_trackpad_io_target.get())
        };
        if let Err(status) = created {
            trace_issue_failure(b"WdfRequestCreate", status);
        }
        created
    }

    fn create_read_memory(&mut self, _read: RequestHandle) -> Result<MemoryHandle, NTSTATUS> {
        // SAFETY: the lookaside list was created in `AddDevice` and lives as long as the device.
        let created =
            unsafe { pipeline::lookaside_memory(self.ctx.hid_read_buffer_lookaside.get()) };
        match created {
            // A lookaside buffer keeps the bytes of its last use.
            // SAFETY: just created, so nothing else uses its buffer.
            Ok(memory) => unsafe { pipeline::memory_buffer(memory) }.fill(0),
            Err(status) => trace_issue_failure(b"WdfMemoryCreateFromLookaside", status),
        }
        created
    }

    fn format_read(&mut self, (): (), read: RequestHandle, memory: MemoryHandle) -> NTSTATUS {
        // SAFETY: the device's local target, a request created for it and its output memory; no
        // input, no offsets.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetFormatRequestForInternalIoctl,
                self.ctx.spi_trackpad_io_target.get(),
                read.get(),
                LOWER_READ_IOCTL,
                null_mut(),
                null_mut(),
                memory.get(),
                null_mut()
            )
        };
        if !NT_SUCCESS(status) {
            trace_issue_failure(b"WdfIoTargetFormatRequestForInternalIoctl", status);
        }
        status
    }

    fn set_read_completion(&mut self, read: RequestHandle, memory: MemoryHandle) {
        // SAFETY: `read` was created by `create_read` as a child of this context's device and is
        // not sent yet; `memory` is the memory it was formatted with.
        unsafe { LOWER_READS.set_completion(read, self.ctx, memory) };
    }

    fn send_read(&mut self, (): (), read: RequestHandle, ticket: ReadTicket) -> bool {
        // SAFETY: formatted for the local target and armed above; the core sends outside the
        // pipeline lock.
        let sent = unsafe { LOWER_READS.send(read, self.ctx.spi_trackpad_io_target.get(), ticket) };
        if !sent {
            tlg::write_event!(
                PROVIDER,
                "LowerReadSendFailed",
                level(Warning),
                keyword(keyword::DEVICE)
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
        // SAFETY: a request this driver created, never sent or already completed.
        unsafe { pipeline::delete(read) };
    }

    fn delete_read_memory(&mut self, memory: MemoryHandle) {
        // SAFETY: the memory of a request that is not pending.
        unsafe { pipeline::delete(memory) };
    }

    fn with_pipeline<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut LockedQueue, &mut SpiPipeline) -> T,
    {
        // SAFETY: the lock was created in `create_device`, the core never nests it, and
        // `hid_queue` is the device's manual queue (`new`).
        unsafe { pipeline::with_locked_queue(&self.ctx.pipeline, self.ctx.hid_queue.get(), f) }
    }
}

/// `SET_STATE_PACKET_LEN` (255) as the `ULONG` length of a memory descriptor.
const SET_STATE_PACKET_DESCRIPTOR_LEN: ULONG = {
    assert!(SET_STATE_PACKET_LEN <= ULONG::MAX as usize);
    SET_STATE_PACKET_LEN as ULONG
};

impl SpiIo for Io<'_> {
    fn start_recovery_timer(&mut self, due_time: i64) {
        // SAFETY: created in `AddDevice`, lives as long as the device. Whether it was already
        // queued is ignored, as in C.
        let _was_pending = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStart,
                self.ctx.power_on_recovery_timer.get(),
                due_time
            )
        };
    }

    fn stop_recovery_timer(&mut self) -> bool {
        // SAFETY: as above; `Wait = FALSE` is allowed at IRQL <= DISPATCH_LEVEL.
        let was_queued = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStop,
                self.ctx.power_on_recovery_timer.get(),
                0
            )
        };
        was_queued != 0
    }

    fn start_read_retry_timer(&mut self, due_time: i64) {
        // SAFETY: created in `AddDevice`, lives as long as the device.
        let _was_pending = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStart,
                self.ctx.read_retry_timer.get(),
                due_time
            )
        };
    }

    fn stop_read_retry_timer(&mut self) -> bool {
        // SAFETY: as above; `Wait = FALSE` is allowed at IRQL <= DISPATCH_LEVEL.
        let was_queued = unsafe {
            call_unsafe_wdf_function_binding!(WdfTimerStop, self.ctx.read_retry_timer.get(), 0)
        };
        was_queued != 0
    }

    /// `AmtPtpSpiSetState` (Device.c:457-539): Apple's multitouch mode switch.
    ///
    /// HID `SET_FEATURE` report 2 (`02 01` to enable) as a synchronous internal
    /// `IOCTL_HID_SET_FEATURE` with the 255-byte `HID_XFER_PACKET` buffer as **input** and no output.
    /// The buffer holds a pointer to its own byte 16, so it is filled in place and stays at that
    /// stack address until the send has returned. Not in C: the send is bounded by
    /// `SYNC_IO_TIMEOUT`, for a lower driver that never completes it.
    fn set_state(&mut self, enabled: bool) -> NTSTATUS {
        let status = with_set_state_packet(enabled, |packet| {
            let mut input = memory_descriptor_init_buffer(
                packet.as_ptr().cast_mut().cast(),
                SET_STATE_PACKET_DESCRIPTOR_LEN,
            );
            let mut options = sync_send_options(0);
            // SAFETY: the core sends the mode switch only from the PnP, power and timer callbacks,
            // which run at PASSIVE_LEVEL; the local target is live; `input` describes `packet`,
            // which is neither moved nor dropped before this synchronous call returns (on a
            // timeout the framework waits for the cancelled request); request, output and
            // bytes-returned NULL, as in C.
            unsafe {
                call_unsafe_wdf_function_binding!(
                    WdfIoTargetSendInternalIoctlSynchronously,
                    self.ctx.spi_trackpad_io_target.get(),
                    null_mut(),
                    SET_STATE_IOCTL,
                    &raw mut input,
                    null_mut(),
                    &raw mut options,
                    null_mut()
                )
            }
        })
        .unwrap_or(STATUS_INVALID_DEVICE_STATE);
        if NT_SUCCESS(status) {
            tlg::write_event!(
                PROVIDER,
                "SetState",
                level(Informational),
                keyword(keyword::DRIVER),
                bool8("Enabled", &enabled)
            );
        } else {
            tlg::write_event!(
                PROVIDER,
                "SetStateFailed",
                level(Error),
                keyword(keyword::DRIVER),
                bool8("Enabled", &enabled),
                win_ntstatus("Status", &status)
            );
        }
        status
    }

    fn fail_device(&mut self, reason: Escalation) {
        match reason {
            Escalation::ReadReplenish => {
                tlg::write_event!(
                    PROVIDER,
                    "ReadReplenishEscalated",
                    level(Error),
                    keyword(keyword::DRIVER)
                );
            }
            Escalation::ModeRecovery => {
                tlg::write_event!(
                    PROVIDER,
                    "ModeRecoveryEscalated",
                    level(Error),
                    keyword(keyword::DRIVER)
                );
            }
        }
        // SAFETY: a live device (`new`); IRQL <= DISPATCH_LEVEL.
        unsafe { fail_and_restart(self.ctx.device.get()) };
    }

    fn query_lower_attributes(&mut self, attributes: &mut [u8; LOWER_ATTRIBUTES_LEN]) -> NTSTATUS {
        // SAFETY: a live device (`new`); the core sends it from PrepareHardware only, at
        // PASSIVE_LEVEL.
        unsafe { identify::query_lower_attributes(self.ctx, attributes) }
    }

    fn query_desired_report_type(
        &mut self,
        value: &mut [u8; DESIRED_REPORT_TYPE_VALUE_LEN],
    ) -> Option<NTSTATUS> {
        // SAFETY: a live device (`new`); the core reads it from PrepareHardware only, at
        // PASSIVE_LEVEL.
        unsafe { identify::query_desired_report_type(self.ctx.device.get(), value) }
    }

    fn forward_to_lower(&mut self, request: RequestHandle) {
        // SAFETY: the dispatcher hands over the request it was presented.
        unsafe { crate::hid::forward_string(self.ctx, request) };
    }
}

/// Traces what [`amtptp_core::spi::io::read_report`] did when its lower read was not registered.
pub(crate) fn trace_read_report(issued: Issued<ReadRefused>) {
    if let Issued::Refused(refused) = issued {
        tlg::write_event!(
            PROVIDER,
            "LowerReadNotClaimed",
            level(Verbose),
            keyword(keyword::DEVICE),
            bool8(
                "TooManyInFlight",
                &(refused == ReadRefused::TooManyInFlight)
            ),
            bool8("NotOwed", &(refused == ReadRefused::NotOwed))
        );
    }
}

impl LowerReadOwner for DeviceContext {
    /// `AmtPtpRequestCompletionRoutine` (Input.c:157-321), at IRQL <= `DISPATCH_LEVEL`.
    fn lower_read_completed(&self, completed: LowerReadCompletion<'_>) {
        let information = completed.information;
        let trackpad = self.config.trackpad_info();
        // SAFETY: the completion routine of a lower read, a child of this context's device, at
        // IRQL <= DISPATCH_LEVEL.
        let mut io = unsafe { Io::new(self) };
        let completion = lower_read_completed(
            &mut io,
            &self.runtime,
            &trackpad,
            CompletedRead {
                read: completed.read,
                memory: completed.memory,
                ticket: completed.ticket,
                status: completed.status,
                information,
                packet: completed.buffer,
            },
        );
        trace_completion(completion, information);
    }
}

/// Traces every outcome of a lower read other than a delivered report.
fn trace_completion(completion: ReadCompletion, information: usize) {
    match completion {
        ReadCompletion::Stale => {
            tlg::write_event!(
                PROVIDER,
                "StaleLowerReadDropped",
                level(Verbose),
                keyword(keyword::HID_INPUT)
            );
        }
        ReadCompletion::LowerFailed(status) => {
            tlg::write_event!(
                PROVIDER,
                "LowerReadCompletedWithError",
                level(Warning),
                keyword(keyword::HID_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        ReadCompletion::Dropped(status) => {
            tlg::write_event!(
                PROVIDER,
                "LowerReadDropped",
                level(Verbose),
                keyword(keyword::HID_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        ReadCompletion::Delivered(Some((DeliveryStep::Report, status))) => {
            tlg::write_event!(
                PROVIDER,
                "LowerReadTooShort",
                level(Warning),
                keyword(keyword::HID_INPUT),
                // Lossless: `usize` is 64 bits wide on the supported targets.
                u64("Information", &(information as u64)),
                win_ntstatus("Status", &status)
            );
        }
        ReadCompletion::Delivered(Some((step, status))) => {
            let step: &[u8] = if step == DeliveryStep::OutputMemory {
                b"WdfRequestRetrieveOutputMemory"
            } else {
                b"WdfMemoryCopyFromBuffer"
            };
            tlg::write_event!(
                PROVIDER,
                "ReportCopyFailed",
                level(Error),
                keyword(keyword::HID_INPUT),
                str8("Step", step),
                win_ntstatus("Status", &status)
            );
        }
        ReadCompletion::Delivered(None) => {}
    }
}
