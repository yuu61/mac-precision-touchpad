//! A recording model of the framework behind the read pipeline (`amtptp_core::io::pipeline`).
//!
//! It implements the pipeline's traits the way a driver does, one framework call per method, and
//! records every call in order ([`Framework::calls`]). The tests drive the same functions the
//! drivers call, so what they check is the drivers' own order of calls.
//!
//! The model also holds the rules a driver must keep, and panics when one is broken: a request is
//! completed once and not while it is parked, a lower read is not deleted while it is pending or
//! twice, a cancel follows a reference taken under the lock, and nothing is done to a deleted read.
#![allow(
    dead_code,
    reason = "Each integration test target uses a different subset of the model"
)]

use std::collections::{BTreeMap, VecDeque};

use amtptp_core::hid::status::{NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_NO_MORE_ENTRIES};
use amtptp_core::io::pipeline::{
    Clock, Delivery, LockedIo, LockedReads, LowerReads, ReadPipeline, UpperReads,
};
use amtptp_core::io::read_tracker::ReadTicket;
use amtptp_core::io::requests::RequestOutput;

#[path = "requests.rs"]
pub mod requests;

use requests::XferPacket;

/// A lower read: `l<n>` in the call log.
pub type Read = u32;
/// The memory of a lower read: `m<n>`.
pub type Memory = u32;
/// An upper read: `u<n>`.
pub type Upper = u32;

/// `status` as the fixtures print it.
pub fn st(status: NtStatus) -> String {
    format!("{:08x}", status as u32)
}

/// An upper read from HIDCLASS.
#[derive(Debug, Clone)]
pub struct UpperRead {
    /// Its output buffer.
    pub output: Vec<u8>,
    /// `Information`.
    pub information: usize,
    /// The status it was completed with.
    pub completed: Option<NtStatus>,
}

/// Where a lower read is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowerState {
    /// Created, not sent.
    Created,
    /// Sent with this ticket; the lower driver has it.
    Pending(ReadTicket),
    /// Completed by the lower driver; its completion routine runs or has run.
    Completed,
    /// Deleted.
    Deleted,
}

/// A lower read the driver created.
#[derive(Debug, Clone)]
pub struct LowerRead {
    pub state: LowerState,
    pub memory: Option<Memory>,
    pub formatted: bool,
    pub completion_set: bool,
    /// References taken under the lock and not yet dropped by a cancel.
    pub references: u32,
    pub cancelled: bool,
}

/// What the driver can reach while it holds its pipeline lock.
#[derive(Debug)]
pub struct Framework {
    /// Every framework call, in order.
    pub calls: Vec<String>,
    /// The manual queue of parked upper reads.
    pub parked: VecDeque<Upper>,
    pub uppers: BTreeMap<Upper, UpperRead>,
    pub lowers: BTreeMap<Read, LowerRead>,
    /// `KeQueryPerformanceCounter` results.
    pub counter: i64,
    pub frequency: i64,
    /// `WdfRequestRetrieveOutputMemory` fails with this status.
    pub output_memory_fault: Option<NtStatus>,
    /// The packets of the feature requests; a request without one has a NULL `UserBuffer`.
    pub packets: BTreeMap<Upper, XferPacket>,
    /// How many times the driver read a packet (`WdfRequestWdmGetIrp`, then `Irp->UserBuffer`).
    pub packet_reads: usize,
    /// The pipeline lock is held.
    pub locked: bool,
}

impl Framework {
    fn new() -> Self {
        Self {
            calls: Vec::new(),
            parked: VecDeque::new(),
            uppers: BTreeMap::new(),
            lowers: BTreeMap::new(),
            counter: 10_000_000,
            frequency: 10_000_000,
            output_memory_fault: None,
            packets: BTreeMap::new(),
            packet_reads: 0,
            locked: false,
        }
    }

    fn call(&mut self, call: String) {
        self.calls.push(call);
    }

    fn lower(&mut self, read: Read) -> &mut LowerRead {
        let lower = self
            .lowers
            .get_mut(&read)
            .unwrap_or_else(|| panic!("l{read} was never created"));
        assert_ne!(lower.state, LowerState::Deleted, "l{read} is deleted");
        lower
    }

    fn upper(&mut self, upper: Upper) -> &mut UpperRead {
        self.uppers
            .get_mut(&upper)
            .unwrap_or_else(|| panic!("u{upper} does not exist"))
    }

    /// An upper read the driver still owes a completion.
    fn open_upper(&mut self, upper: Upper) -> &mut UpperRead {
        let read = self.upper(upper);
        assert!(read.completed.is_none(), "u{upper} is completed");
        read
    }

    /// A lower read that was created and not sent.
    fn unsent(&mut self, read: Read) -> &mut LowerRead {
        let lower = self.lower(read);
        assert_eq!(lower.state, LowerState::Created, "l{read} is not sent");
        lower
    }

