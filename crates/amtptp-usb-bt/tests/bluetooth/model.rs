//! The Bluetooth filter on the recording framework model: [`FilterIo`], [`SourceIo`],
//! [`UpperRequests`] and [`DeviceAdd`] for the model, so the tests run the driver's own callbacks
//! (`amtptp_usb_bt::bluetooth::io`).

#[path = "../../../amtptp-core/tests/support/framework.rs"]
pub mod framework;

use std::collections::BTreeMap;
use std::rc::Rc;

use amtptp_core::hid::feature::{GetFeaturePacket, SET_FEATURE_READ_LEN, SetFeaturePacket};
use amtptp_core::hid::status::{NtStatus, STATUS_BUFFER_TOO_SMALL};
use amtptp_core::io::pipeline::{CompletedRead, LockedIo as _};
use amtptp_usb_bt::bluetooth::io::source::{Link, OpenOutcome, SourceIo, SourceLinks};
use amtptp_usb_bt::bluetooth::io::{
    DeviceAdd, FilterIo, ReadCompletion, UpperRequests, lower_read_completed, open_source,
};
use amtptp_usb_bt::bluetooth::{DeviceState, LowerReadClass, ModeSwitch, REPORT_BUFFER_SIZE};
use amtptp_usb_bt::hid_string::{HidStrings, MAX_STRING_UNITS, Utf16};
use framework::{LowerState, Model, Read, Upper, st};

use super::common::{INFO_IN, to_hex};

/// The `HID_XFER_PACKET` behind `Irp->UserBuffer` of a feature request.
#[derive(Debug, Clone)]
pub struct Feature {
    pub rid: u8,
    /// Physical buffer: the first `min(rblen, 2)` bytes for a SET, at least `rblen` bytes for a GET.
    pub buf: Vec<u8>,
    pub rblen: usize,
    /// `reportBuffer` is NULL (`buf` is not there).
    pub null_report_buffer: bool,
}

impl Feature {
    /// A packet whose `reportBuffer` is `buf`, `rblen` bytes long.
    pub fn new(rid: u8, buf: Vec<u8>, rblen: usize) -> Self {
        Self {
            rid,
            buf,
            rblen,
            null_report_buffer: false,
        }
    }

    fn report_buffer_len(&self) -> u32 {
        u32::try_from(self.rblen).expect("reportBufferLen")
    }
}

/// What the filter adds to the framework model.
#[derive(Debug, Default)]
pub struct BtFramework {
    /// The links the interface notification queued for the source's work item.
    pub links: SourceLinks,
    /// How the next openings of a link end, oldest first (then: [`OpenOutcome::Opened`]).
    pub open_outcomes: Vec<OpenOutcome>,
    /// The status of the reopening after a cancelled removal.
    pub reopen_status: NtStatus,
    /// Runs once, after the next link's target opened and before it is checked: what other
    /// callbacks do meanwhile.
    pub during_open: Option<fn(&mut Bt)>,
    /// Runs once, before the next `WdfIoTargetClose`: what other callbacks do while the target is
    /// being closed.
    pub before_close: Option<fn(&mut Bt)>,
    /// The recovery timer is queued.
    pub timer_queued: bool,
    /// The status the lower driver completes the next mode switch with.
    pub mode_switch_status: NtStatus,
    /// Every mode switch sent.
    pub mode_switches: Vec<ModeSwitch>,
    /// The status the lower driver completes the next flush of the source's queue with.
    pub flush_status: NtStatus,
    /// For each flush of the source's queue, whether the device was configured when it was sent
    /// (recorded when the test set [`Self::state`]).
    pub flushed_configured: Vec<bool>,
    /// How many `WdfDeviceSetFailed` calls were made.
    pub failed: usize,
    /// The feature packets of the upper requests that carry one (none: a NULL `UserBuffer`).
    pub features: BTreeMap<Upper, Feature>,
    /// The strings read from the data source (default: the source has not been opened).
    pub strings: Option<HidStrings>,
    /// The `Type3InputBuffer` of every `IOCTL_HID_GET_STRING`.
    pub string_request: usize,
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
    fn source_target(&mut self) {}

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

    fn flush_source_queue(&mut self, (): ()) -> NtStatus {
        assert!(!self.fw.locked, "the flush is sent outside the lock");
        if let Some(state) = &self.ext.state {
            self.ext.flushed_configured.push(state.device_configured());
        }
        let status = self.ext.flush_status;
        self.call(format!(
            "WdfIoTargetSendIoctlSynchronously(FLUSH_QUEUE)={}",
            st(status)
        ));
        status
    }

    fn fail_device(&mut self) {
        self.ext.failed += 1;
        self.call("WdfDeviceSetFailed(AttemptRestart)".to_owned());
    }
}

impl SourceIo for Bt {
    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T {
        f(&mut self.ext.links)
    }

