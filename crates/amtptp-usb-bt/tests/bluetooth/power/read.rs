//! Lower reads: failures and their retries, reports that are not multitouch reports, the padded
//! reports of the data source, and per-request delivery failures.

use std::rc::Rc;

use super::{bluetooth, in_flight, read_report, start, timer_starts};
use crate::common::INFO_IN;
use crate::model::{
    Bt, class_of, complete_read, completed, count, pending_reads, read_buffer, upper,
};

use amtptp_core::hid::feature::decode_set_feature;
use amtptp_core::hid::ioctl::IOCTL_HID_READ_REPORT;
use amtptp_core::hid::status::{
    NtStatus, STATUS_BUFFER_TOO_SMALL, STATUS_CANCELLED, STATUS_SUCCESS,
};
use amtptp_core::io::pipeline::DeliveryStep;
use amtptp_usb_bt::bluetooth::MAX_IMMEDIATE_READ_RETRIES;
use amtptp_usb_bt::bluetooth::bth::PADDED_REPORT_LEN;
use amtptp_usb_bt::bluetooth::io::{
    ReadCompletion, ReportDelivery, d0_entry, d0_exit, dispatch_internal_ioctl, recovery_timer,
    recovery_work_item, self_managed_io_restart,
};
use amtptp_usb_bt::bluetooth::{DeviceState, LowerReadClass};
use amtptp_usb_bt::ptp::report::PTP_REPORT_LEN;

/// `STATUS_DEVICE_NOT_CONNECTED`: what a lower read fails with once the Bluetooth link is gone.
const DEVICE_NOT_CONNECTED: NtStatus = 0xC000_009D_u32 as NtStatus;
/// `STATUS_DEVICE_DATA_ERROR`: what `HidBth` failed a read with now and then, behind the detour.
const DEVICE_DATA_ERROR: NtStatus = 0xC000_009C_u32 as NtStatus;
/// A one-contact Bluetooth multitouch packet (report ID 0x31).
const BT_PACKET: [u8; 13] = [0x31, 0, 0, 0, 0, 0, 0, 0, 0x14, 0x14, 0, 0, 0];

/// The lower driver completes the newest pending lower read with `status` and `packet`
/// (`Information` = its length).
fn complete_newest(
    m: &mut Bt,
    state: &DeviceState,
    status: NtStatus,
    packet: &[u8],
) -> ReadCompletion {
    let read = *pending_reads(m).last().expect("a lower read is pending");
    complete_read(
        m,
        state,
        read,
        status,
        packet.len(),
        &read_buffer(packet, 0),
    )
}

fn work_items(m: &Bt) -> usize {
    count(&m.fw.calls, "WdfWorkItemEnqueue")
}

/// The work item (after a zero-length completion) re-issues the missing read for a configured device,
/// and does nothing for a stopped one.
#[test]
fn work_item_only_serves_a_configured_device() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _parked = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 1);
    assert_eq!(
        class_of(complete_newest(&mut m, &state, STATUS_SUCCESS, &[])),
        Some(LowerReadClass::Empty)
    );
    assert_eq!(work_items(&m), 1);
    assert_eq!(in_flight(&m), 0);
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(pending_reads(&m).len(), 1);
    assert_eq!(in_flight(&m), 1);

    assert_eq!(d0_exit(&mut m, &state).status, 0);
    let _calls = m.take_calls();
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(m.fw.calls, Vec::<String>::new());
}

/// HF-B7 (P3): a failed lower read is re-issued at once by the work item, as C did. Behind the
/// detour, `HidBth` failed a read with `STATUS_DEVICE_DATA_ERROR` now and then during normal use;
/// waiting 3 s for each froze input on hardware once two failed in a row.
#[test]
fn isolated_failed_reads_are_reissued_at_once() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let upper = read_report(&state, &mut m);
    for _ in 0..2 {
        let _calls = m.take_calls();
        assert_eq!(
            class_of(complete_newest(&mut m, &state, DEVICE_DATA_ERROR, &[])),
            Some(LowerReadClass::Failed {
                status: DEVICE_DATA_ERROR
            })
        );
        assert_eq!((work_items(&m), timer_starts(&m)), (1, 0));
        assert!(
            completed(&m, upper).is_none(),
            "the upper read stays parked"
        );
        assert_eq!(recovery_work_item(&mut m, &state), None);
        assert_eq!(in_flight(&m), 1, "the work item issued the read again");
    }
    // A successful read ends the run of failures and serves the upper read.
    assert_eq!(
        class_of(complete_newest(&mut m, &state, STATUS_SUCCESS, &BT_PACKET)),
        Some(LowerReadClass::Report { length: 13 })
    );
    assert_eq!(completed(&m, upper), Some((0, PTP_REPORT_LEN)));
}

