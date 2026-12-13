//! The USB reader path on the recording framework model: [`ReaderIo`] and [`UsbRequests`] for the
//! model, so the tests run the driver's own reader completion, power sequencing and dispatchers
//! (`amtptp_usb_bt::usb::reader`, `amtptp_usb_bt::usb::lifecycle`, `amtptp_usb_bt::usb::dispatch`).

#[path = "../../../amtptp-core/tests/support/framework.rs"]
pub mod framework;

use core::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use amtptp_core::hid::status::{Completion, NtStatus};
use amtptp_core::io::pipeline::park_upper_read;
use amtptp_usb_bt::usb::dispatch::{USB_STRING_UNITS, UsbRequests};
use amtptp_usb_bt::usb::hid::UsbStringIndexes;
use amtptp_usb_bt::usb::reader::{Escalation, ReaderIo};
use amtptp_usb_bt::usb::state::DeviceState;
use framework::{Model, Upper, st};

use super::fake::{FakeHw, OpsLog};

/// What the USB driver adds to the framework model: its mode-recovery work item, its reader
/// watchdog and mode-retry timer, and `WdfDeviceSetFailed`.
#[derive(Debug, Default)]
pub struct UsbFramework {
    /// The work item is queued (`WdfWorkItemEnqueue` does nothing while it is).
    pub recovery_queued: bool,
    /// The reader watchdog is started and was not stopped since. Shared, so that a test can run the
    /// timer's callback inside another callback that holds the model.
    pub watchdog_started: Rc<Cell<bool>>,
    /// `WdfDeviceSetFailed` calls, by reason.
    pub escalations: Vec<Escalation>,
    /// The device state, for a callback that runs inside another one (`Model::before_lock`).
    pub state: Option<&'static DeviceState>,
    /// The log of the fake USB side ([`Usb::linked`]). The driver's own calls are written there
    /// too, so a test reads them in order with the USB calls.
    pub hw_ops: Option<OpsLog>,
    /// The status `WdfRequestForwardToIoQueue` returns for the passive-level queue.
    pub passive_forward: NtStatus,
    /// The requests moved to the passive-level queue, the first one first.
    pub passive: Vec<Upper>,
    /// The string indexes of the device descriptor; `None` before `PrepareHardware`.
    pub string_indexes: Option<UsbStringIndexes>,
    /// `Type3InputBuffer` of the `GET_STRING` requests.
    pub string_ids: BTreeMap<Upper, usize>,
    /// What `WdfUsbTargetDeviceQueryString` writes for a string index: the units and
    /// `NumCharacters`, or the status it fails with.
    pub usb_strings: BTreeMap<u8, Result<(Vec<u16>, u16), NtStatus>>,
}

pub type Usb = Model<UsbFramework>;

impl Default for Usb {
    fn default() -> Self {
        Self::new(UsbFramework::default())
    }
}

impl Usb {
    /// A model whose driver calls also go to the log of `hw`.
    pub fn linked(hw: &FakeHw) -> Self {
        Self::new(UsbFramework {
            hw_ops: Some(Rc::clone(&hw.ops)),
            ..UsbFramework::default()
        })
    }

    /// Records a call of the USB driver's own, in the log of the fake USB side too when linked.
    fn driver_call(&mut self, call: &str) {
        if let Some(ops) = &self.ext.hw_ops {
            ops.borrow_mut().push(call.to_owned());
        }
        self.call(call.to_owned());
    }
}

impl ReaderIo for Usb {
    fn enqueue_mode_recovery(&mut self) {
        self.ext.recovery_queued = true;
        self.driver_call("WdfWorkItemEnqueue");
    }

    fn flush_mode_recovery(&mut self) {
        self.ext.recovery_queued = false;
        self.driver_call("WdfWorkItemFlush");
    }

    fn stop_mode_retry_timer(&mut self) {
        self.driver_call("WdfTimerStop(mode_retry,wait)");
    }

    fn start_reader_watchdog(&mut self) {
        self.ext.watchdog_started.set(true);
        self.driver_call("WdfTimerStart(watchdog)");
    }

    fn stop_reader_watchdog(&mut self) {
        self.ext.watchdog_started.set(false);
        self.driver_call("WdfTimerStop(watchdog,wait)");
    }

    fn fail_device(&mut self, reason: Escalation) {
        self.ext.escalations.push(reason);
        self.driver_call("WdfDeviceSetFailed(AttemptRestart)");
    }
}

impl UsbRequests for Usb {
    fn forward_to_passive_queue(&mut self, request: Upper) -> NtStatus {
        let status = self.ext.passive_forward;
        if status == 0 {
            self.ext.passive.push(request);
        }
        self.call(format!(
            "WdfRequestForwardToIoQueue(u{request},passive)={}",
            st(status)
        ));
        status
    }

    fn string_request(&mut self, request: Upper) -> usize {
        self.ext.string_ids[&request]
    }

    fn string_indexes(&mut self) -> Option<UsbStringIndexes> {
        self.ext.string_indexes
    }

    fn query_string(
        &mut self,
        index: u8,
        language: u16,
        units: &mut [u16; USB_STRING_UNITS],
    ) -> Result<u16, NtStatus> {
        let reply = self.ext.usb_strings[&index].clone();
        let status = reply.as_ref().err().copied().unwrap_or(0);
        self.call(format!(
            "WdfUsbTargetDeviceQueryString(index={index},lang={language:04x})={}",
            st(status)
        ));
        let (written, length) = reply?;
        units[..written.len()].copy_from_slice(&written);
        Ok(length)
    }
}

/// A device with `buffers.len()` parked `READ_REPORT`s, the first one first, each with its output
/// buffer.
pub fn with_parked_reads(buffers: Vec<Vec<u8>>) -> (Usb, Vec<Upper>) {
    let mut io = Usb::default();
    let uppers = park_reads(&mut io, buffers);
    (io, uppers)
}

/// Parks `buffers.len()` `READ_REPORT`s on `io`, the first one first, each with its output buffer,
/// and forgets the calls that took.
pub fn park_reads(io: &mut Usb, buffers: Vec<Vec<u8>>) -> Vec<Upper> {
    let uppers = buffers
        .into_iter()
        .map(|buffer| {
            let upper = io.new_upper(buffer);
            assert!(park_upper_read(io, upper));
            upper
        })
        .collect();
    let _parking = io.take_calls();
    uppers
}

/// How upper read `upper` completed (status and `Information`), or `None` while it is pending.
pub fn completion(io: &Usb, upper: Upper) -> Option<Completion> {
    let read = &io.fw.uppers[&upper];
    read.completed.map(|status| Completion {
        status,
        information: read.information,
    })
}
