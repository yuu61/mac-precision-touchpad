//! Every interleaving of two reads and up to two suspends, against what the module documents: what
//! `complete_send`, `finish` and `suspend` answer, how often a read is cancelled, and that every
//! slot is released once.

extern crate std;

use super::*;
use std::format;
use std::vec;
use std::vec::Vec;

/// One step of a read's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// `prepare`, before `WdfRequestSend`.
    Prepare,
    /// `complete_send` with the result of `WdfRequestSend`.
    Send(bool),
    /// The completion routine's `finish`.
    Finish,
}

/// The lives of a read: completed after the send returned, completed inside the send, not sent.
const LIVES: [&[Step]; 3] = [
    &[Step::Prepare, Step::Send(true), Step::Finish],
    &[Step::Prepare, Step::Finish, Step::Send(true)],
    &[Step::Prepare, Step::Send(false)],
];

/// The actor index of the suspends in a schedule; the reads are 0 and 1.
const SUSPEND: usize = 2;

/// Every order in which sequences of these lengths can take their steps: one actor index per step.
fn interleavings(lengths: &[usize]) -> Vec<Vec<usize>> {
    fn walk(
        lengths: &[usize],
        taken: &mut [usize],
        order: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) {
        let mut done = true;
        for actor in 0..lengths.len() {
            if taken[actor] < lengths[actor] {
                done = false;
                taken[actor] += 1;
                order.push(actor);
                walk(lengths, taken, order, out);
                let _last = order.pop();
                taken[actor] -= 1;
            }
        }
        if done {
            out.push(order.clone());
        }
    }
    let mut out = Vec::new();
    walk(
        lengths,
        &mut vec![0; lengths.len()],
        &mut Vec::new(),
        &mut out,
    );
    out
}

/// The number of interleavings of sequences of these lengths.
fn multinomial(lengths: &[usize]) -> usize {
    let factorial = |n: usize| (1..=n).product::<usize>();
    factorial(lengths.iter().sum()) / lengths.iter().map(|&n| factorial(n)).product::<usize>()
}

/// The time (index in `schedule`) of the `step`-th step of `actor`.
fn time_of(schedule: &[usize], actor: usize, step: usize) -> usize {
    schedule
        .iter()
        .enumerate()
        .filter(|&(_, &a)| a == actor)
        .nth(step)
        .map(|(time, _)| time)
        .unwrap()
}

/// What happened to one read in a run, with the time of each step (its index in the schedule).
#[derive(Debug, Default)]
struct Read {
    prepared: Option<(usize, ReadTicket)>,
    sent: Option<(usize, bool, PostSendAction)>,
    finished: Option<(usize, LowerReadOrigin)>,
    /// The suspends that handed the read out for cancelling.
    handed_out: usize,
}

/// Runs `schedule` with the reads' `handles`, and returns both reads and the times of the suspends.
fn run(lives: [&[Step]; 2], handles: [u32; 2], schedule: &[usize]) -> ([Read; 2], Vec<usize>) {
    let mut tracker = ReadTracker::<u32, 2>::new();
    let mut reads = [Read::default(), Read::default()];
    let mut next = [0_usize; 2];
    let mut suspends = Vec::new();
    for (time, &actor) in schedule.iter().enumerate() {
        if actor == SUSPEND {
            suspends.push(time);
            for handed in tracker.suspend().iter() {
                // With a reused handle, the read prepared last holds it.
                let owner = (0..2)
                    .filter(|&r| handles[r] == handed && reads[r].prepared.is_some())
                    .max_by_key(|&r| reads[r].prepared.map(|(at, _)| at))
                    .unwrap();
                reads[owner].handed_out += 1;
            }
            continue;
        }
        let read = &mut reads[actor];
        let handle = handles[actor];
        match lives[actor][next[actor]] {
            Step::Prepare => {
                read.prepared = Some((time, tracker.prepare(handle).expect("a free slot")));
            }
            Step::Send(sent) => {
                let (_, ticket) = read.prepared.unwrap();
                read.sent = Some((time, sent, tracker.complete_send(handle, ticket, sent)));
            }
            Step::Finish => {
                let (_, ticket) = read.prepared.unwrap();
                read.finished = Some((time, tracker.finish(handle, ticket)));
            }
        }
        next[actor] += 1;
    }
    assert_eq!(tracker.in_flight(), 0);
    assert!(tracker.prepare(7).is_some() && tracker.prepare(8).is_some());
    assert_eq!(tracker.prepare(9), None, "every slot was released once");
    (reads, suspends)
}