/// HF-B7 (P3): a lower driver that fails every read at once (here the Bluetooth link is gone) cannot keep
/// the work item in a zero-delay loop: after `MAX_IMMEDIATE_READ_RETRIES` failures in a row the next
/// failure waits for the 3 s recovery timer, which then issues the read. A success resets the count.
#[test]
fn a_run_of_failed_reads_backs_off_to_the_timer() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _upper = read_report(&state, &mut m);
    let fail_once = |m: &mut Bt| {
        let _calls = m.take_calls();
        let _completion = complete_newest(m, &state, DEVICE_NOT_CONNECTED, &[]);
        (work_items(m), timer_starts(m))
    };
    for _ in 0..MAX_IMMEDIATE_READ_RETRIES {
        assert_eq!(fail_once(&mut m), (1, 0));
        assert_eq!(recovery_work_item(&mut m, &state), None);
    }
    assert_eq!(
        fail_once(&mut m),
        (0, 1),
        "the next failure waits for the timer"
    );
    assert!(
        m.fw.calls
            .contains(&"WdfTimerStart(recovery,-30000000)".to_owned())
    );
    assert_eq!(in_flight(&m), 0);
    recovery_timer(&mut m, &state);
    assert_eq!(in_flight(&m), 1, "the timer issued the read again");

    // A completion that is not a failure ends the run: the next failure is re-issued at once again.
    let _completion = complete_newest(&mut m, &state, STATUS_SUCCESS, &[]);
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(fail_once(&mut m), (1, 0));
}

/// HF-B14 (P3): `D0Exit` stops the recovery timer, cancels the lower reads in flight and completes the
/// parked upper reads. A cancelled read that completes afterwards (even after the resume, with data) is
/// stale: it serves no upper read and arms nothing.
#[test]
fn d0_exit_cancels_the_reads_in_flight_and_drops_their_completions() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let first = read_report(&state, &mut m);
    let _second = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 2);
    let old = pending_reads(&m);
    let exited = d0_exit(&mut m, &state);
    assert_eq!((exited.cancelled, exited.drained), (2, 2));
    assert_eq!(m.cancelled_labels(), "l1,l2");
    assert_eq!(in_flight(&m), 0);
    assert_eq!(completed(&m, first).map(|(s, _)| s), Some(STATUS_CANCELLED));

    // Resume; a new upper read gets a new lower read.
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), 0);
    let upper = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 1);
    let _calls = m.take_calls();
    // The old reads complete late: one cancelled, one with valid data.
    assert_eq!(
        complete_read(
            &mut m,
            &state,
            old[0],
            STATUS_CANCELLED,
            0,
            &read_buffer(&[], 0)
        ),
        ReadCompletion::Stale
    );
    assert_eq!(
        complete_read(
            &mut m,
            &state,
            old[1],
            STATUS_SUCCESS,
            BT_PACKET.len(),
            &read_buffer(&BT_PACKET, 0)
        ),
        ReadCompletion::Stale
    );
    assert_eq!(
        m.take_calls(),
        [
            "WdfObjectDelete(l1)",
            "WdfObjectDelete(m1)",
            "WdfObjectDelete(l2)",
            "WdfObjectDelete(m2)",
        ]
    );
    assert!(completed(&m, upper).is_none());
    assert_eq!(in_flight(&m), 1, "the current read is still registered");
    // The current read serves the new upper read.
    assert_eq!(
        class_of(complete_newest(&mut m, &state, STATUS_SUCCESS, &BT_PACKET)),
        Some(LowerReadClass::Report { length: 13 })
    );
    assert_eq!(completed(&m, upper), Some((0, PTP_REPORT_LEN)));
    assert_eq!(in_flight(&m), 0);
}

