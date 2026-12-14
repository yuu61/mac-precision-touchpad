//! The mode switch waits for the interrupt channel ([`amtptp_usb_bt::bluetooth::bth::hold_transfer`]).
//!
//! An outgoing transfer that carries the trackpad's mode switch while no interrupt channel is open
//! is parked in the device's manual queue instead of being sent. It is sent down unchanged when an
//! interrupt channel opens, when a channel open fails, or [`MODE_SWITCH_HOLD_CAP_MS`] after it was
//! parked, whichever comes first. A parked request the upper driver cancels is completed by the
//! framework, and so is one still parked when the device goes away.

use core::ptr::null_mut;

use amtptp_usb_bt::bluetooth::bth::{
    self, Hold, HoldQueue, MODE_SWITCH_HOLD_CAP_MS, Release, hold_transfer,
};
use tracelogging as tlg;
use wdf_support::init::rel_timeout_in_ms;
use wdf_support::ntstatus::{NT_SUCCESS, STATUS_UNSUCCESSFUL};
use wdf_support::request::Request;
use wdk_sys::{WDFDEVICE, WDFDEVICE__, WDFREQUEST, WDFTIMER, call_unsafe_wdf_function_binding};

use crate::brb::Brb;
use crate::{DeviceContext, KW_INTERRUPT, PROVIDER, device_get_context, send_and_forget};

/// Bytes of an outgoing payload looked at: the HIDP header and the report ID.
const HEAD_LEN: usize = 2;

/// The device's manual queue and cap timer, as [`hold_transfer`] uses them.
struct Held<'a> {
    device: WDFDEVICE,
    ctx: &'a DeviceContext,
    /// The channel of the transfer being parked, for the trace.
    channel: u64,
}

impl HoldQueue for Held<'_> {
    type Request = WDFREQUEST;

    fn park(&mut self, request: WDFREQUEST) -> Result<(), WDFREQUEST> {
        // SAFETY: an owned request ([`try_hold`]'s contract), forwarded at most once.
        let request = unsafe { Request::from_raw(request, STATUS_UNSUCCESSFUL) };
        // SAFETY: the device's live manual queue, created in DeviceAdd.
        if let Err(rejected) = unsafe { request.forward_to_io_queue(self.ctx.held()) } {
            crate::trace_failure("WdfRequestForwardToIoQueue(held)", rejected.status);
            return Err(rejected.request.into_raw());
        }
        tlg::write_event!(
            PROVIDER,
            "ModeSwitchHeld",
            level(Informational),
            keyword(KW_INTERRUPT),
            u64_hex("Channel", &self.channel)
        );
        Ok(())
    }

    fn next_parked(&mut self) -> Option<WDFREQUEST> {
        let mut request: WDFREQUEST = null_mut();
        // SAFETY: the device's live manual queue; a valid out pointer.
        let status = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfIoQueueRetrieveNextRequest,
                self.ctx.held(),
                &raw mut request
            )
        };
        NT_SUCCESS(status).then_some(request)
    }

    fn start_cap(&mut self) {
        // SAFETY: the device's live timer, created in DeviceAdd; callable at <= DISPATCH_LEVEL. A
        // timer already queued is restarted, which only delays the cap.
        let _already = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfTimerStart,
                self.ctx.hold_cap(),
                rel_timeout_in_ms(MODE_SWITCH_HOLD_CAP_MS)
            )
        };
    }

    fn send(&mut self, request: WDFREQUEST, reason: Release) {
        tlg::write_event!(
            PROVIDER,
            "ModeSwitchReleased",
            level(Informational),
            keyword(KW_INTERRUPT),
            str8("Reason", reason.name())
        );
        // SAFETY: retrieved from the device's queue, so ours to pass on; `device` is its device.
        unsafe { send_and_forget(self.device, request) };
    }
}

/// Parks `request` if it is the mode switch and no interrupt channel is open. Returns whether it
/// took the request.
///
/// # Safety
/// `device` is the live device of `request`, which this driver owns, `ctx` the device's context,
/// and `brb` the request's BRB.
pub(crate) unsafe fn try_hold(
    device: WDFDEVICE,
    ctx: &DeviceContext,
    brb: Brb,
    request: WDFREQUEST,
) -> bool {
    let Brb::Acl(raw) = brb else {
        return false;
    };
    // SAFETY: an ACL-transfer BRB of an owned request.
    let acl = unsafe { raw.acl() };
    if acl.is_in() || ctx.interrupt_channels.contains(acl.channel) {
        return false;
    }
    // SAFETY: owned request; the slice is not used once the request is parked or passed on.
    let head = unsafe { acl.head(HEAD_LEN) };
    let first = head.and_then(|h| h.first().copied()).unwrap_or(0);
    let second = head.and_then(|h| h.get(1).copied()).unwrap_or(0);
    tlg::write_event!(
        PROVIDER,
        "ControlTransferOut",
        level(Verbose),
        keyword(KW_INTERRUPT),
        u64_hex("Channel", &acl.channel),
        u32("BufferSize", &acl.buffer_size),
        bool8("Readable", &head.is_some()),
        u8_hex("Header", &first),
        u8_hex("ReportId", &second),
        bool8("InterruptChannelOpen", &ctx.interrupt_channels.any_open())
    );
    let mut queue = Held {
        device,
        ctx,
        channel: acl.channel,
    };
    match hold_transfer(&mut queue, &ctx.interrupt_channels, head, request) {
        Hold::Pass(_) => false,
        Hold::Taken => true,
    }
}

/// Sends every parked transfer down, for `reason`. The caller records an opened interrupt channel
/// before it releases, or a transfer parked meanwhile waits for the cap.
///
/// # Safety
/// `device` is the live device whose context is `ctx`; `<= DISPATCH_LEVEL`.
pub(crate) unsafe fn release(device: WDFDEVICE, ctx: &DeviceContext, reason: Release) {
    let mut queue = Held {
        device,
        ctx,
        channel: 0,
    };
    bth::release(&mut queue, reason);
}

/// The cap: sends down whatever is still parked.
pub(crate) unsafe extern "C" fn evt_hold_cap(timer: WDFTIMER) {
    // SAFETY: the timer's parent is the device (DeviceAdd), alive while its child runs.
    let device = unsafe { call_unsafe_wdf_function_binding!(WdfTimerGetParentObject, timer) }
        .cast::<WDFDEVICE__>();
    // SAFETY: the live device and its context, written in DeviceAdd before the timer could be
    // started; the timer runs at the device's level, <= DISPATCH_LEVEL.
    unsafe { release(device, &*device_get_context(device), Release::Cap) };
}
