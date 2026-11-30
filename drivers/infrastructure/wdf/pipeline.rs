//! The framework calls of the read pipeline (`amtptp_core::hid::pipeline`).
//!
//! The pipeline's traits name one framework call per method. This module makes those calls, so a
//! driver's implementation of the traits only says which of its handles each call uses:
//! - [`LockedQueue`]: every call that is allowed while the pipeline lock is held
//!   ([`with_locked_queue`] takes the lock);
//! - [`LowerReadType`]: the context, the completion routine and the send of a driver-created lower
//!   read, which calls [`LowerReadOwner::lower_read_completed`] when it completes;
//! - functions for the calls on parked upper reads and for the objects of a lower read.

use core::ptr::{null, null_mut};
use core::slice;

use amtptp_core::hid::pipeline::{Clock, LockedIo, LockedReads};
use amtptp_core::hid::read_tracker::ReadTicket;
use wdk_sys::{
    NTSTATUS, PWDF_REQUEST_COMPLETION_PARAMS, ULONG, ULONG_PTR, WDFCONTEXT, WDFDEVICE, WDFIOTARGET,
    WDFLOOKASIDE, WDFMEMORY, WDFMEMORY__, WDFQUEUE, WDFQUEUE__, WDFREQUEST, WDFREQUEST__,
    call_unsafe_wdf_function_binding,
};

use crate::context::ContextTypeInfo;
use crate::handle::{ContextPtr, WdfHandle};
use crate::hid;
use crate::init::object_attributes_init_context_type;
use crate::ntstatus::{NT_SUCCESS, STATUS_INVALID_DEVICE_STATE, STATUS_UNSUCCESSFUL};
use crate::request::Request;
use crate::sync::SpinLocked;
use crate::time;

/// A `WDFREQUEST` as the pipeline stores it: a lower read, or a parked upper read. An upper read
/// becomes a [`Request`], whose drop completes it, only in [`complete_upper`], which runs outside the
/// lock.
pub type RequestHandle = WdfHandle<WDFREQUEST__>;
/// A `WDFMEMORY` as the pipeline stores it.
pub type MemoryHandle = WdfHandle<WDFMEMORY__>;

const _: () = assert!(size_of::<ULONG_PTR>() == size_of::<usize>());

/// The framework calls a driver may make while it holds its pipeline lock: they work on its manual
/// queue of parked upper reads and on requests the driver owns.
#[derive(Debug)]
pub struct LockedQueue {
    queue: WdfHandle<WDFQUEUE__>,
}

impl LockedQueue {
    /// The calls for `queue`.
    ///
    /// # Safety
    /// `queue` is a live manual `WDFQUEUE` for as long as the value is used, and the value is used
    /// at IRQL <= `DISPATCH_LEVEL`.
    #[must_use]
    pub const unsafe fn new(queue: WDFQUEUE) -> Self {
        Self {
            queue: WdfHandle::new(queue),
        }
    }
}

impl Clock for LockedQueue {
    fn query_performance_counter(&mut self) -> i64 {
        time::query_performance_counter()
    }

    fn query_performance_frequency(&mut self) -> i64 {
        time::query_performance_frequency()
    }
}

impl LockedIo for LockedQueue {
    type Upper = RequestHandle;
    type Output = MemoryHandle;

    fn retrieve_parked_read(&mut self) -> Result<RequestHandle, NTSTATUS> {
        let mut request: WDFREQUEST = null_mut();
        // SAFETY: a live manual queue at IRQL <= DISPATCH_LEVEL (`new`); `request` is writable. A
        // manual queue runs no callback of the driver from this call.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoQueueRetrieveNextRequest,
                self.queue.get(),
                &raw mut request
            )
        };
        if !NT_SUCCESS(status) {
            Err(status)
        } else if request.is_null() {
            // Unreachable: success always returns a request.
            Err(STATUS_UNSUCCESSFUL)
        } else {
            Ok(WdfHandle::new(request))
        }
    }

    fn retrieve_output_memory(&mut self, upper: RequestHandle) -> Result<MemoryHandle, NTSTATUS> {
        // SAFETY: `upper` came from `retrieve_parked_read`, so the driver owns it, and it is not
        // completed while the lock is held.
        let memory = unsafe { hid::retrieve_output_memory(upper.get()) }?;
        if memory.is_null() {
            // Unreachable: success always returns a memory object.
            return Err(STATUS_INVALID_DEVICE_STATE);
        }
        Ok(WdfHandle::new(memory))
    }

    fn copy_to_memory(&mut self, memory: MemoryHandle, report: &[u8]) -> NTSTATUS {
        // SAFETY: the output memory of a request that is still pending (see above): HIDCLASS's
        // non-paged buffer, which a report built by the driver cannot overlap.
        unsafe { hid::copy_to_output_memory(memory.get(), report) }
    }

    fn set_information(&mut self, upper: RequestHandle, information: usize) {
        // SAFETY: a request the driver owns and has not completed.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestSetInformation,
                upper.get(),
                // Lossless: both are 64 bits wide (checked above).
                information as ULONG_PTR
            );
        }
    }
}