    fn require_lock(&self, rule: &str) {
        assert!(self.locked, "{rule}");
    }

    /// The labels of the parked upper reads, oldest first (`-` when there are none).
    pub fn parked_labels(&self) -> String {
        list(self.parked.iter().map(|upper| format!("u{upper}")))
    }

    /// The labels of the lower reads the lower driver has, in creation order.
    pub fn pending_labels(&self) -> String {
        list(
            self.lowers
                .iter()
                .filter(|(_, lower)| matches!(lower.state, LowerState::Pending(_)))
                .map(|(read, _)| format!("l{read}")),
        )
    }
}

fn list(labels: impl Iterator<Item = String>) -> String {
    let labels: Vec<String> = labels.collect();
    if labels.is_empty() {
        "-".to_owned()
    } else {
        labels.join(",")
    }
}

impl Clock for Framework {
    fn query_performance_counter(&mut self) -> i64 {
        self.call("KeQueryPerformanceCounter".to_owned());
        self.counter
    }

    fn query_performance_frequency(&mut self) -> i64 {
        self.call("KeQueryPerformanceCounter".to_owned());
        self.frequency
    }
}

impl LockedIo for Framework {
    fn retrieve_parked_read(&mut self) -> Result<Upper, NtStatus> {
        self.require_lock("the manual queue is only read under the lock");
        if let Some(upper) = self.parked.pop_front() {
            self.call(format!("WdfIoQueueRetrieveNextRequest=u{upper}"));
            Ok(upper)
        } else {
            self.call(format!(
                "WdfIoQueueRetrieveNextRequest={}",
                st(STATUS_NO_MORE_ENTRIES)
            ));
            Err(STATUS_NO_MORE_ENTRIES)
        }
    }
}

impl RequestOutput for Framework {
    type Request = Upper;
    type Memory = Upper;

    fn retrieve_output_memory(&mut self, request: Upper) -> Result<Upper, NtStatus> {
        let fault = self.output_memory_fault;
        let read = self.open_upper(request);
        let status = fault.or_else(|| read.output.is_empty().then_some(STATUS_BUFFER_TOO_SMALL));
        self.call(format!(
            "WdfRequestRetrieveOutputMemory(u{request})={}",
            st(status.unwrap_or(0))
        ));
        status.map_or(Ok(request), Err)
    }

    fn copy_to_memory(&mut self, memory: Upper, bytes: &[u8]) -> NtStatus {
        let read = self.open_upper(memory);
        let status = match read.output.get_mut(..bytes.len()) {
            Some(destination) => {
                destination.copy_from_slice(bytes);
                0
            }
            None => STATUS_BUFFER_TOO_SMALL,
        };
        self.call(format!(
            "WdfMemoryCopyFromBuffer(u{memory},len={})={}",
            bytes.len(),
            st(status)
        ));
        status
    }

    fn set_information(&mut self, request: Upper, information: usize) {
        self.open_upper(request).information = information;
        self.call(format!(
            "WdfRequestSetInformation(u{request},{information})"
        ));
    }
}

impl LockedReads for Framework {
    type Read = Read;

    fn reference_read(&mut self, read: Read) {
        self.require_lock("a read is referenced under the lock");
        self.lower(read).references += 1;
        self.call(format!("WdfObjectReference(l{read})"));
    }

    fn parked_read_count(&mut self) -> usize {
        self.require_lock("the parked reads are counted under the lock");
        let parked = self.parked.len();
        self.call(format!("WdfIoQueueGetState={parked}"));
        parked
    }
}

/// Framework calls that fail when the driver makes them.
#[derive(Debug, Default, Clone)]
pub struct Faults {
    /// `WdfRequestForwardToIoQueue`.
    pub park: Option<NtStatus>,
    /// `WdfRequestCreate`.
    pub create: Option<NtStatus>,
    /// `WdfMemoryCreateFromLookaside`.
    pub memory: Option<NtStatus>,
    /// The format call.
    pub format: Option<NtStatus>,
    /// `WdfRequestSend` returns `FALSE`.
    pub send: bool,
}

/// The framework as one device's driver sees it. `X` is what a transport adds (timers, its
/// device).
#[derive(Debug)]
pub struct Model<X, S = ()> {
    pub fw: Framework,
    pub pipeline: ReadPipeline<Read, Upper, S>,
    pub faults: Faults,
    /// The name of the format call in the log.
    pub format_call: &'static str,
    /// Runs inside the format call: another callback that gets there before the read is sent (the
    /// lower device going away).
    pub during_format: Option<fn(&mut Self)>,
    /// Runs inside `WdfRequestSend`, after the send succeeded: another callback that gets there
    /// before the sender continues (a suspend, or the read's completion).
    pub during_send: Option<fn(&mut Self, Read, Memory, ReadTicket)>,
    /// Runs once when a callback is about to take the pipeline lock: another callback that gets
    /// there first.
    pub before_lock: Option<fn(&mut Self)>,
    pub ext: X,
    /// Every memory object created, and whether it was deleted.
    pub memories: BTreeMap<Memory, bool>,
    pub next_read: Read,
    pub next_memory: Memory,
    pub next_upper: Upper,
}

