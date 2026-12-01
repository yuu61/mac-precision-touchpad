//! The data source: the trackpad's vendor collection (`Col03`), opened as a remote I/O target (not
//! in C).
//!
//! `AmtPtpBthFilter`, below `HidBth`, declares the multitouch report `0x31` and the mode-switch
//! feature `0xF1` in a vendor collection that HIDCLASS exposes as `Col03`, a sibling of this filter's
//! `Col01`. This module finds that collection and opens it like any HID client; the core then reads
//! the padded reports from it, sends the mode switch to it and answers `IOCTL_HID_GET_STRING` with
//! its strings. Nothing here reads undocumented structures (C patched HIDCLASS's dispatch table).
//!
//! - [`start`] (`EvtDeviceSelfManagedIoInit`, `PASSIVE_LEVEL`): creates the work item and the retry
//!   timer and registers for `GUID_DEVINTERFACE_HID` arrivals, existing interfaces included.
//! - The notification only queues the symbolic link of a matching collection ([`SourceLinks`]) and
//!   queues the work item: opening a device from a PnP notification callback can deadlock the PnP
//!   manager.
//! - The work item ([`open_source`]) opens the queued links in order (read/write, shared) until one
//!   belongs to the same trackpad (same parent device node), reads its strings, publishes the target
//!   and calls the core's [`source_opened`]. A link that fails to open is tried again by the retry
//!   timer (audit R6).
//! - Query-remove closes the target (the core's [`source_closed`] first), so the Bluetooth device can
//!   be disabled or updated; a cancelled removal reopens it and leaves the mode switch to the
//!   recovery work item ([`source_reopened`]: the callback must not wait for a request to the
//!   target), or retries the link if the reopening fails; a completed removal closes it.
//! - [`stop`] (`EvtDeviceSelfManagedIoCleanup`): stops the search, closes the target and waits for
//!   the recovery timer and work item.
//!
//! The target object is created once, in [`start`], and the driver never deletes it: every opening
//! (a new arrival) reopens the same object by name, and the framework deletes it with the device. The
//! recovery timer and work item read the published target without a lock and send to it
//! synchronously; one that read it just before a query-remove or a removal sends to a closed target,
//! which fails the request, instead of to a deleted one, which would bugcheck.

mod identify;

use core::ffi::c_void;
use core::ptr::null_mut;

use amtptp_usb_bt::bluetooth::bth;
use amtptp_usb_bt::bluetooth::io::source::{
    Link, OpenOutcome, SourceLinks, SourceOpener, open_source,
};
use amtptp_usb_bt::bluetooth::io::{source_closed, source_opened, source_reopened};

use identify::{read_strings, same_trackpad};
use tracelogging as tlg;
use wdf_support::init::{
    object_attributes_init, timer_config_init, wdf_size, workitem_config_init,
};
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_SUCCESS};
use wdk_sys::ntddk::{IoRegisterPlugPlayNotification, IoUnregisterPlugPlayNotificationEx};
use wdk_sys::{
    _IO_NOTIFICATION_EVENT_CATEGORY, _WDF_IO_TARGET_OPEN_TYPE,
    DEVICE_INTERFACE_CHANGE_NOTIFICATION, FILE_ATTRIBUTE_NORMAL, FILE_OPEN, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE, GUID, NTSTATUS,
    PNPNOTIFY_DEVICE_INTERFACE_INCLUDE_EXISTING_INTERFACES, PVOID, UNICODE_STRING,
    WDF_IO_TARGET_OPEN_PARAMS, WDFDEVICE, WDFIOTARGET, WDFTIMER, WDFWORKITEM,
    call_unsafe_wdf_function_binding,
};

use crate::context::{DeviceContext, SourceState, device_context};
use crate::io::Filter;
use crate::{KW_DEVICE, PROVIDER};