impl LockedReads for LockedQueue {
    type Read = RequestHandle;

    fn reference_read(&mut self, read: RequestHandle) {
        // SAFETY: the pipeline references a read only while the lock is held and the read is still
        // registered, so its completion routine has not deleted it; NULL tag, as `WdfObjectReference`.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfObjectReferenceActual,
                read.get().cast(),
                null_mut(),
                0,
                null()
            );
        }
    }

    fn parked_read_count(&mut self) -> usize {
        // SAFETY: a live manual queue at IRQL <= DISPATCH_LEVEL (`new`); the call runs no callback
        // of the driver.
        unsafe { parked_read_count(self.queue.get()) }
    }
}

/// Runs `f` with `lock` held, with the calls that are allowed meanwhile.
///
/// # Safety
/// `lock` was created (`SpinLocked::create`) and is not held by the caller; `queue` is the live
/// manual queue of the same device; IRQL <= `DISPATCH_LEVEL`.
pub unsafe fn with_locked_queue<S, T, F>(lock: &SpinLocked<S>, queue: WDFQUEUE, f: F) -> T
where
    F: FnOnce(&mut LockedQueue, &mut S) -> T,
{
    // SAFETY: caller contract.
    let mut locked = unsafe { LockedQueue::new(queue) };
    // SAFETY: caller contract; `LockedQueue` offers no call that sends, cancels or completes a
    // request, so `f` cannot run a callback of the driver.
    unsafe { lock.with(|state| f(&mut locked, state)) }
}

/// `WdfRequestForwardToIoQueue(request, queue)`: parks an upper read. On success the queue owns it.
///
/// # Safety
/// The driver owns `request`, a framework-delivered request; `queue` is a live manual queue of the
/// request's device; IRQL <= `DISPATCH_LEVEL`.
#[must_use]
pub unsafe fn park_read(queue: WDFQUEUE, request: RequestHandle) -> NTSTATUS {
    // SAFETY: caller contract.
    unsafe { call_unsafe_wdf_function_binding!(WdfRequestForwardToIoQueue, request.get(), queue) }
}

/// `WdfRequestComplete(request, status)`, with the information set before.
///
/// # Safety
/// The driver owns `request`, a framework-delivered request, and does not use it again; the caller
/// holds no lock that the request's originator can reach by sending the next request; IRQL <=
/// `DISPATCH_LEVEL`.
pub unsafe fn complete_upper(request: RequestHandle, status: NTSTATUS) {
    // SAFETY: caller contract; the guard completes the request exactly once.
    unsafe { Request::from_raw(request.get(), status) }.complete(status);
}

/// `WdfIoQueueGetState`: the number of requests waiting in `queue`.
///
/// # Safety
/// `queue` is a live `WDFQUEUE`; IRQL <= `DISPATCH_LEVEL`.
#[must_use]
unsafe fn parked_read_count(queue: WDFQUEUE) -> usize {
    let mut queued: ULONG = 0;
    // SAFETY: caller contract; the count of driver-owned requests is optional (NULL).
    let _state = unsafe {
        call_unsafe_wdf_function_binding!(WdfIoQueueGetState, queue, &raw mut queued, null_mut())
    };
    queued as usize
}

/// `WdfMemoryCreateFromLookaside`: the memory a lower read reads into.
///
/// # Errors
/// The status of the call.
///
/// # Safety
/// `lookaside` is a live lookaside list; IRQL <= `DISPATCH_LEVEL` (a non-paged list).
pub unsafe fn lookaside_memory(lookaside: WDFLOOKASIDE) -> Result<MemoryHandle, NTSTATUS> {
    let mut memory: WDFMEMORY = null_mut();
    // SAFETY: caller contract; `memory` is writable.
    let status = unsafe {
        call_unsafe_wdf_function_binding!(WdfMemoryCreateFromLookaside, lookaside, &raw mut memory)
    };
    if NT_SUCCESS(status) {
        Ok(WdfHandle::new(memory))
    } else {
        Err(status)
    }
}

