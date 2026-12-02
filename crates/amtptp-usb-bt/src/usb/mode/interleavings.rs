//! Every interleaving of the reader's steps on the mode word with the steps of one mode switch,
//! from every start in D0, each transfer succeeding or failing.
//!
//! The reader, for a frame (`reader::interrupt_packet`): whether frames are delivered, then
//! `note_raw_frame`, then the same check again under the pipeline lock. `SET_FEATURE` 0x04 (under the
//! mode lock, `usb::feature`): the mode before, the request, and the result of the transfer, if one
//! is sent. A mode recovery (`wellspring::recover_mode`): whether it may run, the result of the
//! switch off, the result of the switch on.

extern crate std;

use super::{AppliedMode, ModeState};
use crate::usb::state::DeviceState;
use std::format;
use std::vec::Vec;

/// One mode switch, and how its transfers end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    /// `SET_FEATURE` 0x04: raw frames or mouse mode.
    Input { raw: bool, ok: bool },
    /// A mode recovery: off, then on.
    Recover { off: bool, on: bool },
}

/// What one run did.
#[derive(Debug, Default)]
struct Run {
    /// The reader's decision under the lock, if it got there.
    delivered: Option<bool>,
    /// The time of each step: the reader's, and the switch's.
    reader: Vec<usize>,
    switch: Vec<usize>,
    /// The switch sent a transfer (`SET_FEATURE`), or ran (a recovery).
    switched: bool,
}

/// The mode a step of a switch records.
const fn applied(target: AppliedMode, ok: bool) -> AppliedMode {
    if ok { target } else { AppliedMode::Unknown }
}

/// Runs `schedule` (0: the reader, 1: the switch) from `start`; returns the run and the word at the
/// end. A party whose steps are over ignores the rest of its turns.
fn run(start: ModeState, switch: Switch, schedule: &[usize]) -> (Run, ModeState) {
    let state = DeviceState::new();
    state.update_mode(|mode| *mode = start);
    let mut result = Run::default();
    let mut reader_done = false;
    let mut switch_done = false;
    let mut before = start;
    for (time, &party) in schedule.iter().enumerate() {
        if (party == 0 && reader_done) || (party == 1 && switch_done) {
            continue;
        }
        if party == 0 {
            match result.reader.len() {
                0 => reader_done = !state.mode().delivers_frames(),
                1 => {
                    let old = state.mode();
                    state.note_raw_frame();
                    let new = state.mode();
                    let expected = if old.applied == AppliedMode::Unknown {
                        ModeState {
                            applied: AppliedMode::Raw,
                            ..old
                        }
                    } else {
                        old
                    };
                    assert_eq!(new, expected, "note_raw_frame");
                }
                _ => {
                    result.delivered = Some(state.mode().delivers_frames());
                    reader_done = true;
                }
            }
            result.reader.push(time);
        } else {
            match (switch, result.switch.len()) {
                (Switch::Input { .. }, 0) => before = state.mode(),
                (Switch::Input { raw, .. }, 1) => {
                    state.update_mode(|mode| mode.raw_requested = raw);
                    let target = if raw {
                        AppliedMode::Raw
                    } else {
                        AppliedMode::Mouse
                    };
                    result.switched = before.applied != target;
                    switch_done = !result.switched;
                }
                (Switch::Input { raw, ok }, _) => {
                    let target = if raw {
                        AppliedMode::Raw
                    } else {
                        AppliedMode::Mouse
                    };
                    state.update_mode(|mode| mode.applied = applied(target, ok));
                    switch_done = true;
                }
                (Switch::Recover { .. }, 0) => {
                    result.switched = state.mode().raw_requested;
                    switch_done = !result.switched;
                }
                (Switch::Recover { off, .. }, 1) => {
                    state.update_mode(|mode| mode.applied = applied(AppliedMode::Mouse, off));
                }
                (Switch::Recover { on, .. }, _) => {
                    state.update_mode(|mode| mode.applied = applied(AppliedMode::Raw, on));
                    switch_done = true;
                }
            }
            result.switch.push(time);
        }
    }
    (result, state.mode())
}

/// Every way to place `a` steps of party 0 among `b` steps of party 1.
fn schedules(a: usize, b: usize) -> Vec<Vec<usize>> {
    if a == 0 || b == 0 {
        return std::vec![std::vec![usize::from(a == 0); a + b]];
    }
    let mut out = Vec::new();
    for (party, rest) in [(0, schedules(a - 1, b)), (1, schedules(a, b - 1))] {
        for mut tail in rest {
            tail.insert(0, party);
            out.push(tail);
        }
    }
    out
}

