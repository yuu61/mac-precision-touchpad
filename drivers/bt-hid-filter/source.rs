//! The data source: the trackpad's vendor collection (`Col03`), opened as a remote I/O target (not
//! in C).
//!
//! `AmtPtpBthFilter`, below `HidBth`, declares the multitouch report `0x31` and the mode-switch
//! feature `0xF1` in a vendor collection that HIDCLASS exposes as `Col03`, a sibling of this filter's
//! `Col01`. This module finds that collection and opens it like any HID client; the core then reads
//! the padded reports from it, sends the mode switch to it and answers `IOCTL_HID_GET_STRING` with
//! its strings. Nothing here reads undocumented structures (C patched HIDCLASS's dispatch table).
//!
//! - `AddDevice` creates the target object, the work item and the retry timer ([`create_target`],
//!   [`create_work_item`], [`create_retry_timer`]).
//! - [`start`] (`EvtDeviceSelfManagedIoInit`, `PASSIVE_LEVEL`) registers for `GUID_DEVINTERFACE_HID`
//!   arrivals, existing interfaces included.
//! - The notification only queues the symbolic link of a matching collection ([`SourceLinks`]) and
//!   queues the work item: opening a device from a PnP notification callback can deadlock the PnP
//!   manager.
//! - The work item runs the core's [`open_source`]: it opens the queued links in order (read/write,
//!   shared) until one belongs to the same trackpad (same parent device node), reads its strings,
//!   publishes the target and configures the device. A link that fails to open is tried again by
//!   the retry timer (HF-X3).
//! - Query-remove ([`source_query_remove`]) closes the target, so the Bluetooth device can be
//!   disabled or updated; a cancelled removal ([`source_remove_canceled`]) reopens it and leaves the
//!   mode switch to the recovery work item (the callback must not wait for a request to the target),
//!   or retries the link if the reopening fails; a completed removal ([`source_remove_complete`])
//!   closes it.
//! - [`stop`] (`EvtDeviceSelfManagedIoCleanup`): stops the search, closes the target
//!   ([`close_source`]) and waits for the recovery timer and work item.
//!
//! Whether the source is open, being opened or closed for a query-remove is the source's phase in
//! the core's power word, and the core decides from it which of these callbacks opens or closes the
//! target; this module keeps no state of its own about it. The driver never deletes the target
//! object: every opening (a new arrival) reopens the same object by name, and the framework deletes
//! it with the device. The recovery timer and work item send to it synchronously while the word
//! says the source is open; one that read the word just before a query-remove or a removal sends to
//! a closed target, which fails the request, instead of to a deleted one, which would bugcheck.

mod identify;

use core::ffi::c_void;
use core::ptr::null_mut;

use amtptp_core::hid::status::NtStatus;
use amtptp_usb_bt::bluetooth::bth;
use amtptp_usb_bt::bluetooth::io::source::{Link, OpenOutcome, SourceIo, SourceLinks};
use amtptp_usb_bt::bluetooth::io::{
    close_source, open_source, source_query_remove, source_remove_canceled, source_remove_complete,
};

use identify::{read_strings, same_trackpad};
use tracelogging as tlg;
use wdf_support::device::{TimerLevel, create_one_shot_timer};
use wdf_support::init::{object_attributes_init, wdf_size, workitem_config_init};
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

use crate::context::{DeviceContext, device_context};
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

/// `WdfIoTargetCreate` of the source's target (parent = the device), in `AddDevice`. The driver
/// opens and closes it as the collection comes and goes, and never deletes it.
///
/// # Safety
/// `PASSIVE_LEVEL` (`AddDevice`); `device` is this driver's live device.
pub(crate) unsafe fn create_target(device: WDFDEVICE) -> Result<WDFIOTARGET, NTSTATUS> {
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
    if NT_SUCCESS(status) {
        Ok(target)
    } else {
        Err(status)
    }
}

/// `WdfWorkItemCreate` of the source's work item (parent = the device), in `AddDevice`. Not
/// serialized: two runs can overlap, and the source's phase in the power word keeps them apart.
///
/// # Safety
/// `PASSIVE_LEVEL` (`AddDevice`); `device` is this driver's live device.
pub(crate) unsafe fn create_work_item(device: WDFDEVICE) -> Result<WDFWORKITEM, NTSTATUS> {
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
    if NT_SUCCESS(status) {
        Ok(work_item)
    } else {
        Err(status)
    }
}