/// `WdfMemoryGetBuffer`: the whole buffer of `memory` (empty if it has none).
///
/// # Safety
/// `memory` is a live `WDFMEMORY` that outlives `'a`, and nothing else reads or writes its buffer
/// during `'a` (the request that reads into it is not pending).
#[must_use]
pub unsafe fn memory_buffer<'a>(memory: MemoryHandle) -> &'a mut [u8] {
    let mut size: usize = 0;
    // SAFETY: a live memory object (caller contract); `size` is writable.
    let buffer = unsafe {
        call_unsafe_wdf_function_binding!(WdfMemoryGetBuffer, memory.get(), &raw mut size)
    };
    if buffer.is_null() {
        return &mut [];
    }
    // SAFETY: the framework's buffer of `size` bytes, exclusively the caller's for `'a`.
    unsafe { slice::from_raw_parts_mut(buffer.cast::<u8>(), size) }
}

/// `WdfObjectDelete`.
///
/// # Safety
/// `object` is a live framework object the driver created and may delete: a lower read that is not
/// pending, or its memory. It is not used afterwards.
pub unsafe fn delete<T>(object: WdfHandle<T>) {
    // SAFETY: caller contract.
    unsafe { call_unsafe_wdf_function_binding!(WdfObjectDelete, object.get().cast()) };
}

/// `WdfRequestCancelSentRequest` on a lower read that was referenced under the pipeline lock, then
/// drops that reference.
///
/// # Safety
/// `read` was referenced by [`LockedReads::reference_read`] and sent; the pipeline lock is not held;
/// IRQL <= `DISPATCH_LEVEL`.
pub unsafe fn cancel_read(read: RequestHandle) {
    // SAFETY: caller contract: the reference keeps the handle valid even if the read completed and
    // its completion routine deleted it meanwhile; the cancel may run that routine, so no lock it
    // takes is held.
    unsafe {
        let _cancelled = call_unsafe_wdf_function_binding!(WdfRequestCancelSentRequest, read.get());
        call_unsafe_wdf_function_binding!(
            WdfObjectDereferenceActual,
            read.get().cast(),
            null_mut(),
            0,
            null()
        );
    }
}

/// The device whose lower reads complete into [`LowerReadOwner::lower_read_completed`]: the type of
/// its device context.
pub trait LowerReadOwner: Sync + Sized + 'static {
    /// The completion routine of a lower read, at IRQL <= `DISPATCH_LEVEL`. It deletes the read and
    /// then its memory.
    fn lower_read_completed(&self, completed: LowerReadCompletion<'_>);
}

/// What the completion routine of a lower read hands to its owner.
#[derive(Debug)]
pub struct LowerReadCompletion<'a> {
    /// The read: completed, not deleted.
    pub read: RequestHandle,
    /// Its memory.
    pub memory: MemoryHandle,
    /// The ticket it was sent with.
    pub ticket: ReadTicket,
    /// `WdfRequestGetStatus`.
    pub status: NTSTATUS,
    /// `WdfRequestGetInformation`.
    pub information: usize,
    /// The whole buffer of `memory`.
    pub buffer: &'a mut [u8],
}

/// The context of a lower read. Declare its WDF type with `declare_context_type!` on an alias of
/// `LowerReadContext<DeviceContext>`.
#[derive(Debug)]
pub struct LowerReadContext<D> {
    owner: ContextPtr<D>,
    memory: MemoryHandle,
    /// `None` until the read is registered; written right before the send.
    ticket: Option<ReadTicket>,
}

/// The WDF context type of a device's lower reads: what creates, arms and sends them.
pub struct LowerReadType<D: 'static> {
    info: &'static ContextTypeInfo,
    context: unsafe fn(WDFREQUEST) -> *mut LowerReadContext<D>,
}

impl<D: LowerReadOwner> LowerReadType<D> {
    /// Binds the two items `declare_context_type!` generates.
    ///
    /// # Safety
    /// `info` and `context` are the static and the getter of one `declare_context_type!` for
    /// `LowerReadContext<D>`.
    #[must_use]
    pub const unsafe fn new(
        info: &'static ContextTypeInfo,
        context: unsafe fn(WDFREQUEST) -> *mut LowerReadContext<D>,
    ) -> Self {
        Self { info, context }
    }

