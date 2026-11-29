//! Power and read behavior while the vendor collection opens and closes.

use std::rc::Rc;

use super::{bluetooth, in_flight, read_report, start};
use crate::common::FORMAT_FAIL;
use crate::model::{Bt, count, device, pending_reads};
use amtptp_usb_bt::bluetooth::io::{
    d0_entry, d0_exit, recovery_timer, recovery_work_item, self_managed_io_init,
    self_managed_io_restart, source_closed, source_opened,
};
use amtptp_usb_bt::bluetooth::{DeviceState, STATUS_INVALID_DEVICE_STATE, STATUS_SUCCESS};

fn device_failures(m: &Bt) -> usize {
    count(&m.fw.calls, "WdfDeviceSetFailed")
}

/// Until the data source opens, the start sends nothing and parks the upper reads; when it opens, the
/// mode switch goes out and every parked read gets its lower read.
#[test]
fn the_source_opening_configures_the_device_and_serves_parked_reads() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert_eq!((state.vendor_id(), state.product_id()), (0x004C, 0x0265));
    assert!(!state.source_open() && !state.device_configured());
    assert!(m.fw.calls.is_empty(), "{:?}", m.fw.calls);
    let _first = read_report(&state, &mut m);
    let _second = read_report(&state, &mut m);
    assert_eq!((m.fw.parked.len(), pending_reads(&m).len()), (2, 0));

    source_opened(&mut m, &state);
    assert!(state.source_open() && state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 1);
    assert_eq!(
        m.ext.mode_switches[0].payload,
        [0xF1, 0x02, 0x01].as_slice()
    );
    assert_eq!(pending_reads(&m).len(), 2);
}

/// The source going away (query-remove) unconfigures the device and cancels the reads in flight; the
/// upper reads stay parked, and the source coming back configures the device again.
#[test]
fn the_source_closing_cancels_reads_and_reopening_reconfigures() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _first = read_report(&state, &mut m);
    assert_eq!(in_flight(&m), 1);

    assert_eq!(source_closed(&mut m, &state), 1);
    assert!(!state.source_open() && !state.device_configured());
    assert_eq!(m.cancelled_labels(), "l1");
    assert_eq!(in_flight(&m), 0);
    assert_eq!(m.fw.parked.len(), 1, "the upper read stays parked");
    // Nothing is sent while the source is closed.
    let _second = read_report(&state, &mut m);
    assert_eq!(recovery_work_item(&mut m, &state), None);
    recovery_timer(&mut m, &state);
    assert_eq!(
        pending_reads(&m),
        [1],
        "only the cancelled read is with the lower driver"
    );
    assert_eq!(m.ext.mode_switches.len(), 1);

    source_opened(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 2);
    assert_eq!(in_flight(&m), 2, "both parked reads get a lower read");
}

/// A resume before the source opened does nothing (C: HF-B11 marked the device configured and failed
/// the restart); a resume with the source open sends the mode switch.
#[test]
fn restart_waits_for_the_source() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(!state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 0);

    source_opened(&mut m, &state);
    assert!(state.device_configured());
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 2);
}

/// The source opening while the device is out of D0 only records it; the restart configures.
#[test]
fn the_source_opening_out_of_d0_waits_for_the_restart() {
    let (state, mut m) = bluetooth();
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_init(&mut m, &state), 0);
    assert_eq!(d0_exit(&mut m, &state).status, 0);
    source_opened(&mut m, &state);
    assert!(state.source_open() && !state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 0);
    assert_eq!(d0_entry(&state), 0);
    assert_eq!(self_managed_io_restart(&mut m, &state), STATUS_SUCCESS);
    assert!(state.device_configured());
    assert_eq!(m.ext.mode_switches.len(), 1);
}

/// A query-remove of the collection while a lower read is being formatted.
fn source_closes(io: &mut Bt) {
    let state = io.ext.state.clone().expect("the test sets the state");
    state.set_source_open(false);
}

/// A query-remove of the source between the target read and the format of a lower read fails the
/// format: the read is dropped quietly and the device is not restarted. The same format failure
/// with the source still open restarts it.
#[test]
fn a_source_closing_during_a_lower_read_does_not_fail_the_device() {
    let state = Rc::new(DeviceState::new());
    let mut m = device();
    start(&state, &mut m);
    m.ext.state = Some(Rc::clone(&state));
    m.during_format = Some(source_closes);
    m.faults.format = Some(STATUS_INVALID_DEVICE_STATE);
    let _req = read_report(&state, &mut m);
    assert!(!state.source_open());
    assert_eq!(device_failures(&m), 0, "{:?}", m.fw.calls);
    assert_eq!((in_flight(&m), pending_reads(&m).len()), (0, 0));
    assert_eq!(m.fw.parked.len(), 1, "the upper read stays parked");

    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    m.faults.format = Some(FORMAT_FAIL);
    let _req = read_report(&state, &mut m);
    assert_eq!(device_failures(&m), 1, "{:?}", m.fw.calls);
}

/// A lower read that finds no published target (the source just closed) sends nothing.
#[test]
fn a_lower_read_without_a_published_target_sends_nothing() {
    let (state, mut m) = bluetooth();
    start(&state, &mut m);
    let _calls = m.take_calls();
    m.ext.no_target = true;
    let _req = read_report(&state, &mut m);
    assert_eq!(m.fw.calls, ["WdfRequestForwardToIoQueue(u1)=00000000"]);
    assert_eq!((m.fw.parked.len(), in_flight(&m)), (1, 0));
}
