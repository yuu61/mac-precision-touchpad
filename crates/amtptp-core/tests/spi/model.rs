//! The SPI driver on the recording framework model: [`SpiIo`] for the model, and a device that runs
//! the driver's callbacks (`amtptp_core::spi::io`) from the fixtures' event notation.

#[path = "../support/framework.rs"]
pub mod framework;

use amtptp_core::hid::ioctl::{IOCTL_HID_GET_FEATURE, IOCTL_HID_READ_REPORT};
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_OVERFLOW, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SUCCESS,
};
use amtptp_core::io::pipeline::{CompletedRead, UpperReads as _};
use amtptp_core::spi::device::{
    APPLE_VENDOR_ID, DESIRED_REPORT_TYPE_VALUE_LEN, DeviceConfig, PARAMETERS_KEY_ACCESS,
    SharedDeviceConfig,
};
use amtptp_core::spi::io::{
    Dispatched, Escalation, ReadCompletion, SpiIo, d0_entry, d0_exit, dispatch_internal_ioctl,
    lower_read_completed, prepare_hardware, recovery_timer, self_managed_io_init_or_restart,
    self_managed_io_suspend,
};
use amtptp_core::spi::runtime::DeviceRuntime;
use amtptp_core::spi::session::{DeviceStatus, SpiSession};
use amtptp_core::spi::wire::{LOWER_ATTRIBUTES_IOCTL, LOWER_ATTRIBUTES_LEN, LOWER_READ_BUFFER_LEN};
use framework::requests::XferPacket;
use framework::{Model, Upper, st};

use super::common::{prefill, to_hex};

/// A one-shot timer: whether it is queued, and the due time of its last start.
#[derive(Debug, Default, Clone, Copy)]
pub struct Timer {
    pub armed: bool,
    pub due: i64,
}

impl Timer {
    /// `armed:due`, as the fixtures print the recovery timer.
    pub fn snapshot(self) -> String {
        format!("{}:{}", u8::from(self.armed), self.due)
    }
}

/// What the SPI driver adds to the framework model.
#[derive(Debug, Default)]
pub struct SpiFramework {
    pub recovery_timer: Timer,
    pub read_retry_timer: Timer,
    /// The status the lower driver completes the next mode switch to multitouch with.
    pub set_state_status: NtStatus,
    /// Every mode switch sent: `true` to multitouch, `false` back to mouse mode.
    pub mode_switches: Vec<bool>,
    /// Every `WdfDeviceSetFailed`, in order.
    pub failed: Vec<Escalation>,
    /// Runs once when a mode switch is sent, before it reaches the lower driver: another callback
    /// whose own switch gets there first.
    pub during_set_state: Option<fn(&mut Spi)>,
    /// How the lower driver answers `IOCTL_HID_GET_DEVICE_ATTRIBUTES`: the status and the 32 bytes.
    pub lower_attributes: (NtStatus, [u8; LOWER_ATTRIBUTES_LEN]),
    /// `DesiredReportType` in the fixtures' notation: `nokey` (the key does not open), `novalue`,
    /// `dword:N` and `binary4:N` (4 bytes), `qword:N` (8 bytes, too many for the 4-byte buffer).
    pub registry: String,
    /// What `WdfRequestGetStatus` returns for a `GET_STRING` whose send failed.
    pub forward_status: NtStatus,
    /// The `GET_STRING` requests the lower driver took, in order.
    pub forwarded: Vec<Upper>,
}

pub type Spi = Model<SpiFramework, SpiSession>;

impl SpiIo for Spi {
    fn start_recovery_timer(&mut self, due_time: i64) {
        self.ext.recovery_timer = Timer {
            armed: true,
            due: due_time,
        };
        self.call(format!("WdfTimerStart(recovery,{due_time})"));
    }

    fn stop_recovery_timer(&mut self) -> bool {
        let was_queued = self.ext.recovery_timer.armed;
        self.ext.recovery_timer.armed = false;
        self.call(format!("WdfTimerStop(recovery)={}", u8::from(was_queued)));
        was_queued
    }