    /// `WdfRequestCreate` of a lower read for `target`, with `device` as parent.
    ///
    /// # Errors
    /// The status of the call.
    ///
    /// # Safety
    /// `device` is a live device; `target` is one of its I/O targets, valid until the device is
    /// deleted; IRQL <= `DISPATCH_LEVEL`.
    pub unsafe fn create(
        &self,
        device: WDFDEVICE,
        target: WDFIOTARGET,
    ) -> Result<RequestHandle, NTSTATUS> {
        let mut attributes = object_attributes_init_context_type(self.info);
        attributes.ParentObject = device.cast();
        let mut request: WDFREQUEST = null_mut();
        // SAFETY: initialized attributes; live device and target (caller contract); `request` is
        // writable.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfRequestCreate,
                &raw mut attributes,
                target,
                &raw mut request
            )
        };
        if !NT_SUCCESS(status) {
            return Err(status);
        }
        // SAFETY: `request` was just created with this context type.
        if unsafe { (self.context)(request) }.is_null() {
            // Unreachable: the request was created with this context type.
            // SAFETY: created above and never sent.
            unsafe { delete(WdfHandle::new(request)) };
            return Err(STATUS_INVALID_DEVICE_STATE);
        }
        Ok(WdfHandle::new(request))
    }

    /// Initializes the read's context and `WdfRequestSetCompletionRoutine`: the read will complete
    /// into `owner`.
    ///
    /// # Safety
    /// `read` came from [`Self::create`] and has not been sent; `memory` is the memory it was
    /// formatted with; `owner` is the context of the device `read` is a child of, so it outlives
    /// the read.
    pub unsafe fn set_completion(&self, read: RequestHandle, owner: &D, memory: MemoryHandle) {
        // SAFETY: the context exists (`create` checked) and nothing else reads it before the send.
        // The routine's context is the request context, which lives as long as the request.
        unsafe {
            let context = (self.context)(read.get());
            context.write(LowerReadContext {
                owner: ContextPtr::new(owner),
                memory,
                ticket: None,
            });
            call_unsafe_wdf_function_binding!(
                WdfRequestSetCompletionRoutine,
                read.get(),
                Some(lower_read_completion::<D>),
                context.cast()
            );
        }
    }

    /// Stores `ticket` in the read's context, then `WdfRequestSend`, asynchronous. On `true` the
    /// completion routine owns the read and may already have deleted it.
    ///
    /// # Safety
    /// `read` was formatted for `target` and armed with [`Self::set_completion`], and has not been
    /// sent; IRQL <= `DISPATCH_LEVEL`. The caller holds no lock the completion routine takes.
    #[must_use]
    pub unsafe fn send(
        &self,
        read: RequestHandle,
        target: WDFIOTARGET,
        ticket: ReadTicket,
    ) -> bool {
        // SAFETY: the read is not sent yet, so nothing else reads its context; NULL options send
        // it asynchronously.
        unsafe {
            (*(self.context)(read.get())).ticket = Some(ticket);
            call_unsafe_wdf_function_binding!(WdfRequestSend, read.get(), target, null_mut()) != 0
        }
    }
}

/// The completion routine of every lower read (IRQL <= `DISPATCH_LEVEL`).
///
/// Reads the owner, the memory and the ticket from the request context before anything is deleted,
/// then hands the read to its owner, which deletes the read and its memory.
unsafe extern "C" fn lower_read_completion<D: LowerReadOwner>(
    request: WDFREQUEST,
    _target: WDFIOTARGET,
    _params: PWDF_REQUEST_COMPLETION_PARAMS,
    context: WDFCONTEXT,
) {
    let read = WdfHandle::new(request);
    // SAFETY: `context` is the request's `LowerReadContext<D>`, written by `set_completion` before
    // the send and alive until the request is deleted.
    let Some(&LowerReadContext {
        owner,
        memory,
        ticket,
    }) = (unsafe { context.cast::<LowerReadContext<D>>().cast_const().as_ref() })
    else {
        // Unreachable: the routine is always registered with the request's context.
        // SAFETY: a completed request the driver created.
        unsafe { delete(read) };
        return;
    };
    // SAFETY: the read is a child of the device whose context `owner` points at, so the device
    // and its context outlive this completion.
    let (Some(owner), Some(ticket)) = (unsafe { owner.get().as_ref() }, ticket) else {
        // Unreachable: both are written before the send.
        // SAFETY: a completed request the driver created and its memory, in that order.
        unsafe {
            delete(read);
            delete(memory);
        }
        return;
    };
    // SAFETY: the completed request is the driver's until it deletes it.
    let status = unsafe { call_unsafe_wdf_function_binding!(WdfRequestGetStatus, request) };
    // SAFETY: as above.
    let information =
        unsafe { call_unsafe_wdf_function_binding!(WdfRequestGetInformation, request) };
    owner.lower_read_completed(LowerReadCompletion {
        read,
        memory,
        ticket,
        status,
        // Lossless: both are 64 bits wide (checked above).
        information: information as usize,
        // SAFETY: the read has completed, so only this routine uses its memory until the owner
        // deletes it.
        buffer: unsafe { memory_buffer(memory) },
    });
}
