use super::*;

extern crate std;
use std::vec;
use std::vec::Vec;

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn link(text: &str) -> Link {
    Link::new(&units(text)).expect("a link")
}

/// A source whose links open as `outcomes` says (by link text), and whose target state is a plain
/// `Closed` / `Opening` / `Open` flag.
struct Fake {
    links: SourceLinks,
    opening: bool,
    open: bool,
    outcomes: Vec<(&'static str, OpenOutcome)>,
    tried: Vec<Link>,
    timers: Vec<i64>,
    /// An arrival that comes while the target is being opened (its work item finds it `Opening`).
    arrival_during_open: Option<&'static str>,
}

impl Fake {
    fn new(outcomes: Vec<(&'static str, OpenOutcome)>) -> Self {
        Self {
            links: SourceLinks::new(),
            opening: false,
            open: false,
            outcomes,
            tried: Vec::new(),
            timers: Vec::new(),
            arrival_during_open: None,
        }
    }

    fn arrive(&mut self, text: &str) {
        assert!(self.links.arrived(&units(text)));
    }
}

impl SourceOpener for Fake {
    fn begin_open(&mut self) -> bool {
        if self.opening || self.open {
            return false;
        }
        self.opening = true;
        true
    }

    fn set_closed(&mut self) {
        assert!(self.opening);
        self.opening = false;
    }

    fn with_links<T>(&mut self, f: impl FnOnce(&mut SourceLinks) -> T) -> T {
        f(&mut self.links)
    }

    fn open(&mut self, link: &Link) -> OpenOutcome {
        self.tried.push(*link);
        if let Some(text) = self.arrival_during_open.take() {
            self.arrive(text);
            // Its work item finds the target being opened and does nothing.
            assert!(!self.begin_open());
        }
        let outcome = self
            .outcomes
            .iter()
            .find(|(text, _)| self::link(text) == *link)
            .map_or(OpenOutcome::Failed(-1), |(_, outcome)| *outcome);
        if outcome == OpenOutcome::Opened {
            self.opening = false;
            self.open = true;
        }
        outcome
    }

    fn start_retry_timer(&mut self, due_time: i64) {
        self.timers.push(due_time);
    }
}

/// Audit R6: two trackpads' collections arrive before the work item runs. The single slot kept only
/// the last one; if it was the other trackpad's, the source was never found.
#[test]
fn the_link_of_another_trackpad_does_not_hide_ours() {
    let mut fake = Fake::new(vec![
        ("ours", OpenOutcome::Opened),
        ("theirs", OpenOutcome::OtherDevice),
    ]);
    fake.arrive("ours");
    fake.arrive("theirs");
    assert_eq!(open_source(&mut fake), 1);
    assert!(fake.open);
    // In the other order the other trackpad's collection is tried first, then ours.
    let mut fake = Fake::new(vec![
        ("ours", OpenOutcome::Opened),
        ("theirs", OpenOutcome::OtherDevice),
    ]);
    fake.arrive("theirs");
    fake.arrive("ours");
    assert_eq!(open_source(&mut fake), 2);
    assert!(fake.open);
    assert_eq!(fake.timers, []);
}

/// Audit R6: a link that arrives while another is being opened is not lost when that one fails.
#[test]
fn a_link_that_arrives_during_a_failed_open_is_tried_next() {
    let mut fake = Fake::new(vec![("ours", OpenOutcome::Opened)]);
    fake.arrival_during_open = Some("ours");
    fake.arrive("stale");
    assert_eq!(open_source(&mut fake), 2);
    assert!(fake.open);
    assert_eq!(fake.tried, [link("stale"), link("ours")]);
    // The stale link's retry was dropped when ours opened.
    assert!(!fake.links.retry_due());
}

/// Audit R6: a link that fails to open is retried after 1 s, five times, and the count restarts once
/// it opens.
#[test]
fn a_link_that_fails_to_open_is_retried() {
    let mut fake = Fake::new(Vec::new());
    fake.arrive("ours");
    for _ in 0..MAX_SOURCE_RETRIES {
        assert_eq!(open_source(&mut fake), 1);
        assert_eq!(fake.timers.pop(), Some(SOURCE_RETRY_DUE_TIME));
        assert!(fake.links.retry_due());
    }
    assert_eq!(open_source(&mut fake), 1);
    assert_eq!(fake.timers.pop(), None, "its retries are spent");
    assert!(!fake.links.retry_due());
    assert!(!fake.opening && !fake.open);
    // A new arrival of the link tries it again.
    fake.outcomes.push(("ours", OpenOutcome::Opened));
    fake.arrive("ours");
    assert_eq!(open_source(&mut fake), 1);
    assert!(fake.open);
}

/// Audit R6: the reopening after a cancelled removal fails; the open source's link is opened by name
/// after 1 s.
#[test]
fn a_failed_reopening_is_retried_with_the_open_link() {
    let mut fake = Fake::new(vec![("ours", OpenOutcome::Opened)]);
    fake.arrive("ours");
    assert_eq!(open_source(&mut fake), 1);
    // Query-remove, cancelled; the reopening fails and the target is closed.
    fake.open = false;
    assert_eq!(fake.links.reopen_failed(), Some(SOURCE_RETRY_DUE_TIME));
    assert_eq!(fake.links.reopen_failed(), None, "one link, one retry");
    assert!(fake.links.retry_due());
    assert_eq!(open_source(&mut fake), 1);
    assert!(fake.open);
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
    let mut fake = Fake::new(Vec::new());
    fake.arrive("first");
    fake.arrive("second");
    assert_eq!(open_source(&mut fake), 2);
    assert_eq!(fake.timers.len(), 2);
    assert!(fake.links.retry_due());
    fake.outcomes.push(("first", OpenOutcome::Opened));
    assert_eq!(open_source(&mut fake), 1);
    assert!(fake.open);
    assert_eq!(
        fake.tried,
        [link("first"), link("second"), link("first")],
        "the second waits behind the first and is dropped once the first opens"
    );
    assert!(!fake.links.retry_due());
}
