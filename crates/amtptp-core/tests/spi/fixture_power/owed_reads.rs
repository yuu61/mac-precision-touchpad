//! Lower reads issued for parked upper reads by more than one path (audit R8-6).

use crate::model::{Device, Spi};
use amtptp_core::spi::io::issue_backlog_reads;

/// The read-retry timer issues the backlog while the dispatch path is between parking an upper read
/// and registering its lower read.
fn backlog_during_the_issue(io: &mut Spi) {
    io.during_format = None;
    let _issued = issue_backlog_reads(io);
}

/// Audit R8-6: the dispatch path and the backlog both see the new upper read without a lower read.
/// The decision under the lock lets only one of them issue it (before, both were sent, and the
/// extra read later dropped a report).
#[test]
fn one_upper_read_gets_one_lower_read_when_the_backlog_runs_meanwhile() {
    let mut dev = Device::new();
    let _ret = dev.step("D0Entry(prev=D3)", &[]);
    let _ret = dev.step("SelfManagedIoInit(lower_setfeature=00000000)", &[]);
    dev.io.during_format = Some(backlog_during_the_issue);
    let _ret = dev.step("READ_REPORT(u1,outlen=30)", &[]);
    assert_eq!(dev.inflight(), "l2");
    assert_eq!(dev.hidq(), "u1");
}
