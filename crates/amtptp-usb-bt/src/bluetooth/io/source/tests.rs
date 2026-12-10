use super::*;
use crate::bluetooth::SourcePhase;

extern crate std;
use std::vec;
use std::vec::Vec;

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn link(text: &str) -> Link {
    Link::new(&units(text)).expect("a link")
}

/// A source whose links open as `outcomes` says (by link text). Its phase is the power word's.
struct Fake<'a> {
    power: &'a PowerState,
    links: SourceLinks,
    outcomes: Vec<(&'static str, OpenOutcome)>,
    tried: Vec<Link>,
    timers: Vec<i64>,
    /// `close` calls: a collection of another device is closed again.
    closed: usize,
    /// `published` calls.
    published: usize,
    /// Calls only the removal callbacks make (none, from the work item).
    removal_calls: usize,
    /// An arrival that comes while the target is being opened (its work item finds it `Opening`).
    arrival_during_open: Option<&'static str>,
    /// A query-remove that comes while the target is being checked.
    query_remove_during_open: bool,
    /// An arrival right after the run found no link, before it ends its opening.
    arrival_after_empty_take: Option<&'static str>,
}

impl<'a> Fake<'a> {
    fn new(power: &'a PowerState, outcomes: Vec<(&'static str, OpenOutcome)>) -> Self {
        Self {
            power,
            links: SourceLinks::new(),
            outcomes,
            tried: Vec::new(),
            timers: Vec::new(),
            closed: 0,
            published: 0,
            removal_calls: 0,
            arrival_during_open: None,
            query_remove_during_open: false,
            arrival_after_empty_take: None,
        }
    }

    fn arrive(&mut self, text: &str) {
        assert!(self.links.arrived(&units(text)));
    }

    /// One run of the work item: how many links it tried.
    fn run(&mut self) -> usize {
        let power = self.power;
        let before = self.published;
        let (tried, published) = open_links(self, power);
        assert_eq!(published, self.published == before + 1);
        assert_eq!(self.removal_calls, 0);
        tried
    }

    fn is_open(&self) -> bool {
        self.power.load().source_open()
    }
}

impl SourceIo for Fake<'_> {
    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T {
        let empty = self.links.is_empty();
        let result = f(&mut self.links);
        if empty && let Some(text) = self.arrival_after_empty_take.take() {
            self.arrive(text);
            // Its work item finds the target being opened and does nothing.
            assert_eq!(self.power.begin_source_open(), None);
        }
        result
    }

    fn open(&mut self, link: &Link) -> OpenOutcome {
        assert_eq!(self.power.load().phase(), SourcePhase::Opening);
        self.tried.push(*link);
        if let Some(text) = self.arrival_during_open.take() {
            self.arrive(text);
            // Its work item finds the target being opened and does nothing.
            assert_eq!(self.power.begin_source_open(), None);
        }
        if self.query_remove_during_open {
            self.query_remove_during_open = false;
            self.power.query_remove_source();
        }
        self.outcomes
            .iter()
            .find(|(text, _)| self::link(text) == *link)
            .map_or(OpenOutcome::Failed(-1), |(_, outcome)| *outcome)
    }

    fn published(&mut self) {
        assert!(self.is_open());
        self.published += 1;
    }

    fn reopen(&mut self) -> NtStatus {
        // The work item does not reopen.
        self.removal_calls += 1;
        -1
    }

    fn close_for_query_remove(&mut self) {
        // The work item does not close for a query-remove.
        self.removal_calls += 1;
    }

    fn close(&mut self) {
        self.closed += 1;
    }

    fn start_retry_timer(&mut self, due_time: i64) {
        self.timers.push(due_time);
    }
}

/// HF-X3: two trackpads' collections arrive before the work item runs. The single slot kept only
/// the last one; if it was the other trackpad's, the source was never found.
#[test]
fn the_link_of_another_trackpad_does_not_hide_ours() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(
        &power,
        vec![
            ("ours", OpenOutcome::Opened),
            ("theirs", OpenOutcome::OtherDevice),
        ],
    );
    fake.arrive("ours");
    fake.arrive("theirs");
    assert_eq!(fake.run(), 1);
    assert!(fake.is_open());
    // In the other order the other trackpad's collection is tried first, then ours.
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(
        &power,
        vec![
            ("ours", OpenOutcome::Opened),
            ("theirs", OpenOutcome::OtherDevice),
        ],
    );
    fake.arrive("theirs");
    fake.arrive("ours");
    assert_eq!(fake.run(), 2);
    assert!(fake.is_open());
    assert_eq!(fake.timers, []);
    assert_eq!(
        fake.closed, 1,
        "the other trackpad's collection is closed again"
    );
    assert_eq!(fake.published, 1);
}

/// An arrival between the run finding no link and ending its opening: its work item found the
/// source `Opening` and did nothing, so the run looks at the links again and opens it.
#[test]
fn a_link_that_arrives_as_the_run_finds_none_is_opened() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(&power, vec![("ours", OpenOutcome::Opened)]);
    fake.arrival_after_empty_take = Some("ours");
    assert_eq!(fake.run(), 1);
    assert!(fake.is_open());
}