/// HF-B8 (P3): a report that is not the multitouch report (here a battery report, 0x90) is dropped;
/// the work item sends the mode switch again and issues the next read, instead of the report being
/// parsed as fingers or stalling input for 3 s.
#[test]
fn another_report_is_dropped_and_the_read_reissued() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let upper = read_report(&state, &mut m);
    let _calls = m.take_calls();
    assert_eq!(
        class_of(complete_newest(
            &mut m,
            &state,
            STATUS_SUCCESS,
            &[0x90, 0x04, 0x64]
        )),
        Some(LowerReadClass::OtherReport { report_id: 0x90 })
    );
    assert_eq!((work_items(&m), timer_starts(&m)), (1, 0));
    assert!(completed(&m, upper).is_none());
    assert_eq!(recovery_work_item(&mut m, &state), Some(STATUS_SUCCESS));
    assert_eq!(
        pending_reads(&m).len(),
        1,
        "the work item issued the read again"
    );
}

/// Not in C: after its power switch, the trackpad comes back in mouse mode while the HID device stays
/// (hardware: 8-byte reports with ID 0x02, cursor dead). Another report makes the work item send the
/// Bluetooth mode switch again, once, before it re-issues the read; the device stays configured.
#[test]
fn mouse_mode_reports_make_the_work_item_send_the_mode_switch_again() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    assert_eq!(
        m.ext.mode_switches.len(),
        1,
        "the start sent the mode switch"
    );
    let _upper = read_report(&state, &mut m);
    let mouse_report = [0x02, 0x01, 0, 0, 0, 0, 0, 0];
    let _completion = complete_newest(&mut m, &state, STATUS_SUCCESS, &mouse_report);
    assert!(state.device_configured(), "input keeps flowing meanwhile");
    assert_eq!(recovery_work_item(&mut m, &state), Some(STATUS_SUCCESS));
    assert_eq!(
        m.ext.mode_switches.len(),
        2,
        "the work item sent the mode switch again"
    );
    assert_eq!(
        m.ext.mode_switches[1].payload,
        [0xF1, 0x02, 0x01].as_slice()
    );
    assert_eq!(in_flight(&m), 1, "and issued the read again");
    // The request is taken once: the next work item does not switch again.
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(m.ext.mode_switches.len(), 2);
}

/// A mode-switch request still pending at `D0Exit` is not acted on: the restart sends the switch.
#[test]
fn no_mode_switch_from_the_work_item_after_d0_exit() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _upper = read_report(&state, &mut m);
    let _completion = complete_newest(&mut m, &state, STATUS_SUCCESS, &[0x02, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    let _calls = m.take_calls();
    assert_eq!(recovery_work_item(&mut m, &state), None);
    assert_eq!(m.fw.calls, Vec::<String>::new());
    assert_eq!(m.ext.mode_switches.len(), 1);
}

/// HF-B29 (P3): `Information` above the 1024-byte buffer is not a packet length (C took its low 32
/// bits, so `0x1_0000_000D` was a 13-byte packet): the 3 s timer, no report.
#[test]
fn information_above_the_buffer_is_not_a_length() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let upper = read_report(&state, &mut m);
    let _calls = m.take_calls();
    let read = pending_reads(&m)[0];
    assert_eq!(
        class_of(complete_read(
            &mut m,
            &state,
            read,
            STATUS_SUCCESS,
            0x1_0000_000D,
            &read_buffer(&BT_PACKET, 0)
        )),
        Some(LowerReadClass::Oversize)
    );
    assert_eq!(timer_starts(&m), 1);
    assert!(completed(&m, upper).is_none());
}