/// `GUID_DEVINTERFACE_HID` {4D1E55B2-F16F-11CF-88CB-001111000030} (hidclass.h; defined here because
/// wdk-sys only declares it as an external symbol).
static GUID_DEVINTERFACE_HID: GUID = GUID {
    Data1: 0x4D1E_55B2,
    Data2: 0xF16F,
    Data3: 0x11CF,
    Data4: [0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30],
};

/// `GUID_DEVICE_INTERFACE_ARRIVAL` {CB3A4004-46F0-11D0-B08F-00609713053F} (wdmguid.h).
const GUID_DEVICE_INTERFACE_ARRIVAL: GUID = GUID {
    Data1: 0xCB3A_4004,
    Data2: 0x46F0,
    Data3: 0x11D0,
    Data4: [0xB0, 0x8F, 0x00, 0x60, 0x97, 0x13, 0x05, 0x3F],
};

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.Data1 == b.Data1 && a.Data2 == b.Data2 && a.Data3 == b.Data3 && a.Data4 == b.Data4
}

fn trace_failure(step: &str, status: NTSTATUS) {
    tlg::write_event!(
        PROVIDER,
        "SourceFailed",
        level(Error),
        keyword(KW_DEVICE),
        str8("Step", step),
        win_ntstatus("Status", &status)
    );
}

/// Creates the source's target object, work item and retry timer and registers for HID interface
/// arrivals.
///
/// # Safety
/// `PASSIVE_LEVEL` (`EvtDeviceSelfManagedIoInit`); `device` is this driver's live device and `ctx`
/// its context.
pub(crate) unsafe fn start(device: WDFDEVICE, ctx: &DeviceContext) -> NTSTATUS {
    if ctx.source_target().is_null() {
        let mut attributes = object_attributes_init();
        attributes.ParentObject = device.cast();
        let mut target: WDFIOTARGET = null_mut();
        // SAFETY: our live device; initialized attributes (parent = device); valid out pointer.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetCreate,
                device,
                &raw mut attributes,
                &raw mut target
            )
        };
        if !NT_SUCCESS(status) {
            trace_failure("WdfIoTargetCreate", status);
            return status;
        }
        ctx.set_source_target(target);
    }
    if ctx.source_work_item().is_null() {
        let mut config = workitem_config_init(Some(evt_open_source));
        config.AutomaticSerialization = 0;
        let mut attributes = object_attributes_init();
        attributes.ParentObject = device.cast();
        let mut work_item: WDFWORKITEM = null_mut();
        // SAFETY: initialized config and attributes (parent = the live device); valid out pointer.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfWorkItemCreate,
                &raw mut config,
                &raw mut attributes,
                &raw mut work_item
            )
        };
        if !NT_SUCCESS(status) {
            trace_failure("WdfWorkItemCreate", status);
            return status;
        }
        ctx.set_source_work_item(work_item);
    }
    if ctx.source_retry_timer().is_null() {
        // A one-shot timer at DISPATCH_LEVEL: its callback only queues the work item.
        let mut config = timer_config_init(Some(evt_source_retry));
        config.AutomaticSerialization = 0;
        let mut attributes = object_attributes_init();
        attributes.ParentObject = device.cast();
        let mut timer: WDFTIMER = null_mut();
        // SAFETY: initialized config and attributes (one-shot, parent = the live device); valid out
        // pointer.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerCreate,
                &raw mut config,
                &raw mut attributes,
                &raw mut timer
            )
        };
        if !NT_SUCCESS(status) {
            trace_failure("WdfTimerCreate(source)", status);
            return status;
        }
        ctx.set_source_retry_timer(timer);
    }
    if !ctx.notification_entry().is_null() {
        return STATUS_SUCCESS;
    }
    let mut entry: PVOID = null_mut();
    let device_object = ctx.wdm_device_object();
    if device_object.is_null() {
        return wdf_support::ntstatus::STATUS_INVALID_DEVICE_STATE;
    }
    // SAFETY: PASSIVE_LEVEL; our driver object (from our own WDM device object, stored in
    // AddDevice); the callback's context is the device, which outlives the registration (`stop`
    // unregisters it in EvtDeviceSelfManagedIoCleanup and waits for running callbacks).
    let status = unsafe {
        let driver_object = (*device_object).DriverObject;
        IoRegisterPlugPlayNotification(
            _IO_NOTIFICATION_EVENT_CATEGORY::EventCategoryDeviceInterfaceChange,
            PNPNOTIFY_DEVICE_INTERFACE_INCLUDE_EXISTING_INTERFACES,
            (&raw const GUID_DEVINTERFACE_HID)
                .cast_mut()
                .cast::<c_void>(),
            driver_object,
            Some(on_interface_change),
            device.cast::<c_void>(),
            &raw mut entry,
        )
    };
    if !NT_SUCCESS(status) {
        trace_failure("IoRegisterPlugPlayNotification", status);
        return status;
    }
    ctx.set_notification_entry(entry);
    STATUS_SUCCESS
}