/// A query-remove while the run checks the target ends the run's opening: it neither publishes the
/// target nor closes it (a plain close would also end the removal callbacks' notification), and
/// leaves it to the removal callbacks. An arrival meanwhile opens nothing.
#[test]
fn a_query_remove_during_the_check_leaves_the_target_to_its_callbacks() {
    for outcome in [OpenOutcome::Opened, OpenOutcome::OtherDevice] {
        let power = PowerState::new(false, false);
        let mut fake = Fake::new(&power, vec![("ours", outcome)]);
        fake.arrive("ours");
        fake.query_remove_during_open = true;
        assert_eq!(fake.run(), 1);
        assert_eq!(power.load().phase(), SourcePhase::QueryRemoved);
        assert_eq!((fake.closed, fake.published), (0, 0), "{outcome:?}");
        fake.arrive("ours");
        assert_eq!(fake.run(), 0);
    }
}

/// HF-X3: a link that arrives while another is being opened is not lost when that one fails.
#[test]
fn a_link_that_arrives_during_a_failed_open_is_tried_next() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(&power, vec![("ours", OpenOutcome::Opened)]);
    fake.arrival_during_open = Some("ours");
    fake.arrive("stale");
    assert_eq!(fake.run(), 2);
    assert!(fake.is_open());
    assert_eq!(fake.tried, [link("stale"), link("ours")]);
    // The stale link's retry was dropped when ours opened.
    assert!(!fake.links.retry_due());
}

/// HF-X3: a link that fails to open is retried after 1 s, five times, and the count restarts once
/// it opens.
#[test]
fn a_link_that_fails_to_open_is_retried() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(&power, Vec::new());
    fake.arrive("ours");
    for _ in 0..MAX_SOURCE_RETRIES {
        assert_eq!(fake.run(), 1);
        assert_eq!(fake.timers.pop(), Some(SOURCE_RETRY_DUE_TIME));
        assert!(fake.links.retry_due());
    }
    assert_eq!(fake.run(), 1);
    assert_eq!(fake.timers.pop(), None, "its retries are spent");
    assert!(!fake.links.retry_due());
    assert_eq!(power.load().phase(), SourcePhase::Closed);
    // A new arrival of the link tries it again.
    fake.outcomes.push(("ours", OpenOutcome::Opened));
    fake.arrive("ours");
    assert_eq!(fake.run(), 1);
    assert!(fake.is_open());
}

/// HF-X3: the reopening after a cancelled removal fails; the open source's link is opened by name
/// after 1 s.
#[test]
fn a_failed_reopening_is_retried_with_the_open_link() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(&power, vec![("ours", OpenOutcome::Opened)]);
    fake.arrive("ours");
    assert_eq!(fake.run(), 1);
    // Query-remove, cancelled; the reopening fails and the target is closed.
    power.query_remove_source();
    assert!(power.end_query_remove(false));
    assert_eq!(fake.links.reopen_failed(), Some(SOURCE_RETRY_DUE_TIME));
    assert_eq!(fake.links.reopen_failed(), None, "one link, one retry");
    assert!(fake.links.retry_due());
    assert_eq!(fake.run(), 1);
    assert!(fake.is_open());
    assert_eq!(fake.tried, [link("ours"), link("ours")]);
}

#[test]
fn the_queue_keeps_the_newest_links_once() {
    let mut links = SourceLinks::new();
    for text in ["a", "b", "a", "c", "d", "e"] {
        assert!(links.arrived(&units(text)));
    }
    let order: Vec<Link> = core::iter::from_fn(|| links.take()).collect();
    assert_eq!(order, [link("b"), link("c"), link("d"), link("e")]);
    assert!(!links.arrived(&[]));
    assert!(!links.arrived(&[0x41; MAX_LINK_UNITS + 1]));
}

#[test]
fn nothing_is_queued_or_retried_once_stopped() {
    let mut links = SourceLinks::new();
    assert!(links.arrived(&units("ours")));
    assert_eq!(links.failed(&link("ours")), Some(SOURCE_RETRY_DUE_TIME));
    links.stop();
    assert!(links.is_empty() && links.take().is_none());
    assert!(!links.retry_due());
    assert!(!links.arrived(&units("ours")));
    assert_eq!(links.failed(&link("ours")), None);
}

/// Two links fail to open in one run: each is retried, with its own count (one retry slot kept only
/// the last).
#[test]
fn every_link_that_fails_to_open_is_retried() {
    let power = PowerState::new(false, false);
    let mut fake = Fake::new(&power, Vec::new());
    fake.arrive("first");
    fake.arrive("second");
    assert_eq!(fake.run(), 2);
    assert_eq!(fake.timers.len(), 2);
    assert!(fake.links.retry_due());
    fake.outcomes.push(("first", OpenOutcome::Opened));
    assert_eq!(fake.run(), 1);
    assert!(fake.is_open());
    assert_eq!(
        fake.tried,
        [link("first"), link("second"), link("first")],
        "the second waits behind the first and is dropped once the first opens"
    );
    assert!(!fake.links.retry_due());
}