/// The data source delivers each `0x31` report padded to its declared length, with the real length in
/// the last byte (`AmtPtpBthFilter`): the completion undoes the padding before it classifies the read.
#[test]
fn a_padded_report_of_the_data_source_is_delivered() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let upper = read_report(&state, &mut m);
    // The rest of the 1024-byte buffer is not part of the report.
    let mut buffer = read_buffer(&BT_PACKET, 0xFF);
    buffer[BT_PACKET.len()..PADDED_REPORT_LEN].fill(0);
    buffer[PADDED_REPORT_LEN - 1] = BT_PACKET.len() as u8;
    let read = pending_reads(&m)[0];
    assert_eq!(
        complete_read(
            &mut m,
            &state,
            read,
            STATUS_SUCCESS,
            PADDED_REPORT_LEN,
            &buffer
        ),
        ReadCompletion::Handled {
            class: LowerReadClass::Report { length: 13 },
            length: 13,
            delivery: Some(ReportDelivery::Completed {
                contact_count: 1,
                button: 0,
                failure: None,
            }),
        }
    );
    assert_eq!(completed(&m, upper), Some((0, PTP_REPORT_LEN)));
    assert_eq!(m.fw.uppers[&upper].output[48], 1, "one contact");
}

/// A mouse report reaches the data source as a mode-lost marker: the completion takes it for a
/// one-byte report of the original ID, and the work item sends the mode switch again.
#[test]
fn a_mode_lost_marker_of_the_data_source_sends_the_mode_switch_again() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let upper = read_report(&state, &mut m);
    let mut buffer = read_buffer(&[0x31, 0x02], 0);
    buffer[PADDED_REPORT_LEN - 1] = 0;
    let read = pending_reads(&m)[0];
    assert_eq!(
        complete_read(
            &mut m,
            &state,
            read,
            STATUS_SUCCESS,
            PADDED_REPORT_LEN,
            &buffer
        ),
        ReadCompletion::Handled {
            class: LowerReadClass::OtherReport { report_id: 0x02 },
            length: 1,
            delivery: None,
        }
    );
    assert!(completed(&m, upper).is_none());
    assert_eq!(recovery_work_item(&mut m, &state), Some(STATUS_SUCCESS));
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert_eq!(in_flight(&m), 1);
}

/// A read whose buffer is too small for the report completes with that status alone: the device is
/// not failed, and the contacts the host last saw are kept, so the next read still gets the liftoff.
#[test]
fn per_request_buffer_error_does_not_fail_device_or_consume_liftoff() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);

    // Frame 1: touch down delivered to host (contact ID 4 at positive tip pressure).
    let touch_req = read_report(&state, &mut m);
    let mut touch_pkt = [0_u8; 13];
    touch_pkt[0] = 0x31;
    touch_pkt[4 + 4] = 30; // tip pressure > 0
    touch_pkt[4 + 8] = 4; // hw contact id 4
    assert_eq!(
        class_of(complete_newest(&mut m, &state, STATUS_SUCCESS, &touch_pkt)),
        Some(LowerReadClass::Report { length: 13 })
    );
    assert_eq!(completed(&m, touch_req), Some((0, PTP_REPORT_LEN)));
    assert_eq!(m.fw.uppers[&touch_req].output[48], 1);

    // Frame 2: empty packet (liftoff), but the upper read's buffer is too short (10 bytes).
    let bad_upper = upper(&mut m, 10, 0xEE);
    dispatch_internal_ioctl(&mut m, &state, bad_upper, 10, 0, IOCTL_HID_READ_REPORT);
    let _calls = m.take_calls();
    let empty_pkt = [0x31, 0, 0, 0];
    assert_eq!(
        complete_newest(&mut m, &state, STATUS_SUCCESS, &empty_pkt),
        ReadCompletion::Handled {
            class: LowerReadClass::Report { length: 4 },
            length: 4,
            delivery: Some(ReportDelivery::Completed {
                contact_count: 1,
                button: 0,
                failure: Some((DeliveryStep::Copy, STATUS_BUFFER_TOO_SMALL)),
            }),
        }
    );
    assert_eq!(
        count(&m.fw.calls, "WdfDeviceSetFailed"),
        0,
        "{:?}",
        m.fw.calls
    );
    assert_eq!(
        completed(&m, bad_upper),
        Some((STATUS_BUFFER_TOO_SMALL, INFO_IN))
    );

    // Frame 3: the next upper read receives the liftoff.
    let next_req = read_report(&state, &mut m);
    assert_eq!(
        class_of(complete_newest(&mut m, &state, STATUS_SUCCESS, &empty_pkt)),
        Some(LowerReadClass::Report { length: 4 })
    );
    assert_eq!(completed(&m, next_req), Some((0, PTP_REPORT_LEN)));
    let report = &m.fw.uppers[&next_req].output;
    assert_eq!(
        (report[1] & 0x02, report[48]),
        (0x00, 1),
        "liftoff frame delivered to the next upper read"
    );
}

