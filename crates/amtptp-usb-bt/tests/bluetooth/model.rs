//! The Bluetooth filter on the recording framework model: [`FilterIo`], [`UpperRequests`] and
//! [`DeviceAdd`] for the model, so the tests run the driver's own callbacks
//! (`amtptp_usb_bt::bluetooth::io`).

#[path = "../../../amtptp-core/tests/support/framework.rs"]
pub mod framework;

use std::collections::BTreeMap;
use std::rc::Rc;

use amtptp_core::hid::hidport::{XferPacket, XferPacketMut};
use amtptp_core::hid::pipeline::{CompletedRead, LockedIo as _};
use amtptp_core::hid::status::{NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_STATE};
use amtptp_usb_bt::bluetooth::io::{
    DeviceAdd, FailedAction, FilterIo, ReadCompletion, UpperRequests, lower_read_completed,
};
use amtptp_usb_bt::bluetooth::{DeviceState, LowerReadClass, ModeSwitch, REPORT_BUFFER_SIZE};
use framework::{LowerState, Model, Read, Upper, st};

use super::common::{INFO_IN, to_hex};

/// The `HID_XFER_PACKET` behind `Irp->UserBuffer` of a feature request.
#[derive(Debug, Clone)]
pub struct Feature {
    pub rid: u8,
    /// Physical buffer (at least `rblen` bytes).
    pub buf: Vec<u8>,
    pub rblen: usize,
}

/// What the filter adds to the framework model.
#[derive(Debug, Default)]
pub struct BtFramework {
    /// The data source's target is not published (the source is closing).
    pub no_target: bool,
    /// The recovery timer is queued.
    pub timer_queued: bool,
    /// The status the lower driver completes the next mode switch with.
    pub mode_switch_status: NtStatus,
    /// Every mode switch sent.
    pub mode_switches: Vec<ModeSwitch>,
    /// Every `WdfDeviceSetFailed`.
    pub failed: Vec<FailedAction>,
    /// The feature packets of the upper requests that carry one (none: a NULL `UserBuffer`).
    pub features: BTreeMap<Upper, Feature>,
    /// What `copy_string` answers (default: the source has not been opened).
    pub string: Option<Result<usize, NtStatus>>,
    /// `AddDevice`: the create call that fails, and its status.
    pub add_fault: Option<(&'static str, NtStatus)>,
    /// `AddDevice`: the device has no WDM device object.
    pub wdm_null: bool,
    /// The device state, for a callback that runs inside another one (`Model::during_format`,
    /// [`Self::during_mode_switch`]).
    pub state: Option<Rc<DeviceState>>,
    /// Runs once, while the next mode switch is with the lower driver: what other callbacks do
    /// meanwhile.
    pub during_mode_switch: Option<fn(&mut Bt)>,
}

pub type Bt = Model<BtFramework>;

/// A device's framework, with the format call the filter uses for its lower reads.
pub fn device() -> Bt {
    let mut io = Bt::new(BtFramework::default());
    io.format_call = "WdfIoTargetFormatRequestForRead";
    io
}

impl FilterIo for Bt {
    fn source_target(&mut self) -> Option<()> {
        (!self.ext.no_target).then_some(())
    }

    fn start_recovery_timer(&mut self, due_time: i64) {
        self.ext.timer_queued = true;
        self.call(format!("WdfTimerStart(recovery,{due_time})"));
    }

    fn stop_recovery_timer(&mut self) -> bool {
        let was_queued = self.ext.timer_queued;
        self.ext.timer_queued = false;
        self.call(format!("WdfTimerStop(recovery)={}", u8::from(was_queued)));
        was_queued
    }

    fn enqueue_recovery_work_item(&mut self) {
        self.call("WdfWorkItemEnqueue".to_owned());
    }

    fn send_mode_switch(&mut self, (): (), report: ModeSwitch) -> NtStatus {
        assert!(!self.fw.locked, "the mode switch is sent outside the lock");
        if let Some(during) = self.ext.during_mode_switch.take() {
            during(self);
        }
        let status = self.ext.mode_switch_status;
        self.ext.mode_switches.push(report);
        self.call(format!(
            "WdfIoTargetSendIoctlSynchronously(SET_FEATURE,{})={}",
            to_hex(report.payload),
            st(status)
        ));
        status
    }

    fn fail_device(&mut self, action: FailedAction) {
        self.ext.failed.push(action);
        self.call(format!("WdfDeviceSetFailed({action:?})"));
    }
}

impl UpperRequests for Bt {
    type OutputMemory = Upper;

    fn retrieve_output_memory(&mut self, request: Upper) -> Result<Upper, NtStatus> {
        self.fw.retrieve_output_memory(request)
    }

    fn copy_to_memory(&mut self, memory: Upper, bytes: &[u8]) -> NtStatus {
        self.fw.copy_to_memory(memory, bytes)
    }

    fn set_information(&mut self, request: Upper, information: usize) {
        self.fw.set_information(request, information);
    }

