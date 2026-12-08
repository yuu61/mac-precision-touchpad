//! The USB reader path on the recording framework model: [`ReaderIo`] for the model, so the tests
//! run the driver's own reader completion and power sequencing (`amtptp_usb_bt::usb::reader`,
//! `amtptp_usb_bt::usb::lifecycle`).

#[path = "../../../amtptp-core/tests/support/framework.rs"]
pub mod framework;

use core::cell::Cell;
use std::rc::Rc;

use amtptp_core::hid::status::Completion;
use amtptp_core::io::pipeline::park_upper_read;
use amtptp_usb_bt::usb::reader::{Escalation, ReaderIo};
use amtptp_usb_bt::usb::state::DeviceState;
use framework::{Model, Upper};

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
