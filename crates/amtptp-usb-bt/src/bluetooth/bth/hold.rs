//! The mode switch waits for the interrupt channel.
//!
//! After a reconnect `HidBth` sends a pending `SET_REPORT` the moment the control channel is
//! configured, before the trackpad has opened the interrupt channel. The Magic Trackpad 2 leaves
//! such a switch unanswered: traced with BTHPORT, `HidBth` failed it 5 s later, while every switch
//! sent after the interrupt channel opened was answered within 0.5 s. The lower filter therefore
//! parks the switch's outgoing transfer while no interrupt channel is open, and sends it down
//! unchanged once one opens, once a channel open fails, or [`MODE_SWITCH_HOLD_CAP_MS`] after it was
//! parked.
//!
//! Parking and releasing share no lock, so a channel can open, and its release find nothing
//! parked, between [`holds_transfer`] and the park. [`hold_transfer`] therefore checks again once
//! the request is parked. That works only if the opener records the channel before it releases:
//! then either the opener's release finds the request, or the recheck finds the channel.

use super::MODE_SWITCH_REPORT_ID;
use super::channels::InterruptChannels;

/// HIDP header of a `SET_REPORT` of a feature report (`SET_REPORT | Feature`).
pub const HIDP_SET_REPORT_FEATURE: u8 = 0x53;

/// The longest the lower filter holds a mode switch, in milliseconds. `HidBth` fails the request
/// 5 s after it got it, held or not, so the hold stays short.
pub const MODE_SWITCH_HOLD_CAP_MS: u64 = 500;

/// Whether an outgoing transfer's payload is the trackpad's mode switch: a `SET_REPORT` of feature
/// report `0xF1`.
#[must_use]
pub const fn is_mode_switch_payload(payload: &[u8]) -> bool {
    matches!(
        payload,
        [HIDP_SET_REPORT_FEATURE, MODE_SWITCH_REPORT_ID, ..]
    )
}

/// Whether the lower filter holds an outgoing transfer whose payload starts with `head` (`None`:
/// not readable): it is the mode switch, and no interrupt channel is open.
#[must_use]
pub fn holds_transfer(channels: &InterruptChannels, head: Option<&[u8]>) -> bool {
    head.is_some_and(is_mode_switch_payload) && !channels.any_open()
}

/// Why parked requests were sent down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// An interrupt channel opened.
    InterruptChannelOpened,
    /// A channel open failed: the interrupt channel may not come.
    OpenFailed,
    /// [`MODE_SWITCH_HOLD_CAP_MS`] passed.
    Cap,
    /// A channel opened between [`holds_transfer`] and the park.
    Recheck,
}

impl Release {
    /// The name the driver traces.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InterruptChannelOpened => "InterruptChannelOpened",
            Self::OpenFailed => "OpenFailed",
            Self::Cap => "Cap",
            Self::Recheck => "Recheck",
        }
    }
}

/// Where the lower filter parks a mode switch: its manual queue and the cap's timer.
pub trait HoldQueue {
    /// A request.
    type Request;

    /// `WdfRequestForwardToIoQueue` to the manual queue.
    ///
    /// # Errors
    /// The request the queue refused, still owned by the caller.
    fn park(&mut self, request: Self::Request) -> Result<(), Self::Request>;

    /// `WdfIoQueueRetrieveNextRequest`: the next parked request, `None` once none is.
    fn next_parked(&mut self) -> Option<Self::Request>;

    /// `WdfTimerStart` of the cap, [`MODE_SWITCH_HOLD_CAP_MS`] from now.
    fn start_cap(&mut self);

    /// Sends a parked request down unchanged, for `reason`.
    fn send(&mut self, request: Self::Request, reason: Release);
}

/// What [`hold_transfer`] did with a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Hold<R> {
    /// Not held: the caller passes the request on as before.
    Pass(R),
    /// Parked, or parked and already sent down by [`release`]: no longer the caller's.
    Taken,
}

/// Parks `request`, an outgoing transfer whose payload starts with `head`, if [`holds_transfer`]
/// says so, and starts the cap. A request the queue refuses is passed on.
pub fn hold_transfer<Q: HoldQueue>(
    queue: &mut Q,
    channels: &InterruptChannels,
    head: Option<&[u8]>,
    request: Q::Request,
) -> Hold<Q::Request> {
    if !holds_transfer(channels, head) {
        return Hold::Pass(request);
    }
    if let Err(refused) = queue.park(request) {
        return Hold::Pass(refused);
    }
    queue.start_cap();
    if channels.any_open() {
        release(queue, Release::Recheck);
    }
    Hold::Taken
}

