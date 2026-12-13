//! Every interleaving of the callbacks that use the power word, from two starts: configured, and
//! not yet configured with `SelfManagedIoInit`/`Restart` about to run.
//!
//! Each callback is the sequence of its word operations, as `bluetooth::io` runs them; a send that
//! returns lets every other callback run before `finish_mode_switch`. A send fails at most once per
//! run, so the recovery timer it starts ends. The timer and the work item a step starts become new
//! callbacks: one queued instance of each at a time, as `WdfTimerStart` and `WdfWorkItemEnqueue`
//! keep it, while instances already running go on. `D0Exit` and the closing of the source stop the
//! queued timer without waiting: it is dropped, or it runs anyway.
//!
//! The search visits every reachable state once and checks:
//! - at most one caller holds the claim, and the word's `SENDING` says whether one does;
//! - a configured device is in D0 with its source open;
//! - a switch marks the device configured, or asks for the recovery timer, only when no `D0Exit`
//!   and no closing of the source came after its claim;
//! - when every callback has returned, a device in D0 with its source open is configured and no
//!   request is left in the word.
//!
//! How many switches are sent is not checked.

extern crate std;

use super::*;
use std::collections::HashSet;
use std::vec;
use std::vec::Vec;

/// One operation on the word, as a callback runs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Op {
    /// `D0Exit`: `leave_d0`, then the timer stop.
    LeaveD0,
    /// `D0Entry`.
    EnterD0,
    /// `source_query_remove`: `query_remove_source`, then the timer stop.
    QueryRemove,
    /// `source_remove_complete` after `QueryRemove` and the close: `end_query_remove(false)`.
    EndRemoval,
    /// `open_source`: `begin_source_open`.
    BeginOpen,
    /// `open_source`: `finish_source_open` of the ticket of its `BeginOpen`.
    FinishOpen,
    /// `source_remove_canceled` after a reopening: `end_query_remove`, then the work item.
    EndQueryRemove,
    /// A report other than the multitouch report: `request_mode_switch`, then the work item.
    RequestSwitch,
    /// `issue_lower_read`: the word, read once before the read.
    Load,
    /// `issue_lower_read` after a failed create or send: `unconfigure`, then maybe the timer.
    Unconfigure,
    /// `switch_mode` of a [`SwitchCaller::Configure`] caller.
    BeginConfigure,
    /// `switch_mode` of the recovery work item.
    BeginWorkItem,
    /// The return of the send, then `finish_mode_switch` and the timer or work item it asks for.
    Finish,
}

/// A callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Program {
    /// `SelfManagedIoInit`/`Restart` in D0 with the source open.
    Restart,
    /// `D0Exit`, `D0Entry`, `SelfManagedIoRestart`.
    PowerCycle,
    /// `D0Exit` only.
    D0Exit,
    /// `source_query_remove` only.
    SourceClose,
    /// `source_remove_complete`, then `open_source`.
    SourceCycle,
    /// `source_query_remove`, then `source_remove_canceled` (the removal was cancelled).
    SourceReopen,
    /// A lower read that completed with another report.
    OtherReport,
    /// A lower read that could not be created or sent.
    ReadFailure,
    /// The recovery timer.
    Timer,
    /// The recovery work item.
    WorkItem,
}

impl Program {
    const fn ops(self) -> &'static [Op] {
        match self {
            Self::Restart | Self::Timer => &[Op::BeginConfigure, Op::Finish],
            Self::PowerCycle => &[Op::LeaveD0, Op::EnterD0, Op::BeginConfigure, Op::Finish],
            Self::D0Exit => &[Op::LeaveD0],
            Self::SourceClose => &[Op::QueryRemove],
            Self::SourceCycle => &[
                Op::QueryRemove,
                Op::EndRemoval,
                Op::BeginOpen,
                Op::FinishOpen,
                Op::BeginConfigure,
                Op::Finish,
            ],
            Self::SourceReopen => &[Op::QueryRemove, Op::EndQueryRemove],
            Self::OtherReport => &[Op::RequestSwitch],
            Self::ReadFailure => &[Op::Load, Op::Unconfigure],
            Self::WorkItem => &[Op::BeginWorkItem, Op::Finish],
        }
    }
}