/// The source's retry timer, in `AddDevice`: one-shot, at the device's `DISPATCH_LEVEL` (its
/// callback only queues the work item).
///
/// # Safety
/// `PASSIVE_LEVEL` (`AddDevice`); `device` is this driver's live device.
pub(crate) unsafe fn create_retry_timer(device: WDFDEVICE) -> Result<WDFTIMER, NTSTATUS> {
    // SAFETY: the live device, at PASSIVE_LEVEL (the caller's contract).
    unsafe { create_one_shot_timer(device, Some(evt_source_retry), TimerLevel::Device) }
}

/// Registers for HID interface arrivals (once; a restart finds it registered).
///
/// # Safety
/// `PASSIVE_LEVEL` (`EvtDeviceSelfManagedIoInit`); `device` is this driver's live device and `ctx`
/// its context.
pub(crate) unsafe fn start(device: WDFDEVICE, ctx: &DeviceContext) -> NTSTATUS {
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
/// and flushes the work item, closes an open source and waits for the recovery timer and work item.
///
/// The waits are not for the target's sake (it is closed, not deleted), but for the device's
/// deletion that follows: it deletes the target, the timers and the work items, its children, in no
/// documented order, and a timer or work item callback still running then could send to a deleted
/// target. Closing first cancels a mode switch in flight, so the waits are short. Nothing re-arms
/// either: the links are stopped, the source is closed and the device is out of D0 and not
/// configured. A source closed for a query-remove is left to its removal callbacks.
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
    // SAFETY: our live timer (created in AddDevice, parent: the device); Wait = TRUE at
    // PASSIVE_LEVEL, outside its callback. A callback that runs finds the links stopped and queues
    // nothing.
    let _was_queued =
        unsafe { call_unsafe_wdf_function_binding!(WdfTimerStop, ctx.source_retry_timer(), 1) };
    // SAFETY: our live work item (created in AddDevice, parent: the device); PASSIVE_LEVEL, not
    // called from it.
    unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemFlush, ctx.source_work_item()) };
    // The close cancels the requests sent to the target and returns once they completed.
    if close_source(&mut Filter::new(ctx), &ctx.state) {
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
    // SAFETY: our live work item (created in AddDevice); enqueueing an already queued item is a
    // no-op.
    unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemEnqueue, ctx.source_work_item()) };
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

/// The source's calls, for the core's [`open_source`] and the removal callbacks. The core makes
/// each open or close only after its compare-exchange of the source's phase passed.
impl SourceIo for Filter<'_> {
    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T {
        // SAFETY: the spin lock was created in AddDevice; `f` is a `SourceLinks` method or a
        // closure over one, which does not call back into WDF.
        unsafe { self.context().links.with(f) }
    }

    fn open(&mut self, link: &Link) -> OpenOutcome {
        // SAFETY: PASSIVE_LEVEL (the source work item, holding the source `Opening`); the live
        // device's context.
        unsafe { open(self.context(), link.as_units()) }
    }

    fn published(&mut self) {
        tlg::write_event!(
            PROVIDER,
            "SourceOpened",
            level(Informational),
            keyword(KW_DEVICE)
        );
    }

    fn reopen(&mut self) -> NtStatus {
        let mut params = WDF_IO_TARGET_OPEN_PARAMS {
            Size: wdf_size::<WDF_IO_TARGET_OPEN_PARAMS>(),
            Type: _WDF_IO_TARGET_OPEN_TYPE::WdfIoTargetOpenReopen,
            ..Default::default()
        };
        // SAFETY: PASSIVE_LEVEL (EvtIoTargetRemoveCanceled); our target, closed for the query-remove;
        // initialized reopen parameters.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetOpen,
                self.context().source_target(),
                &raw mut params
            )
        };
        if !NT_SUCCESS(status) {
            // The target stays closed, not deleted: a sender may still hold it.
            trace_failure("WdfIoTargetOpen(reopen)", status);
        }
        status
    }

    fn close_for_query_remove(&mut self) {
        // SAFETY: PASSIVE_LEVEL (EvtIoTargetQueryRemove); our open target, whose reads were
        // cancelled. A request sent from now on (by a sender that loaded the power word before the
        // query-remove) fails; the target object stays valid.
        unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoTargetCloseForQueryRemove,
                self.context().source_target()
            );
        };
    }

    fn close(&mut self) {
        // SAFETY: PASSIVE_LEVEL; our target (never deleted by the driver). The close cancels the
        // requests sent to it and returns once they completed.
        unsafe {
            call_unsafe_wdf_function_binding!(WdfIoTargetClose, self.context().source_target());
        };
    }

    fn start_retry_timer(&mut self, due_time: i64) {
        tlg::write_event!(
            PROVIDER,
            "SourceRetryStarted",
            level(Informational),
            keyword(KW_DEVICE),
            i64("DueTime", &due_time)
        );
        // SAFETY: our live timer (created in AddDevice, parent: the device); WdfTimerStart is
        // callable at <= DISPATCH_LEVEL.
        let _was_queued = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStart,
                self.context().source_retry_timer(),
                due_time
            )
        };
    }
}