    fn start_read_retry_timer(&mut self, due_time: i64) {
        self.ext.read_retry_timer = Timer {
            armed: true,
            due: due_time,
        };
        self.call(format!("WdfTimerStart(retry,{due_time})"));
    }

    fn stop_read_retry_timer(&mut self) -> bool {
        let was_queued = self.ext.read_retry_timer.armed;
        self.ext.read_retry_timer.armed = false;
        self.call(format!("WdfTimerStop(retry)={}", u8::from(was_queued)));
        was_queued
    }

    fn set_state(&mut self, enabled: bool) -> NtStatus {
        if let Some(during_set_state) = self.ext.during_set_state.take() {
            during_set_state(self);
        }
        self.ext.mode_switches.push(enabled);
        // The fixtures only fail the switch to multitouch.
        let status = if enabled {
            self.ext.set_state_status
        } else {
            0
        };
        self.call(format!(
            "WdfIoTargetSendInternalIoctlSynchronously(enabled={})={}",
            u8::from(enabled),
            st(status)
        ));
        status
    }

    fn fail_device(&mut self, reason: Escalation) {
        self.ext.failed.push(reason);
        self.call(format!("WdfDeviceSetFailed({reason:?})"));
    }

    fn query_lower_attributes(&mut self, attributes: &mut [u8; LOWER_ATTRIBUTES_LEN]) -> NtStatus {
        let (status, bytes) = self.ext.lower_attributes;
        *attributes = bytes;
        self.call(format!(
            "WdfIoTargetSendInternalIoctlSynchronously(ioctl={LOWER_ATTRIBUTES_IOCTL:08x},out={LOWER_ATTRIBUTES_LEN})={}",
            st(status)
        ));
        status
    }

    fn query_desired_report_type(
        &mut self,
        value: &mut [u8; DESIRED_REPORT_TYPE_VALUE_LEN],
    ) -> Option<NtStatus> {
        let open = |status| {
            format!(
                "WdfDriverOpenParametersRegistryKey(access=0x{PARAMETERS_KEY_ACCESS:08x})={}",
                st(status)
            )
        };
        let spec = self.ext.registry.clone();
        let status = match spec.split_once(':') {
            None if spec == "nokey" => {
                self.call(open(STATUS_OBJECT_NAME_NOT_FOUND));
                return None;
            }
            None if spec == "novalue" => STATUS_OBJECT_NAME_NOT_FOUND,
            Some(("dword" | "binary4", number)) => {
                let number: u32 = number.parse().expect("a 32-bit value");
                *value = number.to_le_bytes();
                STATUS_SUCCESS
            }
            Some(("qword", _)) => STATUS_BUFFER_OVERFLOW,
            _ => panic!("registry {spec}"),
        };
        self.call(open(STATUS_SUCCESS));
        self.call(format!(
            "WdfRegistryQueryValue(name=DesiredReportType,len={DESIRED_REPORT_TYPE_VALUE_LEN})={}",
            st(status)
        ));
        self.call("WdfRegistryClose".to_owned());
        Some(status)
    }

    fn forward_to_lower(&mut self, request: Upper) {
        self.call(format!(
            "WdfRequestFormatRequestUsingCurrentType(u{request})"
        ));
        let sent = !self.faults.send;
        self.call(format!(
            "WdfRequestSend(u{request},target=lower,opts(size=16,flags=0x8,timeout=0))={}",
            u8::from(sent)
        ));
        if sent {
            self.ext.forwarded.push(request);
        } else {
            let status = self.ext.forward_status;
            self.call(format!("WdfRequestGetStatus(u{request})={}", st(status)));
            self.complete_upper(request, status);
        }
    }
}

