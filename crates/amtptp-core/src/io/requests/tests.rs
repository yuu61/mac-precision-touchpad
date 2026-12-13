extern crate std;

use std::vec;
use std::vec::Vec;

use super::*;
use crate::domain::Reporting;
use crate::hid::feature::DEVICE_CAPS_REPORT;
use crate::hid::status::{STATUS_INVALID_BUFFER_SIZE, STATUS_NOT_FOUND, STATUS_NOT_SUPPORTED};

/// One request and the calls made on it.
#[derive(Default)]
struct Fake {
    calls: Vec<&'static str>,
    output: Vec<u8>,
    memory_fault: Option<NtStatus>,
    information: Option<usize>,
    /// `UserBuffer`: the report ID, `reportBufferLen` and `reportBuffer` (`None`: NULL).
    packet: Option<(u8, u32, Option<Vec<u8>>)>,
    /// The report buffer cannot be written.
    write_fails: bool,
}

impl RequestOutput for Fake {
    type Request = ();
    type Memory = ();

    fn retrieve_output_memory(&mut self, (): ()) -> Result<(), NtStatus> {
        self.calls.push("retrieve_output_memory");
        self.memory_fault.map_or(Ok(()), Err)
    }

    fn copy_to_memory(&mut self, (): (), bytes: &[u8]) -> NtStatus {
        self.calls.push("copy_to_memory");
        match self.output.get_mut(..bytes.len()) {
            Some(output) => {
                output.copy_from_slice(bytes);
                STATUS_SUCCESS
            }
            None => STATUS_BUFFER_TOO_SMALL,
        }
    }

    fn set_information(&mut self, (): (), information: usize) {
        self.calls.push("set_information");
        self.information = Some(information);
    }
}

impl HidRequests for Fake {
    fn retrieve_output_buffer(
        &mut self,
        (): (),
        minimum_length: usize,
    ) -> Result<&mut [u8], NtStatus> {
        self.calls.push("retrieve_output_buffer");
        if self.output.is_empty() || self.output.len() < minimum_length {
            return Err(STATUS_BUFFER_TOO_SMALL);
        }
        Ok(&mut self.output[..minimum_length])
    }

    fn get_feature_packet(&mut self, (): ()) -> Option<GetFeaturePacket> {
        self.calls.push("get_feature_packet");
        let (report_id, report_buffer_len, buffer) = self.packet.as_ref()?;
        Some(GetFeaturePacket {
            report_id: *report_id,
            report_buffer_len: *report_buffer_len,
            report_buffer_present: buffer.is_some(),
        })
    }

    fn write_feature_report(&mut self, (): (), report: &[u8]) -> bool {
        self.calls.push("write_feature_report");
        let Some((_, length, Some(buffer))) = self.packet.as_mut() else {
            return false;
        };
        if self.write_fails || report.len() > *length as usize {
            return false;
        }
        buffer[..report.len()].copy_from_slice(report);
        true
    }

    fn set_feature_packet(&mut self, (): ()) -> Option<SetFeaturePacket> {
        self.calls.push("set_feature_packet");
        let (report_id, _, buffer) = self.packet.as_ref()?;
        Some(SetFeaturePacket::from_report(
            *report_id,
            buffer.as_deref()?,
        ))
    }
}

fn with_output(length: usize) -> Fake {
    Fake {
        output: vec![0xcc; length],
        ..Fake::default()
    }
}

fn with_packet(report_id: u8, report_buffer_len: u32, buffer: Option<Vec<u8>>) -> Fake {
    Fake {
        packet: Some((report_id, report_buffer_len, buffer)),
        ..Fake::default()
    }
}

#[test]
fn a_descriptor_is_copied_after_the_output_memory_is_retrieved() {
    let mut io = with_output(10);
    assert_eq!(copy_descriptor(&mut io, (), || Ok(&[1, 2, 3])), Ok(()));
    assert_eq!(
        io.calls,
        [
            "retrieve_output_memory",
            "copy_to_memory",
            "set_information"
        ]
    );
    assert_eq!(io.output[..4], [1, 2, 3, 0xcc]);
    assert_eq!(io.information, Some(3));
}

#[test]
fn a_failed_retrieval_decides_before_the_descriptor_is_chosen() {
    let mut io = Fake {
        memory_fault: Some(STATUS_BUFFER_TOO_SMALL),
        ..Fake::default()
    };
    let mut chosen = false;
    let result = copy_descriptor(&mut io, (), || {
        chosen = true;
        Err(STATUS_NOT_FOUND)
    });
    assert_eq!(
        result,
        Err(Failure {
            step: Step::RetrieveOutputMemory,
            status: STATUS_BUFFER_TOO_SMALL,
        })
    );
    assert!(!chosen);
    assert_eq!(io.information, None);

    let mut io = with_output(10);
    assert_eq!(
        copy_descriptor(&mut io, (), || Err(STATUS_NOT_FOUND)),
        Err(Failure {
            step: Step::Descriptor,
            status: STATUS_NOT_FOUND,
        })
    );
    assert_eq!(io.calls, ["retrieve_output_memory"]);
}