/// The claim a callback holds: its ticket, and how many times the device had left D0 or closed its
/// source when it was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Held {
    state: u32,
    configure: bool,
    leaves: u8,
}

/// A running callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Callback {
    program: Program,
    /// The index of its next operation.
    next: usize,
    held: Option<Held>,
    /// The word of its `Load`, or the generation of its `BeginOpen`.
    seen: u32,
}

impl Callback {
    const fn new(program: Program) -> Self {
        Self {
            program,
            next: 0,
            held: None,
            seen: 0,
        }
    }

    /// Queued and not started: a timer stop can still drop it.
    fn queued(self, program: Program) -> bool {
        self.program == program && self.next == 0
    }
}

/// What the search came across, so that a search that misses a case fails.
#[derive(Debug, Default)]
struct Seen {
    states: usize,
    quiescent: usize,
    busy: usize,
    again: usize,
    late_finishes: usize,
    retries: usize,
    reruns: usize,
    timers_dropped: usize,
}

/// A state of the search.
#[derive(Clone, Debug)]
struct World {
    word: u32,
    /// `D0Exit`s and source closings so far.
    leaves: u8,
    /// Sends that may still fail.
    failures: u8,
    callbacks: Vec<Callback>,
    /// The operations that led here first, for the messages (not part of the state).
    trace: Vec<(Program, Op)>,
}

impl PartialEq for World {
    fn eq(&self, other: &Self) -> bool {
        (self.word, self.leaves, self.failures, &self.callbacks)
            == (other.word, other.leaves, other.failures, &other.callbacks)
    }
}

impl Eq for World {}

impl core::hash::Hash for World {
    fn hash<S: core::hash::Hasher>(&self, state: &mut S) {
        (self.word, self.leaves, self.failures, &self.callbacks).hash(state);
    }
}

impl World {
    fn new(initial: u32, programs: &[Program]) -> Self {
        let mut world = Self {
            word: initial,
            leaves: 0,
            failures: 1,
            callbacks: programs.iter().copied().map(Callback::new).collect(),
            trace: Vec::new(),
        };
        world.callbacks.sort_unstable();
        world
    }

    /// How many callbacks hold the claim.
    fn holders(&self) -> usize {
        self.callbacks.iter().filter(|c| c.held.is_some()).count()
    }

    /// Queues `program`, unless an instance is queued already.
    fn queue(&mut self, program: Program) {
        if !self.callbacks.iter().any(|c| c.queued(program)) {
            self.callbacks.push(Callback::new(program));
        }
    }

    /// The timer stop of `D0Exit` and of the closing of the source: the worlds where the queued
    /// timer was dropped, and where it runs anyway.
    fn stop_timer(self, seen: &mut Seen) -> Vec<Self> {
        let Some(index) = self.callbacks.iter().position(|c| c.queued(Program::Timer)) else {
            return vec![self];
        };
        let mut dropped = self.clone();
        let _timer = dropped.callbacks.remove(index);
        seen.timers_dropped += 1;
        vec![dropped, self]
    }