/// The 32 bytes of `HID_DEVICE_ATTRIBUTES` for `vid`, `pid` and `version`.
pub fn hid_attributes(vid: u16, pid: u16, version: u16) -> [u8; LOWER_ATTRIBUTES_LEN] {
    let mut lower = [0_u8; LOWER_ATTRIBUTES_LEN];
    lower[..4].copy_from_slice(&32_u32.to_le_bytes());
    lower[4..6].copy_from_slice(&vid.to_le_bytes());
    lower[6..8].copy_from_slice(&pid.to_le_bytes());
    lower[8..10].copy_from_slice(&version.to_le_bytes());
    lower
}

/// One SPI trackpad and its driver state.
pub struct Device {
    pub io: Spi,
    pub rt: DeviceRuntime,
    /// What `PrepareHardware` stores. The lower-read completion reads the trackpad from it, as the
    /// driver does.
    pub config: SharedDeviceConfig,
    /// The framework calls of the last [`Device::step`].
    pub calls: Vec<String>,
    /// What the last lower-read completion did.
    pub completion: Option<ReadCompletion>,
}

impl Device {
    /// A device of PID 0x0272 after `PrepareHardware` ([`Device::prepared`]).
    pub fn new() -> Self {
        Self::prepared(0x0272)
    }

    /// A device as the fixtures' harness brings it up: `PrepareHardware` with the lower attributes
    /// VID 05ac, `pid`, version 0x0102, and no `DesiredReportType`. It is in D3.
    pub fn prepared(pid: u16) -> Self {
        let mut dev = Self::unprepared();
        let lower = (STATUS_SUCCESS, hid_attributes(APPLE_VENDOR_ID, pid, 0x0102));
        let _config = dev
            .prepare_hardware(lower, "novalue")
            .unwrap_or_else(|status| panic!("{pid:04x} not prepared: {}", st(status)));
        dev.calls.clear();
        dev
    }

    /// A device context as `AddDevice` leaves it, before `PrepareHardware`.
    pub fn unprepared() -> Self {
        Self {
            io: Spi::new(SpiFramework::default()),
            rt: DeviceRuntime::new(),
            config: SharedDeviceConfig::new(),
            calls: Vec::new(),
            completion: None,
        }
    }

    pub fn hidq(&self) -> String {
        self.io.fw.parked_labels()
    }

    pub fn inflight(&self) -> String {
        self.io.fw.pending_labels()
    }

    pub fn timer(&self) -> String {
        self.io.ext.recovery_timer.snapshot()
    }

    /// The device's phase by its C name.
    pub fn status(&self) -> DeviceStatus {
        self.io.pipeline.session.status()
    }

    /// Mode switches to multitouch sent so far.
    pub fn mode_on_calls(&self) -> usize {
        self.io.ext.mode_switches.iter().filter(|on| **on).count()
    }