/// Stops the search (no link is queued or retried any more), unregisters, waits for the retry timer
/// and flushes the work item, closes the source and waits for the recovery timer and work item.
///
/// The waits are not for the target's sake (it is closed, not deleted), but for the device's
/// deletion that follows: it deletes the target, the timers and the work items, its children, in no
/// documented order, and a timer or work item callback still running then could send to a deleted
/// target. Closing first cancels a mode switch in flight, so the waits are short. Nothing re-arms
/// either: the links are stopped, the source is closed and the device is out of D0 and not
/// configured.
///
/// # Safety
/// `PASSIVE_LEVEL` (`EvtDeviceSelfManagedIoCleanup`); `ctx` is the live device's context.
pub(crate) unsafe fn stop(ctx: &DeviceContext) {
    // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
    unsafe { ctx.links.with(SourceLinks::stop) };
    let entry = ctx.notification_entry();
    if !entry.is_null() {
        ctx.set_notification_entry(null_mut());
        // SAFETY: PASSIVE_LEVEL; the entry returned by IoRegisterPlugPlayNotification. The Ex form
        // waits for callbacks in progress, after which none uses the device.
        let _status = unsafe { IoUnregisterPlugPlayNotificationEx(entry) };
    }
    let retry = ctx.source_retry_timer();
    if !retry.is_null() {
        // SAFETY: our live timer (parent: the device); Wait = TRUE at PASSIVE_LEVEL, outside its
        // callback. A callback that runs finds the links stopped and queues nothing.
        let _was_queued = unsafe { call_unsafe_wdf_function_binding!(WdfTimerStop, retry, 1) };
    }
    let work_item = ctx.source_work_item();
    if !work_item.is_null() {
        // SAFETY: our live work item (parent: the device); PASSIVE_LEVEL, not called from it.
        unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemFlush, work_item) };
    }
    let target = ctx.take_hid_io_target();
    if !target.is_null() {
        let _cancelled = source_closed(&mut Filter::new(ctx), &ctx.state);
        // SAFETY: PASSIVE_LEVEL; our open remote target (never deleted by the driver). The close
        // cancels the requests sent to it and returns once they completed.
        unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetClose, target) };
        ctx.set_source_state(SourceState::Closed);
        tlg::write_event!(
            PROVIDER,
            "SourceClosed",
            level(Informational),
            keyword(KW_DEVICE)
        );
    }
    let timer = ctx.recovery_timer();
    if !timer.is_null() {
        // SAFETY: our live timer (parent: the device); Wait = TRUE at PASSIVE_LEVEL, outside the
        // timer's callback.
        let _was_queued = unsafe { call_unsafe_wdf_function_binding!(WdfTimerStop, timer, 1) };
    }
    let recovery = ctx.recovery_work_item();
    if !recovery.is_null() {
        // SAFETY: our live work item (parent: the device); PASSIVE_LEVEL, not called from it.
        unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemFlush, recovery) };
    }
}

