//! The internal-IOCTL dispatchers (`amtptp_usb_bt::usb::dispatch`) on the recording model: the
//! helpers the replays and the golden tests send their requests with, and what no C record shows:
//! the move to the passive-level queue and `GET_STRING` (KM-X13).

use amtptp_core::hid::ioctl::{
    IOCTL_HID_ACTIVATE_DEVICE, IOCTL_HID_GET_DEVICE_ATTRIBUTES, IOCTL_HID_GET_DEVICE_DESCRIPTOR,
    IOCTL_HID_GET_FEATURE, IOCTL_HID_GET_REPORT_DESCRIPTOR, IOCTL_HID_GET_STRING,
    IOCTL_HID_READ_REPORT, IOCTL_HID_SET_FEATURE, InternalIoctl,
};
use amtptp_core::hid::status::{
    Completion, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_STATE, STATUS_NOT_SUPPORTED,
};
use amtptp_core::io::requests::Answer;
use amtptp_usb_bt::usb::dispatch::{
    Dispatched, PassiveDispatched, dispatch_internal_ioctl, dispatch_passive_ioctl,
};
use amtptp_usb_bt::usb::hid::UsbStringIndexes;
use amtptp_usb_bt::usb::state::DeviceState;

use super::fake::FakeHw;
use super::model::framework::Upper;
use super::model::framework::requests::XferPacket;
use super::model::{Usb, completion};

/// `GET_FEATURE` with `packet` behind its `UserBuffer` (`None`: NULL), answered by the default
/// queue's dispatcher.
pub fn get_feature(
    io: &mut Usb,
    state: &DeviceState,
    output_buffer_length: usize,
    packet: Option<XferPacket>,
) -> (Upper, Completion) {
    let request = io.new_feature_request(packet);
    let dispatched = dispatch_internal_ioctl(
        io,
        state,
        request,
        output_buffer_length,
        IOCTL_HID_GET_FEATURE,
    );
    assert!(matches!(
        dispatched,
        Dispatched::Answered(Answer::GetFeature(_))
    ));
    (request, completion(io, request).expect("completed"))
}

/// `SET_FEATURE` with `packet` behind its `UserBuffer` (`None`: NULL): moved to the passive-level
/// queue, then answered there with `hw`'s transfers.
pub fn set_feature(
    io: &mut Usb,
    state: &DeviceState,
    hw: &mut FakeHw,
    input_buffer_length: usize,
    packet: Option<XferPacket>,
) -> (Upper, Completion) {
    let request = io.new_feature_request(packet);
    let moved = dispatch_internal_ioctl(io, state, request, 0, IOCTL_HID_SET_FEATURE);
    assert_eq!(moved, Dispatched::Passive(0));
    assert_eq!(io.ext.passive.pop(), Some(request));
    let dispatched = dispatch_passive_ioctl(
        io,
        hw,
        state,
        request,
        input_buffer_length,
        IOCTL_HID_SET_FEATURE,
    );
    assert!(matches!(dispatched, PassiveDispatched::SetFeature(_)));
    (request, completion(io, request).expect("completed"))
}

/// `SET_FEATURE` of the report `report` (`reportBufferLen` its length).
pub fn set_report(
    io: &mut Usb,
    state: &DeviceState,
    hw: &mut FakeHw,
    report_id: u8,
    report: &[u8],
) -> Completion {
    let packet = XferPacket::new(report_id, report.len(), report.to_vec());
    set_feature(io, state, hw, 16, Some(packet)).1
}

/// `GET_FEATURE` into the non-NULL report buffer `buf`, declared as `buf.len()` bytes.
pub fn get_feature_into(output_buffer_length: usize, report_id: u8, buf: &mut [u8]) -> Completion {
    let mut io = Usb::default();
    let packet = XferPacket::new(report_id, buf.len(), buf.to_vec());
    let (request, completion) = get_feature(
        &mut io,
        &DeviceState::new(),
        output_buffer_length,
        Some(packet),
    );
    buf.copy_from_slice(io.report_buffer(request).expect("a report buffer"));
    completion
}

/// `GET_STRING` in English for the string ID `id` (0x0E manufacturer, 0x0F product, 0x10
/// serial), with an output buffer of `output_len` bytes: the request's calls and completion.
fn get_string(io: &mut Usb, id: usize, output_len: usize) -> (Vec<String>, Completion, Vec<u8>) {
    let state = DeviceState::new();
    let mut hw = FakeHw::new(0x0265);
    let request = io.new_upper(vec![0xcc; output_len]);
    io.ext.string_ids.insert(request, (0x0409 << 16) | id);
    let moved = dispatch_internal_ioctl(io, &state, request, output_len, IOCTL_HID_GET_STRING);
    assert_eq!(moved, Dispatched::Passive(0));
    let _moved = io.take_calls();
    let dispatched = dispatch_passive_ioctl(io, &mut hw, &state, request, 0, IOCTL_HID_GET_STRING);
    let completion = completion(io, request).expect("completed");
    assert_eq!(dispatched, PassiveDispatched::String(completion.status));
    assert_eq!(hw.take_logs().1, "-", "no transfer of the driver's");
    let output = io.fw.uppers[&request].output.clone();
    (io.take_calls(), completion, output)
}

fn with_strings() -> Usb {
    let mut io = Usb::default();
    io.ext.string_indexes = Some(UsbStringIndexes {
        manufacturer: 1,
        product: 2,
        serial_number: 0,
    });
    io.ext.usb_strings.insert(1, Ok((vec![65, 66, 0, 0x5a], 3)));
    io.ext.usb_strings.insert(2, Err(STATUS_BUFFER_TOO_SMALL));
    io
}