    /// `WdfRequestComplete(u<n>,<status>,info=<n>)` calls of the last step, in order.
    pub fn completions(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|call| call.starts_with("WdfRequestComplete("))
            .cloned()
            .collect()
    }

    /// The upper read the last step completed last.
    pub fn last_completed(&self) -> Option<String> {
        let last = self.completions().pop()?;
        let args = last.strip_prefix("WdfRequestComplete(")?;
        Some(args.split(',').next()?.to_owned())
    }

    /// `KeQueryPerformanceCounter` calls of the last step.
    pub fn qpc_calls(&self) -> usize {
        self.calls
            .iter()
            .filter(|call| call.as_str() == "KeQueryPerformanceCounter")
            .count()
    }

    /// The output buffer of upper read `label` (`u<n>`).
    pub fn output(&self, label: &str) -> String {
        to_hex(&self.io.fw.uppers[&number(label, 'u')].output)
    }

    /// `PrepareHardware` with a lower driver that answers the attributes request with `lower` and
    /// the registry `registry` ([`SpiFramework::registry`]).
    pub fn prepare_hardware(
        &mut self,
        lower: (NtStatus, [u8; LOWER_ATTRIBUTES_LEN]),
        registry: &str,
    ) -> Result<DeviceConfig, NtStatus> {
        self.io.ext.lower_attributes = lower;
        registry.clone_into(&mut self.io.ext.registry);
        let prepared = prepare_hardware(&mut self.io, &self.config, &self.rt);
        self.calls = self.io.take_calls();
        prepared
    }

    /// The lower driver completes lower read `l<read>` with `status`, `information` and the lookaside
    /// buffer `packet`, and its completion routine runs.
    pub fn complete_read(
        &mut self,
        read: u32,
        status: NtStatus,
        information: usize,
        packet: &[u8],
    ) -> ReadCompletion {
        let completion = self.lower_read_completed(read, status, information, packet);
        self.completion = Some(completion);
        self.calls = self.io.take_calls();
        completion
    }

    fn lower_read_completed(
        &mut self,
        read: u32,
        status: NtStatus,
        information: usize,
        packet: &[u8],
    ) -> ReadCompletion {
        let (memory, ticket) = self.io.complete_lower(read);
        lower_read_completed(
            &mut self.io,
            &self.rt,
            &self.config.trackpad_info(),
            CompletedRead {
                read,
                memory,
                ticket,
                status,
                information,
                packet,
            },
        )
    }

    /// Makes the framework calls of `wdf` (a record's `wdf` field) fail in the next step.
    pub fn inject(&mut self, wdf: &[(String, String)]) {
        for (function, status) in wdf {
            let failure = (status != "false").then(|| hex_status(status));
            match function.as_str() {
                "WdfRequestForwardToIoQueue" => self.io.faults.park = failure,
                "WdfRequestCreate" => self.io.faults.create = failure,
                "WdfMemoryCreateFromLookaside" => self.io.faults.memory = failure,
                "WdfIoTargetFormatRequestForInternalIoctl" => self.io.faults.format = failure,
                "WdfRequestSend" => self.io.faults.send = true,
                // The event's `lower_setfeature` argument carries the same status of the first;
                // the model's KMDF fails the others by the request's buffer.
                "WdfIoTargetSendInternalIoctlSynchronously"
                | "WdfRequestRetrieveOutputMemory"
                | "WdfRequestRetrieveOutputBuffer"
                | "WdfMemoryCopyFromBuffer" => {}
                other => panic!("no fault injection for {other}"),
            }
        }
    }

    /// The driver's dispatcher runs internal IOCTL `code` on upper request `request`, with the
    /// buffer lengths of the callback.
    pub fn ioctl(
        &mut self,
        request: Upper,
        code: u32,
        output_buffer_length: usize,
        input_buffer_length: usize,
    ) -> Dispatched {
        let dispatched = self.dispatch(request, code, output_buffer_length, input_buffer_length);
        self.io.faults = framework::Faults::default();
        self.calls = self.io.take_calls();
        dispatched
    }

    /// A feature request `code` (GET or SET) through the driver's dispatcher: `packet` behind its
    /// `UserBuffer` (`None`: NULL) and an IOCTL buffer of `length` bytes. Returns the request and
    /// the status it was completed with.
    pub fn feature(
        &mut self,
        code: u32,
        length: usize,
        packet: Option<XferPacket>,
    ) -> (Upper, NtStatus) {
        let request = self.io.new_feature_request(packet);
        let (output, input) = if code == IOCTL_HID_GET_FEATURE {
            (length, 0)
        } else {
            (0, length)
        };
        let _answered = self.ioctl(request, code, output, input);
        let status = self.io.fw.uppers[&request]
            .completed
            .expect("a feature request is completed");
        (request, status)
    }

    fn dispatch(
        &mut self,
        request: Upper,
        code: u32,
        output_buffer_length: usize,
        input_buffer_length: usize,
    ) -> Dispatched {
        dispatch_internal_ioctl(
            &mut self.io,
            &self.rt,
            &self.config.load(),
            request,
            output_buffer_length,
            input_buffer_length,
            code,
        )
    }

    /// Runs one event (fixture notation) with the framework failures of `wdf` (the record's `wdf`
    /// field) and returns the callback's `ret` field.
    pub fn step(&mut self, ev: &str, wdf: &[(String, String)]) -> String {
        let (name, args) = call(ev);
        self.inject(wdf);
        self.completion = None;
        let ret = match name {
            "D0Entry" => {
                d0_entry(&mut self.io, &self.rt);
                st(STATUS_SUCCESS)
            }
            "SelfManagedIoInit" | "SelfManagedIoRestart" => {
                self.io.ext.set_state_status = hex_status(arg(args, "lower_setfeature"));
                let _outcome = self_managed_io_init_or_restart(&mut self.io, &self.rt);
                st(STATUS_SUCCESS)
            }
            "TimerCallback" => {
                // The one-shot timer fired (or its callback was already queued when it was stopped).
                self.io.ext.recovery_timer.armed = false;
                self.io.ext.set_state_status = hex_status(arg(args, "lower_setfeature"));
                let _ran = recovery_timer(&mut self.io, &self.rt);
                "-".to_owned()
            }
            "READ_REPORT" => {
                let label = args.split(',').next().expect("label");
                let outlen: usize = arg(args, "outlen").parse().expect("outlen");
                let upper = self.io.new_upper(prefill(outlen));
                assert_eq!(format!("u{upper}"), label, "upper reads arrive in order");
                let dispatched = self.dispatch(upper, IOCTL_HID_READ_REPORT, outlen, 0);
                assert!(matches!(dispatched, Dispatched::Read(_)), "{dispatched:?}");
                "queued".to_owned()
            }
            "LowerReadComplete" => {
                let read = number(args.split(',').next().expect("label"), 'l');
                assert_eq!(arg(args, "pkt"), "pkt1");
                let information: usize = arg(args, "len").parse().expect("len");
                self.completion = Some(self.lower_read_completed(read, 0, information, &pkt1()));
                "-".to_owned()
            }
            "D0Exit" => {
                // KMDF calls SelfManagedIoSuspend before every D0Exit.
                let _suspended = self_managed_io_suspend(&mut self.io);
                let _exited = d0_exit(&mut self.io);
                st(STATUS_SUCCESS)
            }
            "FrameworkCancelsQueued" => {
                let cancelled = self.io.framework_cancels_parked().expect("a parked read");
                assert_eq!(format!("u{cancelled}"), args, "the oldest is cancelled");
                "-".to_owned()
            }
            other => panic!("event {other}"),
        };
        self.io.faults = framework::Faults::default();
        self.calls = self.io.take_calls();
        ret
    }
}