/// The work item issues the backlog while the dispatch path is between parking an upper read and
/// registering its lower read.
fn backlog_during_the_issue(io: &mut Bt) {
    io.during_format = None;
    let state = io.ext.state.clone().expect("the test sets the state");
    assert_eq!(recovery_work_item(io, &state), None);
}

/// HF-X2: the dispatch path and the backlog both see the new upper read without a lower read.
/// The decision under the lock lets only one of them issue it; the other's read is deleted unsent
/// (before, both were sent, and the extra one later dropped a report).
#[test]
fn one_upper_read_gets_one_lower_read_when_the_backlog_runs_meanwhile() {
    let state = Rc::new(DeviceState::new());
    let mut m = crate::model::device();
    m.ext.state = Some(Rc::clone(&state));
    start(&state, &mut m);
    m.during_format = Some(backlog_during_the_issue);
    let _upper = read_report(&state, &mut m);
    assert_eq!((in_flight(&m), pending_reads(&m).len()), (1, 1));
    assert_eq!(count(&m.fw.calls, "WdfRequestSend"), 1);
    assert_eq!(
        count(&m.fw.calls, "WdfObjectDelete"),
        2,
        "the refused read and its memory"
    );
}

/// A Bluetooth packet of report `0x31` with `fingers` touching (hardware IDs 1 and up) and the
/// button pressed or not.
fn touch_packet(fingers: u8, button: bool) -> Vec<u8> {
    let mut packet = vec![0x31, u8::from(button), 0, 0];
    for id in 1..=fingers {
        let mut record = [0_u8; 9];
        record[4] = 30; // tip pressure > 0
        record[8] = id;
        packet.extend_from_slice(&record);
    }
    packet
}

/// A delivered report carries the `ContactCount` and `IsButtonClicked` of the report the host got
/// (traced as `InputReport`), not the decoded count and button: a liftoff reports the lifted
/// contact, more than five contacts report five, and selective reporting clears what it turns off.
#[test]
fn a_delivered_report_carries_what_the_host_got() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let mut deliver = |state: &DeviceState, packet: &[u8]| {
        let upper = read_report(state, &mut m);
        let _calls = m.take_calls();
        let completion = complete_newest(&mut m, state, STATUS_SUCCESS, packet);
        let output = &m.fw.uppers[&upper].output;
        let host = (output[48], output[49]);
        let ReadCompletion::Handled {
            delivery:
                Some(ReportDelivery::Completed {
                    contact_count,
                    button,
                    failure: None,
                }),
            ..
        } = completion
        else {
            panic!("{completion:?}");
        };
        assert_eq!((contact_count, button), host, "the report the host got");
        host
    };
    // (decoded contacts, decoded button) -> (ContactCount, IsButtonClicked).
    assert_eq!(deliver(&state, &touch_packet(1, true)), (1, 1), "a click");
    assert_eq!(
        deliver(&state, &touch_packet(0, false)),
        (1, 0),
        "the liftoff"
    );
    assert_eq!(deliver(&state, &touch_packet(0, false)), (0, 0), "nothing");
    assert_eq!(
        deliver(&state, &touch_packet(6, false)),
        (5, 0),
        "six contacts"
    );
    // Surface off, button on.
    state
        .reporting()
        .apply(decode_set_feature(0x06, &[0x06, 2]).unwrap());
    assert_eq!(
        deliver(&state, &touch_packet(2, true)),
        (0, 1),
        "surface off"
    );
    // Surface on, button off.
    state
        .reporting()
        .apply(decode_set_feature(0x06, &[0x06, 1]).unwrap());
    assert_eq!(
        deliver(&state, &touch_packet(2, true)),
        (2, 0),
        "button off"
    );
}