/// The string is queried in the request's language and copied with one NUL, last; the output is
/// not touched before the reply is known.
#[test]
fn get_string_copies_the_reply_last() {
    let (calls, c, output) = get_string(&mut with_strings(), 0x0E, 8);
    assert_eq!(
        calls,
        [
            "WdfUsbTargetDeviceQueryString(index=1,lang=0409)=00000000",
            "WdfRequestRetrieveOutputMemory(u1)=00000000",
            "WdfMemoryCopyFromBuffer(u1,len=6)=00000000",
            "WdfRequestSetInformation(u1,6)",
            "WdfRequestComplete(u1,00000000,info=6)",
        ]
    );
    assert_eq!(c, Completion::success(6));
    assert_eq!(output, [65, 0, 66, 0, 0, 0, 0xcc, 0xcc]);

    // An output that cannot take the reply fails with the framework's status.
    let (calls, c, output) = get_string(&mut with_strings(), 0x0E, 5);
    assert_eq!(calls[2], "WdfMemoryCopyFromBuffer(u1,len=6)=c0000023");
    assert_eq!(calls.len(), 4, "no Information");
    assert_eq!(c, Completion::status(STATUS_BUFFER_TOO_SMALL));
    assert_eq!(output, [0xcc; 5]);
}

/// Each step that fails completes the request with its status and makes no later call.
#[test]
fn get_string_stops_at_the_first_failure() {
    let mut no_device = Usb::default();
    let (calls, c, _) = get_string(&mut no_device, 0x0E, 8);
    assert_eq!(c, Completion::status(STATUS_INVALID_DEVICE_STATE));
    assert_eq!(calls, ["WdfRequestComplete(u1,c0000184,info=0)"]);

    // Another ID, and a string the device does not have, are not supported: nothing is queried.
    for id in [0x11, 0x10] {
        let (calls, c, _) = get_string(&mut with_strings(), id, 8);
        assert_eq!(c, Completion::status(STATUS_NOT_SUPPORTED), "{id:#x}");
        assert_eq!(calls, ["WdfRequestComplete(u1,c00000bb,info=0)"], "{id:#x}");
    }

    // The query's status, before the output is retrieved.
    let (calls, c, _) = get_string(&mut with_strings(), 0x0F, 8);
    assert_eq!(c, Completion::status(STATUS_BUFFER_TOO_SMALL));
    assert_eq!(
        calls,
        [
            "WdfUsbTargetDeviceQueryString(index=2,lang=0409)=c0000023",
            "WdfRequestComplete(u1,c0000023,info=0)",
        ]
    );

    // A reply without a NUL in `NumCharacters` + 1 units.
    let mut unterminated = with_strings();
    unterminated
        .ext
        .usb_strings
        .insert(1, Ok((vec![65, 66], 1)));
    let (calls, c, _) = get_string(&mut unterminated, 0x0E, 8);
    assert_eq!(c, Completion::status(STATUS_INVALID_DEVICE_STATE));
    assert_eq!(calls.len(), 2, "{calls:?}");

    // A zero-length output: the retrieval's status, after the query.
    let (calls, c, _) = get_string(&mut with_strings(), 0x0E, 0);
    assert_eq!(c, Completion::status(STATUS_BUFFER_TOO_SMALL));
    assert_eq!(calls[1], "WdfRequestRetrieveOutputMemory(u1)=c0000023");
}

/// `GET_STRING` and `SET_FEATURE` move to the passive-level queue; a move the framework refuses
/// completes the request with its status, untouched.
#[test]
fn the_passive_queue_takes_strings_and_set_feature() {
    for code in [IOCTL_HID_GET_STRING, IOCTL_HID_SET_FEATURE] {
        let mut io = Usb::default();
        let request = io.new_feature_request(None);
        let state = DeviceState::new();
        assert_eq!(
            dispatch_internal_ioctl(&mut io, &state, request, 16, code),
            Dispatched::Passive(0)
        );
        assert_eq!(io.ext.passive, [request]);
        assert_eq!(completion(&io, request), None);
        assert_eq!(io.fw.packet_reads, 0, "the packet is read there");

        let mut refused = Usb::default();
        refused.ext.passive_forward = STATUS_INVALID_DEVICE_STATE;
        let request = refused.new_feature_request(None);
        assert_eq!(
            dispatch_internal_ioctl(&mut refused, &state, request, 16, code),
            Dispatched::Passive(STATUS_INVALID_DEVICE_STATE)
        );
        assert_eq!(
            refused.take_calls(),
            [
                "WdfRequestForwardToIoQueue(u1,passive)=c0000184",
                "WdfRequestComplete(u1,c0000184,info=0)",
            ]
        );
    }
}

/// The passive-level queue answers only what the default queue moves there.
#[test]
fn the_passive_queue_refuses_other_codes() {
    for code in [
        IOCTL_HID_GET_DEVICE_DESCRIPTOR,
        IOCTL_HID_GET_DEVICE_ATTRIBUTES,
        IOCTL_HID_GET_REPORT_DESCRIPTOR,
        IOCTL_HID_READ_REPORT,
        IOCTL_HID_GET_FEATURE,
        IOCTL_HID_ACTIVATE_DEVICE,
    ] {
        let ioctl = InternalIoctl::from_code(code);
        let mut io = Usb::default();
        let request = io.new_feature_request(None);
        let mut hw = FakeHw::new(0x0265);
        let dispatched =
            dispatch_passive_ioctl(&mut io, &mut hw, &DeviceState::new(), request, 16, code);
        assert_eq!(dispatched, PassiveDispatched::NotSupported, "{ioctl:?}");
        assert_eq!(
            io.take_calls(),
            ["WdfRequestComplete(u1,c00000bb,info=0)"],
            "{ioctl:?}"
        );
        assert_eq!(io.fw.packet_reads, 0, "{ioctl:?}");
    }
}