    /// The worlds after callback `index` runs its next operation.
    fn step(&self, index: usize, seen: &mut Seen) -> Vec<Self> {
        let mut world = self.clone();
        let mut callback = world.callbacks.remove(index);
        let op = callback.program.ops()[callback.next];
        callback.next += 1;
        world.trace.push((callback.program, op));
        let power = PowerState {
            word: AtomicU32::new(world.word),
            read_failures: FailureRun::new(),
            timed_out_run: FailureRun::new(),
        };
        let mut outcomes = vec![true];
        match op {
            Op::LeaveD0 | Op::QueryRemove => {
                if op == Op::LeaveD0 {
                    power.leave_d0();
                } else {
                    power.query_remove_source();
                }
                world.leaves += 1;
                world.word = power.word.load(Ordering::SeqCst);
                world.resume(callback);
                return world.stop_timer(seen);
            }
            Op::EnterD0 => power.enter_d0(),
            Op::BeginOpen => {
                let opening = power.begin_source_open().expect("removed, so closed");
                callback.seen = opening.0;
            }
            Op::FinishOpen => {
                assert!(
                    power.finish_source_open(OpenTicket(callback.seen)),
                    "{self:?}"
                );
            }
            Op::EndQueryRemove => {
                assert!(power.end_query_remove(true), "{self:?}");
                world.queue(Program::WorkItem);
            }
            Op::EndRemoval => assert!(power.end_query_remove(false), "{self:?}"),
            Op::RequestSwitch => {
                power.request_mode_switch();
                world.queue(Program::WorkItem);
            }
            Op::Load => callback.seen = power.load().0,
            Op::Unconfigure => {
                if power.unconfigure(Power(callback.seen)) {
                    world.queue(Program::Timer);
                }
            }
            Op::BeginConfigure | Op::BeginWorkItem => {
                let caller = if op == Op::BeginConfigure {
                    SwitchCaller::Configure
                } else {
                    SwitchCaller::WorkItem
                };
                let holders = world.holders();
                let configured = world.word & CONFIGURED != 0;
                match power.begin_mode_switch(caller) {
                    SwitchStart::Send(ticket) => {
                        assert_eq!(holders, 0, "a second claim: {self:?}");
                        assert_eq!(ticket.configure, !configured, "{self:?}");
                        seen.again += usize::from(!ticket.configure);
                        callback.held = Some(Held {
                            state: ticket.state,
                            configure: ticket.configure,
                            leaves: world.leaves,
                        });
                    }
                    SwitchStart::Busy => {
                        assert_eq!(holders, 1, "busy without a claim: {self:?}");
                        seen.busy += 1;
                        callback.next = callback.program.ops().len();
                    }
                    SwitchStart::Configured => {
                        assert!(configured, "{self:?}");
                        callback.next = callback.program.ops().len();
                    }
                    SwitchStart::Idle => callback.next = callback.program.ops().len(),
                }
            }
            Op::Finish => {
                if world.failures > 0 {
                    outcomes.push(false);
                }
            }
        }
        let mut worlds = Vec::new();
        for succeeded in outcomes {
            let mut next = world.clone();
            let mut resumed = callback;
            let power = PowerState {
                word: AtomicU32::new(power.word.load(Ordering::SeqCst)),
                read_failures: FailureRun::new(),
                timed_out_run: FailureRun::new(),
            };
            if op == Op::Finish {
                let held = resumed.held.take().unwrap();
                let ticket = SwitchTicket {
                    state: held.state,
                    configure: held.configure,
                };
                let finished = power.finish_mode_switch(ticket, succeeded);
                let current = held.leaves == next.leaves;
                seen.late_finishes += usize::from(!current);
                if finished.configured {
                    assert!(current && held.configure && succeeded, "{self:?}");
                    assert!(power.load().configured(), "{self:?}");
                }
                if finished.retry {
                    assert!(current && held.configure && !succeeded, "{self:?}");
                    seen.retries += 1;
                    next.queue(Program::Timer);
                }
                if finished.rerun {
                    seen.reruns += 1;
                    next.queue(Program::WorkItem);
                }
                next.failures -= u8::from(!succeeded);
            }
            next.word = power.word.load(Ordering::SeqCst);
            next.resume(resumed);
            worlds.push(next);
        }
        worlds
    }

    /// Puts `callback` back, unless it has returned, in the order that makes equal states equal.
    fn resume(&mut self, callback: Callback) {
        if callback.next < callback.program.ops().len() {
            self.callbacks.push(callback);
        }
        self.callbacks.sort_unstable();
    }

    /// The invariants of every state.
    fn check(&self) {
        assert!(self.holders() <= 1, "{self:?}");
        assert_eq!(
            self.word & SENDING != 0,
            self.holders() == 1,
            "the claim and SENDING: {self:?}"
        );
        if self.word & CONFIGURED != 0 {
            assert!(self.ready(), "{self:?}");
        }
    }

    /// In D0 with the source open.
    fn ready(&self) -> bool {
        Power(self.word).in_d0() && Power(self.word).source_open()
    }