/// The `pkt1` lower buffer: n=1, click=1, X=100, Y=2000, Pressure=30, TouchMajor=800, TouchMinor=600.
pub fn pkt1() -> Vec<u8> {
    let mut b = vec![0_u8; LOWER_READ_BUFFER_LEN];
    b[0] = 2;
    b[1] = 1;
    b[30] = 1;
    let f = 46;
    b[f + 4..f + 6].copy_from_slice(&100_i16.to_le_bytes());
    b[f + 6..f + 8].copy_from_slice(&2000_i16.to_le_bytes());
    b[f + 18..f + 20].copy_from_slice(&800_i16.to_le_bytes());
    b[f + 20..f + 22].copy_from_slice(&600_i16.to_le_bytes());
    b[f + 26..f + 28].copy_from_slice(&30_i16.to_le_bytes());
    b
}

/// The report `pkt1` gives in a fresh reporting session (`ScanTime` 0).
pub const PKT1_REPORT: &str = "0503f2127a12000000000000000000000000000000000000000000000101";

/// `Name(args)` -> (`Name`, `args`).
pub fn call(ev: &str) -> (&str, &str) {
    let (name, rest) = ev.split_once('(').expect("event call");
    (name, rest.strip_suffix(')').expect("closing paren"))
}

fn arg<'a>(args: &'a str, key: &str) -> &'a str {
    args.split(',')
        .find_map(|a| a.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("arg {key} in {args}"))
}

fn hex_status(s: &str) -> NtStatus {
    u32::from_str_radix(s, 16).expect("status") as i32
}

/// `u3` -> 3.
fn number(label: &str, prefix: char) -> u32 {
    label
        .strip_prefix(prefix)
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("label {label}"))
}