impl<X, S> Model<X, S> {
    pub fn new(ext: X) -> Self
    where
        S: Default,
    {
        Self {
            fw: Framework::new(),
            pipeline: ReadPipeline::default(),
            faults: Faults::default(),
            format_call: "WdfIoTargetFormatRequestForInternalIoctl",
            during_format: None,
            during_send: None,
            before_lock: None,
            ext,
            memories: BTreeMap::new(),
            next_read: 1,
            next_memory: 1,
            next_upper: 1,
        }
    }

    pub fn call(&mut self, call: String) {
        self.fw.call(call);
    }

    /// The calls made since the last `take_calls`.
    pub fn take_calls(&mut self) -> Vec<String> {
        core::mem::take(&mut self.fw.calls)
    }

    /// A new upper read with an output buffer of `output`. The test passes its handle to the
    /// driver's dispatch function.
    pub fn new_upper(&mut self, output: Vec<u8>) -> Upper {
        let upper = self.next_upper;
        self.next_upper += 1;
        self.fw.uppers.insert(
            upper,
            UpperRead {
                output,
                information: 0,
                completed: None,
            },
        );
        upper
    }

    /// A new feature request: `packet` behind its `UserBuffer` (`None`: NULL).
    pub fn new_feature_request(&mut self, packet: Option<XferPacket>) -> Upper {
        let request = self.new_upper(Vec::new());
        if let Some(packet) = packet {
            self.fw.packets.insert(request, packet);
        }
        request
    }

    /// `reportBuffer` of the packet of `request` as it is now.
    pub fn report_buffer(&self, request: Upper) -> Option<&[u8]> {
        self.fw.packets.get(&request)?.report_buffer.as_deref()
    }

    /// The packet of `request`, read through `Irp->UserBuffer` (a getter: counted in
    /// [`Framework::packet_reads`], not logged).
    fn read_packet(&mut self, request: Upper) -> Option<&XferPacket> {
        self.fw.packet_reads += 1;
        self.fw.packets.get(&request)
    }

    /// The lower driver completes pending read `read`: returns what its completion routine gets.
    pub fn complete_lower(&mut self, read: Read) -> (Memory, ReadTicket) {
        let lower = self.fw.lower(read);
        let LowerState::Pending(ticket) = lower.state else {
            panic!("l{read} is not pending");
        };
        lower.state = LowerState::Completed;
        (lower.memory.expect("a sent read has memory"), ticket)
    }

    /// The framework cancels the oldest parked upper read (its originator gave up).
    pub fn framework_cancels_parked(&mut self) -> Option<Upper> {
        self.fw.parked.pop_front()
    }

    /// The reads the driver cancelled, in creation order.
    pub fn cancelled_labels(&self) -> String {
        list(
            self.fw
                .lowers
                .iter()
                .filter(|(_, lower)| lower.cancelled)
                .map(|(read, _)| format!("l{read}")),
        )
    }
}

impl<X, S> Clock for Model<X, S> {
    fn query_performance_counter(&mut self) -> i64 {
        self.fw.query_performance_counter()
    }

    fn query_performance_frequency(&mut self) -> i64 {
        self.fw.query_performance_frequency()
    }
}

impl<X, S> UpperReads for Model<X, S> {
    type Upper = Upper;
    type Locked = Framework;

    fn park_read(&mut self, upper: Upper) -> NtStatus {
        let status = self.faults.park.unwrap_or(0);
        let _owed = self.fw.open_upper(upper);
        if status == 0 {
            self.fw.parked.push_back(upper);
        }
        self.call(format!(
            "WdfRequestForwardToIoQueue(u{upper})={}",
            st(status)
        ));
        status
    }

    fn complete_upper(&mut self, upper: Upper, status: NtStatus) {
        assert!(
            !self.fw.parked.contains(&upper),
            "u{upper} is completed while the queue owns it"
        );
        let read = self.fw.upper(upper);
        assert!(read.completed.is_none(), "u{upper} is completed twice");
        read.completed = Some(status);
        let information = read.information;
        self.call(format!(
            "WdfRequestComplete(u{upper},{},info={information})",
            st(status)
        ));
    }

    fn with_delivery<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut Framework, &mut Delivery<Upper>) -> T,
    {
        self.with_pipeline(|locked, pipeline| f(locked, &mut pipeline.delivery))
    }
}