    /// The invariants once every callback has returned.
    fn check_quiescent(&self) {
        if self.ready() {
            assert!(self.word & CONFIGURED != 0, "left unconfigured: {self:?}");
            assert_eq!(
                self.word & (SWITCH_WANTED | CONFIGURE_WANTED),
                0,
                "a request left: {self:?}"
            );
        }
    }
}

/// Visits every state reachable from `word` with `programs` running.
fn search(word: u32, programs: &[Program], seen: &mut Seen) {
    let mut visited = HashSet::new();
    let mut stack = vec![World::new(word, programs)];
    while let Some(world) = stack.pop() {
        if !visited.insert(world.clone()) {
            continue;
        }
        world.check();
        seen.states += 1;
        if world.callbacks.is_empty() {
            world.check_quiescent();
            seen.quiescent += 1;
        }
        for index in 0..world.callbacks.len() {
            stack.extend(world.step(index, seen));
        }
    }
}

/// The word of a device in D0 with its source open, configured or not.
fn start(configured: bool) -> u32 {
    let state = ready();
    if configured {
        let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
        assert!(state.finish_mode_switch(claimed, true).configured);
    }
    state.word.load(Ordering::SeqCst)
}

/// Every set of up to two of the callbacks that can run at any time.
fn others() -> Vec<Vec<Program>> {
    let any = [
        Program::OtherReport,
        Program::ReadFailure,
        Program::Timer,
        Program::WorkItem,
    ];
    let mut sets = vec![Vec::new()];
    for (i, &first) in any.iter().enumerate() {
        sets.push(vec![first]);
        for &second in &any[i..] {
            sets.push(vec![first, second]);
        }
    }
    sets
}

#[test]
fn every_interleaving_of_the_power_callbacks_keeps_the_word_consistent() {
    let mut seen = Seen::default();
    for configured in [true, false] {
        let pnp: &[Option<Program>] = if configured {
            &[None, Some(Program::PowerCycle), Some(Program::D0Exit)]
        } else {
            &[
                Some(Program::Restart),
                Some(Program::PowerCycle),
                Some(Program::D0Exit),
            ]
        };
        for &pnp in pnp {
            for source in [
                None,
                Some(Program::SourceClose),
                Some(Program::SourceCycle),
                Some(Program::SourceReopen),
            ] {
                for others in others() {
                    let mut programs = others;
                    programs.extend(pnp);
                    programs.extend(source);
                    search(start(configured), &programs, &mut seen);
                }
            }
        }
    }
    for (count, what) in [
        (seen.busy, "busy"),
        (seen.again, "a switch to a configured device"),
        (seen.late_finishes, "a finish after a leave"),
        (seen.retries, "a retry"),
        (seen.reruns, "a rerun"),
        (seen.timers_dropped, "a dropped timer"),
        (seen.quiescent, "a quiescent state"),
    ] {
        assert!(count > 0, "the search never reached {what}");
    }
}

/// The reopening after a cancelled removal makes the source open and asks the work item to
/// configure the device in one step, so a caller that configures the device first (here the
/// recovery timer, which the query-remove did not stop in time) answers the request with its claim.
/// The work item then finds the device configured and no request left. (Before, the source opened
/// and the request followed in a second step, which could leave the request on a configured
/// device; a later `unconfigure` then let the work item configure it without waiting for the
/// recovery timer.)
#[test]
fn a_reopened_source_leaves_no_request_on_a_configured_device() {
    let state = ready();
    let claimed = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(claimed, true).configured);
    state.query_remove_source();
    assert!(state.end_query_remove(true));
    let timer = ticket(state.begin_mode_switch(SwitchCaller::Configure));
    assert!(state.finish_mode_switch(timer, true).configured);
    assert_eq!(state.word.load(Ordering::SeqCst) & CONFIGURE_WANTED, 0);
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Configured
    );
    let seen = state.load();
    assert!(state.unconfigure(seen));
    assert_eq!(
        state.begin_mode_switch(SwitchCaller::WorkItem),
        SwitchStart::Idle,
        "the recovery timer configures it"
    );
}