/// What the search came across, so that a search that misses a case fails.
#[derive(Debug, Default)]
struct Seen {
    runs: usize,
    delivered: usize,
    dropped_under_the_lock: usize,
    raw_after_a_failed_switch: usize,
}

/// Checks one run of `switch` from `start`.
fn check(start: ModeState, switch: Switch, schedule: &[usize], seen: &mut Seen) {
    let (run, end) = run(start, switch, schedule);
    let context = format!("{start:?} {switch:?} {schedule:?}: {run:?} -> {end:?}");
    seen.runs += 1;
    seen.delivered += usize::from(run.delivered == Some(true));
    seen.dropped_under_the_lock += usize::from(run.delivered == Some(false));
    let reader_after = |step: usize, switch_step: usize| matches!((run.reader.get(step), run.switch.get(switch_step)), (Some(r), Some(s)) if r > s);
    match switch {
        Switch::Input { raw, ok } => {
            assert_eq!(end.raw_requested, raw, "{context}");
            // Once the request for mouse mode is recorded, no frame is delivered.
            if !raw && reader_after(2, 1) {
                assert_eq!(run.delivered, Some(false), "{context}");
            }
            if run.switched {
                let target = if raw {
                    AppliedMode::Raw
                } else {
                    AppliedMode::Mouse
                };
                if ok {
                    assert_eq!(end.applied, target, "{context}");
                } else if end.applied == AppliedMode::Raw {
                    // A frame checked before the failed switch was noted after it.
                    assert!(reader_after(1, 2), "{context}");
                    seen.raw_after_a_failed_switch += 1;
                } else {
                    assert_eq!(end.applied, AppliedMode::Unknown, "{context}");
                }
            }
        }
        Switch::Recover { on, .. } => {
            assert_eq!(end.raw_requested, start.raw_requested, "{context}");
            if run.switched {
                if on {
                    assert_eq!(end.applied, AppliedMode::Raw, "{context}");
                } else if end.applied == AppliedMode::Raw {
                    assert!(reader_after(1, 2), "{context}");
                    seen.raw_after_a_failed_switch += 1;
                } else {
                    assert_eq!(end.applied, AppliedMode::Unknown, "{context}");
                }
            }
        }
    }
}

#[test]
fn every_interleaving_of_the_reader_and_a_mode_switch_keeps_the_word_consistent() {
    assert_eq!(schedules(3, 3).len(), 20);
    let mut seen = Seen::default();
    for raw_requested in [false, true] {
        for start_applied in [AppliedMode::Mouse, AppliedMode::Raw, AppliedMode::Unknown] {
            let start = ModeState {
                in_d0: true,
                raw_requested,
                applied: start_applied,
            };
            for (a, b) in [(false, false), (false, true), (true, false), (true, true)] {
                for switch in [
                    Switch::Input { raw: a, ok: b },
                    Switch::Recover { off: a, on: b },
                ] {
                    for schedule in schedules(3, 3) {
                        check(start, switch, &schedule, &mut seen);
                    }
                }
            }
        }
    }
    assert_eq!(seen.runs, 6 * 8 * 20);
    assert!(
        seen.delivered > 0 && seen.dropped_under_the_lock > 0 && seen.raw_after_a_failed_switch > 0,
        "{seen:?}"
    );
}

/// Known and left as it is: the reader found frames delivered before a switch to mouse mode whose
/// transfer then failed, and notes its frame after the switch recorded the mode unknown. The mode is
/// then raw, though the trackpad may have switched. Nothing is delivered (mouse mode is requested).
/// The next request for raw frames sends no transfer; if the trackpad is in mouse mode, its next
/// mouse packet starts a mode recovery.
#[test]
fn a_frame_checked_before_a_failed_switch_to_mouse_mode_marks_the_mode_raw() {
    let start = ModeState {
        in_d0: true,
        raw_requested: true,
        applied: AppliedMode::Raw,
    };
    let (run, end) = run(
        start,
        Switch::Input {
            raw: false,
            ok: false,
        },
        &[0, 1, 1, 1, 0, 0],
    );
    assert_eq!(run.delivered, Some(false));
    assert_eq!(
        end,
        ModeState {
            in_d0: true,
            raw_requested: false,
            applied: AppliedMode::Raw,
        }
    );
}