/// `GUID_DEVINTERFACE_HID` arrival (`PASSIVE_LEVEL`): queues the link of a Magic Trackpad 2's vendor
/// collection and the work item that opens it.
unsafe extern "C" fn on_interface_change(notification: PVOID, context: PVOID) -> NTSTATUS {
    let notification = notification.cast::<DEVICE_INTERFACE_CHANGE_NOTIFICATION>();
    // SAFETY: the PnP manager passes a valid interface-change notification for this category.
    let (event, link) = unsafe { ((*notification).Event, (*notification).SymbolicLinkName) };
    if !guid_eq(&event, &GUID_DEVICE_INTERFACE_ARRIVAL) || link.is_null() {
        return STATUS_SUCCESS;
    }
    // SAFETY: a valid UNICODE_STRING for the duration of the callback.
    let (buffer, bytes) = unsafe { ((*link).Buffer, usize::from((*link).Length)) };
    if buffer.is_null() {
        return STATUS_SUCCESS;
    }
    // SAFETY: `Length` bytes of UTF-16 at `Buffer`, valid during the callback.
    let units = unsafe { core::slice::from_raw_parts(buffer, bytes / 2) };
    if !bth::is_vendor_collection_link(units) {
        return STATUS_SUCCESS;
    }
    // SAFETY: the registration's context is our device, alive until `stop` unregisters.
    let ctx = unsafe { device_context(context.cast()) };
    // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
    if unsafe { ctx.links.with(|links| links.arrived(units)) } {
        enqueue_open(ctx);
    }
    STATUS_SUCCESS
}

/// Queues the source's work item (a no-op while it is queued).
fn enqueue_open(ctx: &DeviceContext) {
    let work_item = ctx.source_work_item();
    if !work_item.is_null() {
        // SAFETY: our live work item; enqueueing an already queued item is a no-op.
        unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemEnqueue, work_item) };
    }
}

/// Starts the source's retry timer.
fn start_retry_timer(ctx: &DeviceContext, due_time: i64) {
    let timer = ctx.source_retry_timer();
    if timer.is_null() {
        return;
    }
    tlg::write_event!(
        PROVIDER,
        "SourceRetryStarted",
        level(Informational),
        keyword(KW_DEVICE),
        i64("DueTime", &due_time)
    );
    // SAFETY: our live timer (parent: the device); WdfTimerStart is callable at <= DISPATCH_LEVEL.
    let _was_queued = unsafe { call_unsafe_wdf_function_binding!(WdfTimerStart, timer, due_time) };
}

/// The source's retry timer (`DISPATCH_LEVEL`): queues the link that failed to open again, and the
/// work item.
unsafe extern "C" fn evt_source_retry(timer: WDFTIMER) {
    // SAFETY: our live timer, parented to the device.
    let device: WDFDEVICE =
        unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) }.cast();
    // SAFETY: the timer's parent is our device, alive while its child runs.
    let ctx = unsafe { device_context(device) };
    // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
    if unsafe { ctx.links.with(SourceLinks::retry_due) } {
        enqueue_open(ctx);
    }
}

/// The calls of the source's work item, for [`open_source`].
struct Opener<'a> {
    device: WDFDEVICE,
    ctx: &'a DeviceContext,
}

impl SourceOpener for Opener<'_> {
    fn begin_open(&mut self) -> bool {
        self.ctx.begin_source_open()
    }

    fn set_closed(&mut self) {
        self.ctx.set_source_state(SourceState::Closed);
    }

    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T {
        // SAFETY: the spin lock was created in AddDevice; `f` is a `SourceLinks` method or a
        // closure over one, which does not call back into WDF.
        unsafe { self.ctx.links.with(f) }
    }

    fn open(&mut self, link: &Link) -> OpenOutcome {
        // SAFETY: PASSIVE_LEVEL (the source work item); our live device and its context, in
        // `SourceState::Opening`.
        unsafe { open(self.device, self.ctx, link.as_units()) }
    }

    fn start_retry_timer(&mut self, due_time: i64) {
        start_retry_timer(self.ctx, due_time);
    }
}