/// Sends every parked request down, for `reason`.
pub fn release<Q: HoldQueue>(queue: &mut Q, reason: Release) {
    while let Some(request) = queue.next_parked() {
        queue.send(request, reason);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::collections::VecDeque;
    use std::vec::Vec;

    use super::*;

    const SWITCH: &[u8] = &[HIDP_SET_REPORT_FEATURE, MODE_SWITCH_REPORT_ID];
    /// `SET_IDLE`, which `HidBth` sends on the control channel before the switch.
    const SET_IDLE: &[u8] = &[0x90, 0x00];
    const CHANNEL: u64 = 0x1000;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Open {
        /// No channel opens during the park.
        Never,
        /// A channel opens, and its release runs, just before the request is enqueued.
        BeforeEnqueue,
        /// ... just after it is enqueued.
        AfterEnqueue,
    }

    struct Queue<'a> {
        channels: &'a InterruptChannels,
        open: Open,
        refuse: bool,
        parked: VecDeque<u32>,
        sent: Vec<(u32, Release)>,
        caps: usize,
    }

    impl<'a> Queue<'a> {
        fn new(channels: &'a InterruptChannels) -> Self {
            Self {
                channels,
                open: Open::Never,
                refuse: false,
                parked: VecDeque::new(),
                sent: Vec::new(),
                caps: 0,
            }
        }

        /// What the driver does when an interrupt channel opens: records it, then releases.
        fn channel_opens(&mut self) {
            assert!(self.channels.add(CHANNEL));
            release(self, Release::InterruptChannelOpened);
        }
    }

    impl HoldQueue for Queue<'_> {
        type Request = u32;

        fn park(&mut self, request: u32) -> Result<(), u32> {
            if self.refuse {
                return Err(request);
            }
            if self.open == Open::BeforeEnqueue {
                self.channel_opens();
            }
            self.parked.push_back(request);
            if self.open == Open::AfterEnqueue {
                self.channel_opens();
            }
            Ok(())
        }

        fn next_parked(&mut self) -> Option<u32> {
            self.parked.pop_front()
        }

        fn start_cap(&mut self) {
            self.caps += 1;
        }

        fn send(&mut self, request: u32, reason: Release) {
            self.sent.push((request, reason));
        }
    }

    #[test]
    fn only_the_mode_switch_matches() {
        assert!(is_mode_switch_payload(SWITCH));
        assert!(is_mode_switch_payload(&[0x53, 0xF1, 0x02, 0x01]));
        assert!(!is_mode_switch_payload(&[0x53]));
        assert!(!is_mode_switch_payload(&[0x53, 0xF0, 0x02, 0x01]));
        assert!(!is_mode_switch_payload(&[0x52, 0xF1]));
        assert!(!is_mode_switch_payload(SET_IDLE));
        assert!(!is_mode_switch_payload(&[]));
    }

    #[test]
    fn the_switch_is_held_while_no_interrupt_channel_is_open() {
        let channels = InterruptChannels::new();
        assert!(holds_transfer(&channels, Some(SWITCH)));
        assert!(!holds_transfer(&channels, None));
        assert!(!holds_transfer(&channels, Some(SET_IDLE)));
        assert!(channels.add(CHANNEL));
        assert!(!holds_transfer(&channels, Some(SWITCH)));
        assert!(channels.remove(CHANNEL));
        assert!(holds_transfer(&channels, Some(SWITCH)));
    }

    #[test]
    fn a_held_switch_waits_for_its_release() {
        let channels = InterruptChannels::new();
        let mut queue = Queue::new(&channels);
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SWITCH), 7),
            Hold::Taken
        );
        assert_eq!(queue.parked, [7]);
        assert_eq!(queue.caps, 1);
        assert_eq!(queue.sent, []);

        queue.channel_opens();
        assert_eq!(queue.parked, []);
        assert_eq!(queue.sent, [(7, Release::InterruptChannelOpened)]);
    }

    #[test]
    fn a_release_sends_down_everything_parked() {
        let channels = InterruptChannels::new();
        let mut queue = Queue::new(&channels);
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SWITCH), 7),
            Hold::Taken
        );
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SWITCH), 8),
            Hold::Taken
        );
        assert_eq!(queue.caps, 2);

        release(&mut queue, Release::Cap);
        assert_eq!(queue.parked, []);
        assert_eq!(queue.sent, [(7, Release::Cap), (8, Release::Cap)]);
        release(&mut queue, Release::OpenFailed);
        assert_eq!(queue.sent.len(), 2);
    }

    #[test]
    fn other_transfers_pass() {
        let channels = InterruptChannels::new();
        let mut queue = Queue::new(&channels);
        assert_eq!(hold_transfer(&mut queue, &channels, None, 7), Hold::Pass(7));
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SET_IDLE), 8),
            Hold::Pass(8)
        );
        assert!(channels.add(CHANNEL));
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SWITCH), 9),
            Hold::Pass(9)
        );
        assert_eq!(queue.parked, []);
        assert_eq!(queue.sent, []);
        assert_eq!(queue.caps, 0);
    }

    #[test]
    fn a_switch_the_queue_refuses_passes_without_a_cap() {
        let channels = InterruptChannels::new();
        let mut queue = Queue::new(&channels);
        queue.refuse = true;
        assert_eq!(
            hold_transfer(&mut queue, &channels, Some(SWITCH), 7),
            Hold::Pass(7)
        );
        assert_eq!(queue.parked, []);
        assert_eq!(queue.sent, []);
        assert_eq!(queue.caps, 0);
    }

    #[test]
    fn a_channel_that_opens_during_the_park_sends_the_switch_once() {
        for (open, reason) in [
            (Open::BeforeEnqueue, Release::Recheck),
            (Open::AfterEnqueue, Release::InterruptChannelOpened),
        ] {
            let channels = InterruptChannels::new();
            let mut queue = Queue::new(&channels);
            queue.open = open;
            assert_eq!(
                hold_transfer(&mut queue, &channels, Some(SWITCH), 7),
                Hold::Taken
            );
            assert_eq!(queue.parked, []);
            assert_eq!(queue.sent, [(7, reason)]);
        }
    }

    #[test]
    fn release_names() {
        assert_eq!(
            Release::InterruptChannelOpened.name(),
            "InterruptChannelOpened"
        );
        assert_eq!(Release::OpenFailed.name(), "OpenFailed");
        assert_eq!(Release::Cap.name(), "Cap");
        assert_eq!(Release::Recheck.name(), "Recheck");
    }
}