    fn open(&mut self, _link: &Link) -> OpenOutcome {
        let outcome = if self.ext.open_outcomes.is_empty() {
            OpenOutcome::Opened
        } else {
            self.ext.open_outcomes.remove(0)
        };
        let status = match outcome {
            OpenOutcome::Failed(status) => status,
            OpenOutcome::Opened | OpenOutcome::OtherDevice => 0,
        };
        self.call(format!("WdfIoTargetOpen(source)={}", st(status)));
        if status == 0
            && let Some(during) = self.ext.during_open.take()
        {
            during(self);
        }
        outcome
    }

    fn published(&mut self) {
        self.call("SourceOpened".to_owned());
    }

    fn reopen(&mut self) -> NtStatus {
        let status = self.ext.reopen_status;
        self.call(format!("WdfIoTargetOpen(reopen)={}", st(status)));
        status
    }

    fn close_for_query_remove(&mut self) {
        self.call("WdfIoTargetCloseForQueryRemove".to_owned());
    }

    fn close(&mut self) {
        if let Some(before) = self.ext.before_close.take() {
            before(self);
        }
        self.call("WdfIoTargetClose".to_owned());
    }

    fn start_retry_timer(&mut self, due_time: i64) {
        self.call(format!("WdfTimerStart(source,{due_time})"));
    }
}

/// A `Col03` link of the trackpad.
pub const LINK: &str = "HID#VID_004C&PID_0265&Col03";

/// The vendor collection arrives and the source's work item runs: returns how many links it
/// tried.
pub fn source_arrives(m: &mut Bt, state: &DeviceState) -> usize {
    let units: Vec<u16> = LINK.encode_utf16().collect();
    assert!(m.ext.links.arrived(&units));
    open_source(m, state)
}

/// The vendor collection arrives and opens: the source is open.
pub fn source_opens(m: &mut Bt, state: &DeviceState) {
    assert_eq!(source_arrives(m, state), 1);
    assert!(state.source_open());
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

    fn get_feature_packet(&mut self, request: Upper) -> Option<GetFeaturePacket> {
        self.ext
            .features
            .get(&request)
            .map(|feature| GetFeaturePacket {
                report_id: feature.rid,
                report_buffer_len: feature.report_buffer_len(),
                report_buffer_present: !feature.null_report_buffer,
            })
    }

    fn write_feature_report(&mut self, request: Upper, report: &[u8]) -> bool {
        let feature = self
            .ext
            .features
            .get_mut(&request)
            .expect("the packet of a GET_FEATURE");
        if feature.null_report_buffer || report.len() > feature.rblen {
            return false;
        }
        // A buffer shorter than the report it declares cannot take it either.
        feature
            .buf
            .get_mut(..report.len())
            .map(|dst| dst.copy_from_slice(report))
            .is_some()
    }

    fn set_feature_packet(&mut self, request: Upper) -> Option<SetFeaturePacket> {
        self.ext.features.get(&request).map(|feature| {
            // The glue copies min(reportBufferLen, 2) bytes; the buffer holds them.
            let take = feature.rblen.min(SET_FEATURE_READ_LEN);
            let report = (!feature.null_report_buffer).then(|| {
                let mut prefix = [0; SET_FEATURE_READ_LEN];
                prefix[..take].copy_from_slice(&feature.buf[..take]);
                prefix
            });
            SetFeaturePacket {
                report_id: feature.rid,
                report_buffer_len: feature.report_buffer_len(),
                report,
            }
        })
    }

    fn string_request(&mut self, request: Upper) -> usize {
        self.call(format!("WdfRequestGetParameters(u{request})"));
        self.ext.string_request
    }

    fn with_source_strings<R>(&mut self, f: impl FnOnce(Option<&HidStrings>) -> R) -> R {
        self.call("WdfSpinLockAcquire(strings)".to_owned());
        let result = f(self.ext.strings.as_ref());
        self.call("WdfSpinLockRelease(strings)".to_owned());
        result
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

    fn create_source_target(&mut self) -> NtStatus {
        self.add_step("WdfIoTargetCreate")
    }

    fn create_source_work_item(&mut self) -> NtStatus {
        self.add_step("WdfWorkItemCreate(source)")
    }

    fn create_source_retry_timer(&mut self) -> NtStatus {
        self.add_step("WdfTimerCreate(source)")
    }
}

/// The calls of `AddDevice` that create the data source's objects (not in C).
pub const SOURCE_OBJECTS: [&str; 3] = [
    "WdfIoTargetCreate",
    "WdfWorkItemCreate(source)",
    "WdfTimerCreate(source)",
];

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

/// The strings of a data source (test values, not a real device's).
pub fn hid_strings(manufacturer: &str, product: &str, serial_number: &str) -> HidStrings {
    let utf16 = |text: &str| {
        let mut units = [0; MAX_STRING_UNITS];
        for (unit, code) in units.iter_mut().zip(text.encode_utf16()) {
            *unit = code;
        }
        Utf16::from_buffer(&units)
    };
    HidStrings {
        manufacturer: utf16(manufacturer),
        product: utf16(product),
        serial_number: utf16(serial_number),
    }
}