/// The source work item (`PASSIVE_LEVEL`): the core's [`open_source`] opens the queued links until
/// one is this trackpad's collection, unless the source is open, being opened by another run, or
/// closed for a query-remove (the removal callbacks reopen or close it).
unsafe extern "C" fn evt_open_source(work_item: WDFWORKITEM) {
    // SAFETY: our live work item, parented to the device.
    let device: WDFDEVICE =
        unsafe { call_unsafe_wdf_function_binding!(WdfWorkItemGetParentObject, work_item) }.cast();
    // SAFETY: the work item's parent is our device, alive while its child runs.
    let ctx = unsafe { device_context(device) };
    let _tried = open_source(&mut Filter::new(ctx), &ctx.state);
}

/// Opens the source's target by `link`, checks that it is this trackpad's collection and reads its
/// strings. A collection of another device is left open: the core closes it once the opening is
/// ended. A target that failed to open stays closed.
///
/// # Safety
/// `PASSIVE_LEVEL`, from the source work item holding the source `Opening`; `ctx` is the context of
/// this driver's live device.
unsafe fn open(ctx: &DeviceContext, link: &[u16]) -> OpenOutcome {
    let target = ctx.source_target();
    let Ok(bytes) = u16::try_from(link.len() * 2) else {
        return OpenOutcome::Failed(wdf_support::ntstatus::STATUS_INVALID_DEVICE_STATE);
    };
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: link.as_ptr().cast_mut(),
    };
    let mut params = open_by_name(name);
    // SAFETY: PASSIVE_LEVEL; our target (created in AddDevice), closed: the source is `Opening` and
    // every path that ends an opening or leaves `Open` closes it; `params` is initialized and
    // `link` outlives the call.
    let status =
        unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetOpen, target, &raw mut params) };
    if !NT_SUCCESS(status) {
        trace_failure("WdfIoTargetOpen", status);
        return OpenOutcome::Failed(status);
    }
    // SAFETY: PASSIVE_LEVEL; our live device and the open target.
    if !unsafe { same_trackpad(ctx.device(), target) } {
        tlg::write_event!(
            PROVIDER,
            "SourceOfAnotherDevice",
            level(Warning),
            keyword(KW_DEVICE)
        );
        return OpenOutcome::OtherDevice;
    }
    // SAFETY: PASSIVE_LEVEL; the open target.
    let strings = unsafe { read_strings(target) };
    // SAFETY: the spin lock was created in AddDevice; the closure does not call back into WDF.
    unsafe { ctx.strings.with(|s| *s = Some(strings)) };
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

/// The collection is about to be removed: stop using it and close it, so the removal can proceed
/// ([`source_query_remove`]).
unsafe extern "C" fn evt_query_remove(target: WDFIOTARGET) -> NTSTATUS {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    let _cancelled = source_query_remove(&mut Filter::new(ctx), &ctx.state);
    tlg::write_event!(
        PROVIDER,
        "SourceQueryRemove",
        level(Informational),
        keyword(KW_DEVICE)
    );
    STATUS_SUCCESS
}

/// The removal was cancelled: reopen the collection ([`source_remove_canceled`]). The mode switch
/// is left to the recovery work item; a reopening that fails is retried by name after 1 s.
unsafe extern "C" fn evt_remove_canceled(target: WDFIOTARGET) {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    if source_remove_canceled(&mut Filter::new(ctx), &ctx.state) {
        tlg::write_event!(
            PROVIDER,
            "SourceReopened",
            level(Informational),
            keyword(KW_DEVICE)
        );
    }
}

/// The collection is gone: close the target ([`source_remove_complete`]; the object stays for the
/// next arrival, which the interface notification reports again).
unsafe extern "C" fn evt_remove_complete(target: WDFIOTARGET) {
    // SAFETY: our live target.
    let ctx = unsafe { target_context(target) };
    let _cancelled = source_remove_complete(&mut Filter::new(ctx), &ctx.state);
    tlg::write_event!(
        PROVIDER,
        "SourceRemoved",
        level(Informational),
        keyword(KW_DEVICE)
    );
}