/// The source work item (`PASSIVE_LEVEL`): opens the queued links until one is this trackpad's
/// collection, unless a source is already open, being opened by another run, or closed for a
/// query-remove (the removal callbacks reopen or close it).
unsafe extern "C" fn evt_open_source(work_item: WDFWORKITEM) {
    // SAFETY: our live work item, parented to the device.
    let device: WDFDEVICE =
        unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemGetParentObject, work_item) }.cast();
    // SAFETY: the work item's parent is our device, alive while its child runs.
    let ctx = unsafe { device_context(device) };
    let _tried = open_source(&mut Opener { device, ctx });
}

/// Opens the source's target by `link`, checks that it is this trackpad's collection, reads its
/// strings and publishes it. On any outcome but [`OpenOutcome::Opened`] the target is left closed
/// (the caller then marks it `Closed`).
///
/// # Safety
/// `PASSIVE_LEVEL`, from the source work item in [`SourceState::Opening`]; `device` is this
/// driver's live device and `ctx` its context.
unsafe fn open(device: WDFDEVICE, ctx: &DeviceContext, link: &[u16]) -> OpenOutcome {
    let target = ctx.source_target();
    let Ok(bytes) = u16::try_from(link.len() * 2) else {
        return OpenOutcome::Failed(wdf_support::ntstatus::STATUS_INVALID_DEVICE_STATE);
    };
    if target.is_null() {
        return OpenOutcome::Failed(wdf_support::ntstatus::STATUS_INVALID_DEVICE_STATE);
    }
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: link.as_ptr().cast_mut(),
    };
    let mut params = open_by_name(name);
    // SAFETY: PASSIVE_LEVEL; our target, closed (created in `start`, closed again on every path that
    // leaves it unpublished); `params` is initialized and `link` outlives the call.
    let status =
        unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetOpen, target, &raw mut params) };
    if !NT_SUCCESS(status) {
        trace_failure("WdfIoTargetOpen", status);
        return OpenOutcome::Failed(status);
    }
    // SAFETY: PASSIVE_LEVEL; our live device and the open target.
    if !unsafe { same_trackpad(device, target) } {
        tlg::write_event!(
            PROVIDER,
            "SourceOfAnotherDevice",
            level(Warning),
            keyword(KW_DEVICE)
        );
        // SAFETY: PASSIVE_LEVEL; our open target, nothing sent to it.
        unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetClose, target) };
        return OpenOutcome::OtherDevice;
    }
    // SAFETY: PASSIVE_LEVEL; the open target.
    let strings = unsafe { read_strings(target) };
    // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
    unsafe { ctx.strings.with(|s| *s = strings) };
    if !ctx.finish_source_open() {
        // A query-remove came in after the open: it closed the target, and its removal callbacks
        // reopen or close it.
        return OpenOutcome::Opened;
    }
    // A query-remove from here on unpublishes and closes it again; one that comes before the
    // publication leaves a closed target published, whose requests fail until the removal
    // callbacks reopen or close it.
    ctx.set_hid_io_target(target);
    tlg::write_event!(
        PROVIDER,
        "SourceOpened",
        level(Informational),
        keyword(KW_DEVICE)
    );
    source_opened(&mut Filter::new(ctx), &ctx.state);
    OpenOutcome::Opened
}