    fn retrieve_output_buffer(
        &mut self,
        request: Upper,
        minimum_length: usize,
    ) -> Result<&mut [u8], NtStatus> {
        let length = self.fw.uppers[&request].output.len();
        let status = if length == 0 || length < minimum_length {
            STATUS_BUFFER_TOO_SMALL
        } else {
            0
        };
        self.call(format!(
            "WdfRequestRetrieveOutputBuffer(u{request},min={minimum_length})={}",
            st(status)
        ));
        if status != 0 {
            return Err(status);
        }
        // The whole buffer: the driver gets at least `minimum_length` bytes.
        Ok(&mut self
            .fw
            .uppers
            .get_mut(&request)
            .expect("an upper request")
            .output)
    }

    fn get_feature_packet(&mut self, request: Upper) -> Option<XferPacketMut<'_>> {
        self.ext
            .features
            .get_mut(&request)
            .map(|feature| XferPacketMut {
                report_id: feature.rid,
                report_buffer: &mut feature.buf[..feature.rblen],
            })
    }

    fn set_feature_packet(&mut self, request: Upper) -> Option<XferPacket<'_>> {
        self.ext.features.get(&request).map(|feature| XferPacket {
            report_id: feature.rid,
            report_buffer: &feature.buf[..feature.rblen],
        })
    }

    fn copy_string(&mut self, request: Upper) -> Result<usize, NtStatus> {
        self.call(format!("CopyString(u{request})"));
        self.ext.string.unwrap_or(Err(STATUS_INVALID_DEVICE_STATE))
    }
}

impl Bt {
    /// Records one object creation of `AddDevice` and returns its (injected) status.
    fn add_step(&mut self, name: &'static str) -> NtStatus {
        let status = match self.ext.add_fault {
            Some((failing, status)) if failing == name => status,
            _ => 0,
        };
        self.call(format!("{name}={}", st(status)));
        status
    }
}

impl DeviceAdd for Bt {
    fn fdo_init_set_filter(&mut self) {
        self.call("WdfFdoInitSetFilter".to_owned());
    }

    fn set_pnp_power_event_callbacks(&mut self) {
        self.call("WdfDeviceInitSetPnpPowerEventCallbacks".to_owned());
    }

    fn create_device(&mut self) -> NtStatus {
        self.add_step("WdfDeviceCreate")
    }

    fn store_wdm_device_object(&mut self) -> bool {
        self.call("WdfDeviceWdmGetDeviceObject".to_owned());
        !self.ext.wdm_null
    }

    fn create_read_buffer_lookaside(&mut self) -> NtStatus {
        self.add_step("WdfLookasideListCreate")
    }

    fn create_recovery_timer(&mut self) -> NtStatus {
        self.add_step("WdfTimerCreate")
    }

    fn create_recovery_work_item(&mut self) -> NtStatus {
        self.add_step("WdfWorkItemCreate")
    }

    fn create_default_queue(&mut self) -> NtStatus {
        self.add_step("WdfIoQueueCreate")
    }

    fn create_read_queue(&mut self) -> NtStatus {
        // The second `WdfIoQueueCreate`: its fault is named apart from the default queue's.
        let status = match self.ext.add_fault {
            Some(("ReadQueue", status)) => status,
            _ => 0,
        };
        self.call(format!("WdfIoQueueCreate={}", st(status)));
        status
    }
}

/// A new upper request with an output buffer of `out_len` bytes of `fill`, and `Information`
/// preset to [`INFO_IN`] (fixtures README 2.2).
pub fn upper(io: &mut Bt, out_len: usize, fill: u8) -> Upper {
    let request = io.new_upper(vec![fill; out_len]);
    io.fw
        .uppers
        .get_mut(&request)
        .expect("just created")
        .information = INFO_IN;
    request
}

/// How upper request `request` completed (status and `Information`), or `None` while it is pending.
pub fn completed(io: &Bt, request: Upper) -> Option<(NtStatus, usize)> {
    let read = &io.fw.uppers[&request];
    read.completed.map(|status| (status, read.information))
}

/// The lower reads the lower driver has, oldest first.
pub fn pending_reads(io: &Bt) -> Vec<Read> {
    io.fw
        .lowers
        .iter()
        .filter(|(_, lower)| matches!(lower.state, LowerState::Pending(_)))
        .map(|(read, _)| *read)
        .collect()
}

/// The 1024-byte buffer of a lower read: `packet`, then `fill`.
pub fn read_buffer(packet: &[u8], fill: u8) -> Vec<u8> {
    let mut buffer = vec![fill; REPORT_BUFFER_SIZE];
    buffer[..packet.len()].copy_from_slice(packet);
    buffer
}

/// The lower driver completes pending read `read` with `status`, `information` and `buffer`: runs
/// the driver's completion routine.
pub fn complete_read(
    io: &mut Bt,
    state: &DeviceState,
    read: Read,
    status: NtStatus,
    information: usize,
    buffer: &[u8],
) -> ReadCompletion {
    let (memory, ticket) = io.complete_lower(read);
    lower_read_completed(
        io,
        state,
        CompletedRead {
            read,
            memory,
            ticket,
            status,
            information,
            packet: buffer,
        },
    )
}

/// The class a current-epoch completion was handled as.
pub fn class_of(completion: ReadCompletion) -> Option<LowerReadClass> {
    match completion {
        ReadCompletion::Stale => None,
        ReadCompletion::Handled { class, .. } => Some(class),
    }
}

/// The calls of `calls` whose name is `name`.
pub fn count(calls: &[String], name: &str) -> usize {
    calls
        .iter()
        .filter(|call| call.split(['(', '=']).next() == Some(name))
        .count()
}