#[test]
fn a_descriptor_that_does_not_fit_sets_no_information() {
    let mut io = with_output(2);
    assert_eq!(
        copy_descriptor(&mut io, (), || Ok(&[1, 2, 3])),
        Err(Failure {
            step: Step::CopyToMemory,
            status: STATUS_BUFFER_TOO_SMALL,
        })
    );
    assert_eq!(io.information, None);
    assert_eq!(io.output, [0xcc; 2]);
}

#[test]
fn the_attributes_fill_the_whole_structure() {
    let attributes = HidDeviceAttributes {
        vendor_id: 0x8910,
        product_id: 0x0265,
        version_number: 0x0100,
    };
    let mut io = with_output(40);
    assert_eq!(get_device_attributes(&mut io, (), attributes), Ok(()));
    assert_eq!(io.output[..32], attributes.to_bytes());
    assert_eq!(io.output[32..], [0xcc; 8]);
    assert_eq!(io.information, Some(32));

    let mut io = with_output(31);
    assert_eq!(
        get_device_attributes(&mut io, (), attributes),
        Err(Failure {
            step: Step::RetrieveOutputBuffer,
            status: STATUS_BUFFER_TOO_SMALL,
        })
    );
    assert_eq!(io.information, None);
}

#[test]
fn get_feature_checks_the_length_then_the_user_buffer() {
    let mut io = with_packet(7, 3, Some(vec![0; 3]));
    let answer = get_feature(&mut io, (), 15);
    assert_eq!(answer.status, STATUS_BUFFER_TOO_SMALL);
    assert_eq!(answer.packet, None);
    assert_eq!(io.calls, [] as [&str; 0]);

    let mut io = Fake::default();
    let answer = get_feature(&mut io, (), 16);
    assert_eq!(answer.status, STATUS_INVALID_DEVICE_REQUEST);
    assert_eq!(answer.packet, None);
    assert_eq!(io.calls, ["get_feature_packet"]);
}

#[test]
fn get_feature_writes_the_reply_and_its_length() {
    let mut io = with_packet(7, 3, Some(vec![0xcc; 4]));
    let answer = get_feature(&mut io, (), 16);
    assert_eq!(answer.status, STATUS_SUCCESS);
    assert_eq!(answer.packet.map(|packet| packet.report_id), Some(7));
    assert_eq!(io.information, Some(DEVICE_CAPS_REPORT.len()));
    let Some((_, _, Some(buffer))) = io.packet else {
        panic!("the report buffer");
    };
    assert_eq!(buffer[..3], DEVICE_CAPS_REPORT);
    assert_eq!(buffer[3], 0xcc);

    let mut io = with_packet(9, 3, Some(vec![0xcc; 3]));
    let answer = get_feature(&mut io, (), 16);
    assert_eq!(answer.status, STATUS_NOT_SUPPORTED);
    assert_eq!(io.calls, ["get_feature_packet"]);
    assert_eq!(io.information, None);
}

#[test]
fn an_unwritten_reply_fails_the_request() {
    let mut io = with_packet(7, 3, Some(vec![0xcc; 3]));
    io.write_fails = true;
    let answer = get_feature(&mut io, (), 16);
    assert_eq!(answer.status, STATUS_INVALID_DEVICE_REQUEST);
    assert_eq!(answer.packet.map(|packet| packet.report_id), Some(7));
    assert_eq!(io.calls, ["get_feature_packet", "write_feature_report"]);
    assert_eq!(io.information, None);
}

#[test]
fn set_feature_applies_only_a_decoded_change() {
    let mut applied = None;
    let mut io = with_packet(6, 2, Some(vec![6, 0b01]));
    let answer = set_feature(&mut io, (), 16, |_, change| {
        applied = Some(change);
        STATUS_INVALID_BUFFER_SIZE
    });
    assert_eq!(answer.status, STATUS_INVALID_BUFFER_SIZE);
    assert_eq!(
        applied,
        Some(FeatureChange::SelectiveReporting(Reporting {
            surface: true,
            button: false,
        }))
    );
    assert_eq!(io.information, None);

    let mut called = false;
    let mut io = with_packet(9, 2, Some(vec![9, 0]));
    let answer = set_feature(&mut io, (), 16, |_, _| {
        called = true;
        STATUS_SUCCESS
    });
    assert_eq!(answer.status, STATUS_NOT_SUPPORTED);
    assert_eq!(answer.packet.map(|packet| packet.report_id), Some(9));

    let mut io = with_packet(4, 2, Some(vec![4, 3]));
    let answer = set_feature(&mut io, (), 15, |_, _| {
        called = true;
        STATUS_SUCCESS
    });
    assert_eq!(answer.status, STATUS_BUFFER_TOO_SMALL);
    assert_eq!(answer.packet, None);
    assert_eq!(io.calls, [] as [&str; 0]);
    assert!(!called);
}