/// `WDF_IO_TARGET_OPEN_PARAMS_INIT_OPEN_BY_NAME(&params, name, GENERIC_READ | GENERIC_WRITE)`, shared
/// for reading and writing, with the removal callbacks.
fn open_by_name(name: UNICODE_STRING) -> WDF_IO_TARGET_OPEN_PARAMS {
    WDF_IO_TARGET_OPEN_PARAMS {
        Size: wdf_size::<WDF_IO_TARGET_OPEN_PARAMS>(),
        Type: _WDF_IO_TARGET_OPEN_TYPE::WdfIoTargetOpenByName,
        EvtIoTargetQueryRemove: Some(evt_query_remove),
        EvtIoTargetRemoveCanceled: Some(evt_remove_canceled),
        EvtIoTargetRemoveComplete: Some(evt_remove_complete),
        TargetDeviceName: name,
        DesiredAccess: GENERIC_READ | GENERIC_WRITE,
        ShareAccess: FILE_SHARE_READ | FILE_SHARE_WRITE,
        FileAttributes: FILE_ATTRIBUTE_NORMAL,
        CreateDisposition: FILE_OPEN,
        ..Default::default()
    }
}

/// The device of one of this driver's remote targets.
///
/// # Safety
/// `target` is a live target this driver created.
unsafe fn target_context<'a>(target: WDFIOTARGET) -> &'a DeviceContext {
    // SAFETY: our target was created for our device, which outlives it.
    unsafe {
        let device = call_unsafe_wdf_function_binding!(WdfIoTargetGetDevice, target);
        device_context(device)
    }
}

/// The collection is about to be removed: stop using it and close it, so the removal can proceed.
unsafe extern "C" fn evt_query_remove(target: WDFIOTARGET) -> NTSTATUS {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    ctx.set_source_state(SourceState::QueryRemoved);
    ctx.take_hid_io_target();
    let _cancelled = source_closed(&mut Filter::new(ctx), &ctx.state);
    // SAFETY: our open target; reads were cancelled. A request sent from now on (by a sender that
    // read the target before it was unpublished) fails; the target object stays valid.
    unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetCloseForQueryRemove, target) };
    tlg::write_event!(
        PROVIDER,
        "SourceQueryRemove",
        level(Informational),
        keyword(KW_DEVICE)
    );
    STATUS_SUCCESS
}

/// The removal was cancelled: reopen the collection. The mode switch is left to the recovery work
/// item ([`source_reopened`]); a reopening that fails is retried by name after 1 s.
unsafe extern "C" fn evt_remove_canceled(target: WDFIOTARGET) {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    let mut params = WDF_IO_TARGET_OPEN_PARAMS {
        Size: wdf_size::<WDF_IO_TARGET_OPEN_PARAMS>(),
        Type: _WDF_IO_TARGET_OPEN_TYPE::WdfIoTargetOpenReopen,
        ..Default::default()
    };
    // SAFETY: our target, closed for query-remove; initialized reopen parameters.
    let status =
        unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetOpen, target, &raw mut params) };
    if NT_SUCCESS(status) {
        ctx.set_hid_io_target(target);
        ctx.set_source_state(SourceState::Open);
        tlg::write_event!(
            PROVIDER,
            "SourceReopened",
            level(Informational),
            keyword(KW_DEVICE)
        );
        source_reopened(&mut Filter::new(ctx), &ctx.state);
    } else {
        // The target stays closed, not deleted: a sender may still hold it.
        trace_failure("WdfIoTargetOpen(reopen)", status);
        ctx.set_source_state(SourceState::Closed);
        // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
        if let Some(due_time) = unsafe { ctx.links.with(SourceLinks::reopen_failed) } {
            start_retry_timer(ctx, due_time);
        }
    }
}

/// The collection is gone: close the target (the object stays for the next arrival, which the
/// interface notification reports again).
unsafe extern "C" fn evt_remove_complete(target: WDFIOTARGET) {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    // After a query-remove the source is already closed; after a surprise removal it is not.
    ctx.take_hid_io_target();
    let _cancelled = source_closed(&mut Filter::new(ctx), &ctx.state);
    // SAFETY: our target; the collection is removed (this callback must close it).
    unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetClose, target) };
    ctx.set_source_state(SourceState::Closed);
    tlg::write_event!(
        PROVIDER,
        "SourceRemoved",
        level(Informational),
        keyword(KW_DEVICE)
    );
}
