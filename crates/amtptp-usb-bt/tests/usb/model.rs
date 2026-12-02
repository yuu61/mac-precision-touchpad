//! The USB reader path on the recording framework model: [`ReaderIo`] for the model, so the tests
//! run the driver's own reader completion (`amtptp_usb_bt::usb::reader`).

#[path = "../../../amtptp-core/tests/support/framework.rs"]
pub mod framework;

use amtptp_core::hid::status::Completion;
use amtptp_core::io::pipeline::park_upper_read;
use amtptp_usb_bt::usb::reader::ReaderIo;
use amtptp_usb_bt::usb::state::DeviceState;
use framework::{Model, Upper};

/// What the USB driver adds to the framework model: its mode-recovery work item, its mode-retry
/// timer and `WdfDeviceSetFailed`.
#[derive(Debug, Default)]
pub struct UsbFramework {
    /// The work item is queued (`WdfWorkItemEnqueue` does nothing while it is).
    pub recovery_queued: bool,
    /// `WdfDeviceSetFailed` calls.
    pub failed: usize,
    /// The device state, for a callback that runs inside another one (`Model::before_lock`).
    pub state: Option<&'static DeviceState>,
}

pub type Usb = Model<UsbFramework>;

impl ReaderIo for Usb {
    fn enqueue_mode_recovery(&mut self) {
        self.ext.recovery_queued = true;
        self.call("WdfWorkItemEnqueue".to_owned());
    }

    fn flush_mode_recovery(&mut self) {
        self.ext.recovery_queued = false;
        self.call("WdfWorkItemFlush".to_owned());
    }

    fn stop_mode_retry_timer(&mut self) {
        self.call("WdfTimerStop(mode_retry,wait)".to_owned());
    }

    fn fail_device(&mut self) {
        self.ext.failed += 1;
        self.call("WdfDeviceSetFailed(AttemptRestart)".to_owned());
    }
}

/// A device with `buffers.len()` parked `READ_REPORT`s, the first one first, each with its output
/// buffer.
pub fn with_parked_reads(buffers: Vec<Vec<u8>>) -> (Usb, Vec<Upper>) {
    let mut io = Usb::new(UsbFramework::default());
    let uppers = buffers
        .into_iter()
        .map(|buffer| {
            let upper = io.new_upper(buffer);
            assert!(park_upper_read(&mut io, upper));
            upper
        })
        .collect();
    let _parking = io.take_calls();
    (io, uppers)
}

/// How upper read `upper` completed (status and `Information`), or `None` while it is pending.
pub fn completion(io: &Usb, upper: Upper) -> Option<Completion> {
    let read = &io.fw.uppers[&upper];
    read.completed.map(|status| Completion {
        status,
        information: read.information,
    })
}