/// Checks one read of a run against the module's contract.
fn check(read: &Read, suspends: &[usize], context: &str) {
    let between = |from: usize, to: usize| suspends.iter().any(|&u| from < u && u < to);
    let (prepared, _) = read.prepared.unwrap();
    let (send_time, sent, action) = read.sent.unwrap();
    let finish = read.finished.map(|(at, _)| at);
    let expected = if !sent {
        PostSendAction::DeleteUnsent
    } else if finish.is_some_and(|f| f < send_time) {
        PostSendAction::None
    } else if between(prepared, send_time) {
        PostSendAction::CancelSent
    } else {
        PostSendAction::None
    };
    assert_eq!(action, expected, "{context}: complete_send");
    if let Some((at, origin)) = read.finished {
        let expected = if between(prepared, at) {
            LowerReadOrigin::Stale
        } else {
            LowerReadOrigin::Current
        };
        assert_eq!(origin, expected, "{context}: finish");
    }
    let completed_after_send = finish.is_some_and(|f| send_time < f);
    let handed_out = completed_after_send
        && !between(prepared, send_time)
        && finish.is_some_and(|f| between(send_time, f));
    assert_eq!(
        read.handed_out,
        usize::from(handed_out),
        "{context}: handed out"
    );
    // A read is cancelled at most once, and only after its send succeeded.
    let cancels = read.handed_out + usize::from(action == PostSendAction::CancelSent);
    let cancelled = completed_after_send && finish.is_some_and(|f| between(prepared, f));
    assert_eq!(cancels, usize::from(cancelled), "{context}: cancels");
}

/// Runs every schedule of `first`, `second` and up to two suspends that `valid` accepts, with the
/// reads' `handles`, and checks both reads. Returns how many schedules ran.
fn run_all(handles: [u32; 2], valid: impl Fn([&[Step]; 2], &[usize]) -> bool) -> usize {
    let mut runs = 0_usize;
    for first in LIVES {
        for second in LIVES {
            for suspends in 0..=2 {
                for schedule in interleavings(&[first.len(), second.len(), suspends]) {
                    if !valid([first, second], &schedule) {
                        continue;
                    }
                    let (reads, at) = run([first, second], handles, &schedule);
                    for (index, read) in reads.iter().enumerate() {
                        check(
                            read,
                            &at,
                            &format!("read {index} of {schedule:?}, {handles:?}"),
                        );
                    }
                    runs += 1;
                }
            }
        }
    }
    runs
}

#[test]
fn the_enumeration_visits_every_order() {
    assert_eq!(interleavings(&[3, 3, 1]).len(), 140);
    assert_eq!(multinomial(&[3, 3, 1]), 140);
    assert_eq!(interleavings(&[2, 0]).len(), 1);
}

#[test]
fn every_order_of_send_completion_and_suspend_keeps_the_contract() {
    let expected: usize = LIVES
        .iter()
        .flat_map(|first| LIVES.iter().map(move |second| (first.len(), second.len())))
        .flat_map(|(a, b)| (0..=2).map(move |s| multinomial(&[a, b, s])))
        .sum();
    assert_eq!(run_all([1, 2], |_, _| true), expected);
}

/// The second read gets the handle of the first once the first released it (its completion deleted
/// it, or its failed send did): the first read's late `complete_send` must not touch the second
/// read's slot.
#[test]
fn a_reused_handle_keeps_the_contract() {
    let runs = run_all([1, 1], |[first, _], schedule| {
        let release = first
            .iter()
            .position(|&step| step == Step::Finish)
            .unwrap_or(1);
        time_of(schedule, 0, release) < time_of(schedule, 1, 0)
    });
    assert!(runs > 100, "{runs}");
}