impl<X, S> LowerReads for Model<X, S> {
    type Target = ();
    type Read = Read;
    type Memory = Memory;
    type LockedReads = Framework;
    type Session = S;

    fn create_read(&mut self, (): ()) -> Result<Read, NtStatus> {
        if let Some(status) = self.faults.create {
            self.call(format!("WdfRequestCreate={}", st(status)));
            return Err(status);
        }
        let read = self.next_read;
        self.next_read += 1;
        self.fw.lowers.insert(
            read,
            LowerRead {
                state: LowerState::Created,
                memory: None,
                formatted: false,
                completion_set: false,
                references: 0,
                cancelled: false,
            },
        );
        self.call(format!("WdfRequestCreate=l{read}"));
        Ok(read)
    }

    fn create_read_memory(&mut self, read: Read) -> Result<Memory, NtStatus> {
        let _unsent = self.fw.unsent(read);
        if let Some(status) = self.faults.memory {
            self.call(format!("WdfMemoryCreateFromLookaside={}", st(status)));
            return Err(status);
        }
        let memory = self.next_memory;
        self.next_memory += 1;
        self.memories.insert(memory, false);
        self.call(format!("WdfMemoryCreateFromLookaside=m{memory}"));
        Ok(memory)
    }

    fn format_read(&mut self, (): (), read: Read, memory: Memory) -> NtStatus {
        if let Some(during_format) = self.during_format {
            during_format(self);
        }
        let status = self.faults.format.unwrap_or(0);
        let lower = self.fw.unsent(read);
        lower.memory = Some(memory);
        lower.formatted = status == 0;
        let name = self.format_call;
        self.call(format!("{name}(l{read},m{memory})={}", st(status)));
        status
    }

    fn set_read_completion(&mut self, read: Read, memory: Memory) {
        let lower = self.fw.unsent(read);
        assert_eq!(lower.memory, Some(memory));
        lower.completion_set = true;
        self.call(format!("WdfRequestSetCompletionRoutine(l{read})"));
    }

    fn send_read(&mut self, (): (), read: Read, ticket: ReadTicket) -> bool {
        assert!(!self.fw.locked, "a read is sent outside the lock");
        let sent = !self.faults.send;
        let lower = self.fw.unsent(read);
        assert!(lower.formatted && lower.completion_set, "l{read} is ready");
        let memory = lower.memory.expect("a formatted read has memory");
        if sent {
            lower.state = LowerState::Pending(ticket);
        }
        self.call(format!("WdfRequestSend(l{read})={}", u8::from(sent)));
        if sent && let Some(during_send) = self.during_send {
            during_send(self, read, memory, ticket);
        }
        sent
    }

    fn cancel_read(&mut self, read: Read) {
        assert!(!self.fw.locked, "a read is cancelled outside the lock");
        // A referenced read may be cancelled after its completion deleted it.
        let lower = self
            .fw
            .lowers
            .get_mut(&read)
            .unwrap_or_else(|| panic!("l{read} was never created"));
        assert!(
            lower.references > 0,
            "l{read} is cancelled without a reference"
        );
        assert_ne!(lower.state, LowerState::Created, "l{read} was never sent");
        lower.references -= 1;
        lower.cancelled = true;
        self.call(format!("WdfRequestCancelSentRequest(l{read})"));
    }

    fn delete_read(&mut self, read: Read) {
        let lower = self.fw.lower(read);
        assert!(
            !matches!(lower.state, LowerState::Pending(_)),
            "l{read} is deleted while pending"
        );
        lower.state = LowerState::Deleted;
        self.call(format!("WdfObjectDelete(l{read})"));
    }

    fn delete_read_memory(&mut self, memory: Memory) {
        let deleted = self
            .memories
            .get_mut(&memory)
            .unwrap_or_else(|| panic!("m{memory} was never created"));
        assert!(!*deleted, "m{memory} is deleted twice");
        *deleted = true;
        let pending = self.fw.lowers.iter().any(|(_, lower)| {
            lower.memory == Some(memory) && matches!(lower.state, LowerState::Pending(_))
        });
        assert!(!pending, "m{memory} is deleted while its read is pending");
        self.call(format!("WdfObjectDelete(m{memory})"));
    }

    fn with_pipeline<T, F>(&mut self, f: F) -> T
    where
        F: FnOnce(&mut Framework, &mut ReadPipeline<Read, Upper, S>) -> T,
    {
        if let Some(before_lock) = self.before_lock.take() {
            before_lock(self);
        }
        assert!(!self.fw.locked, "the pipeline lock is not recursive");
        self.fw.locked = true;
        let result = f(&mut self.fw, &mut self.pipeline);
        self.fw.locked = false;
        result
    }
}
