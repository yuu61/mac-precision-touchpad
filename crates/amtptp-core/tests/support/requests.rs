//! The requests a driver answers from its own data (`amtptp_core::io::requests`) on the recording
//! model: the output of an upper request and the `HID_XFER_PACKET` of a feature request.
//!
//! The KMDF behaviour is the one the SPI fixtures' stubs model (`tests/spi/fixtures/README.md`):
//! `WdfRequestRetrieveOutputBuffer(min)` fails with `STATUS_BUFFER_TOO_SMALL` for a buffer of length 0
//! or shorter than `min`; the packet is what `Irp->UserBuffer` points to.

use amtptp_core::hid::feature::{GetFeaturePacket, SET_FEATURE_READ_LEN, SetFeaturePacket};
use amtptp_core::hid::status::{NtStatus, STATUS_BUFFER_TOO_SMALL};
use amtptp_core::io::requests::{HidRequests, RequestOutput};

use super::{Model, Upper, st};

/// The `HID_XFER_PACKET` behind `Irp->UserBuffer` of a feature request.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_field_names, reason = "the fields of HID_XFER_PACKET")]
pub struct XferPacket {
    pub report_id: u8,
    /// `reportBufferLen`, as declared.
    pub report_buffer_len: u32,
    /// `reportBuffer` as allocated (it may be longer or shorter than declared); `None` for NULL.
    pub report_buffer: Option<Vec<u8>>,
}

impl XferPacket {
    /// A packet whose `reportBuffer` is `buffer`, `report_buffer_len` bytes as declared.
    pub fn new(report_id: u8, report_buffer_len: usize, buffer: Vec<u8>) -> Self {
        Self {
            report_id,
            report_buffer_len: u32::try_from(report_buffer_len).expect("reportBufferLen"),
            report_buffer: Some(buffer),
        }
    }

    /// The same with a NULL `reportBuffer`.
    pub fn null_report_buffer(report_id: u8, report_buffer_len: usize) -> Self {
        Self {
            report_buffer: None,
            ..Self::new(report_id, report_buffer_len, Vec::new())
        }
    }
}

impl<X, S> RequestOutput for Model<X, S> {
    type Request = Upper;
    type Memory = Upper;

    fn retrieve_output_memory(&mut self, request: Upper) -> Result<Upper, NtStatus> {
        self.fw.retrieve_output_memory(request)
    }

    fn copy_to_memory(&mut self, memory: Upper, bytes: &[u8]) -> NtStatus {
        self.fw.copy_to_memory(memory, bytes)
    }

    fn set_information(&mut self, request: Upper, information: usize) {
        self.fw.set_information(request, information);
    }
}

impl<X, S> HidRequests for Model<X, S> {
    fn retrieve_output_buffer(
        &mut self,
        request: Upper,
        minimum_length: usize,
    ) -> Result<&mut [u8], NtStatus> {
        let length = self.fw.uppers[&request].output.len();
        let status = if length == 0 || length < minimum_length {
            STATUS_BUFFER_TOO_SMALL
        } else {
            0
        };
        self.call(format!(
            "WdfRequestRetrieveOutputBuffer(u{request},min={minimum_length})={}",
            st(status)
        ));
        if status != 0 {
            return Err(status);
        }
        let output = &mut self.fw.uppers.get_mut(&request).expect("a request").output;
        Ok(&mut output[..minimum_length])
    }

    fn get_feature_packet(&mut self, request: Upper) -> Option<GetFeaturePacket> {
        self.read_packet(request).map(|packet| GetFeaturePacket {
            report_id: packet.report_id,
            report_buffer_len: packet.report_buffer_len,
            report_buffer_present: packet.report_buffer.is_some(),
        })
    }

    fn write_feature_report(&mut self, request: Upper, report: &[u8]) -> bool {
        let packet = self
            .fw
            .packets
            .get_mut(&request)
            .expect("the packet of a GET_FEATURE");
        let declared = packet.report_buffer_len as usize;
        let Some(buffer) = packet.report_buffer.as_mut() else {
            return false;
        };
        if report.len() > declared {
            return false;
        }
        // An allocation shorter than it declares cannot take the report either.
        buffer
            .get_mut(..report.len())
            .map(|destination| destination.copy_from_slice(report))
            .is_some()
    }

    fn set_feature_packet(&mut self, request: Upper) -> Option<SetFeaturePacket> {
        let packet = self.read_packet(request)?;
        let take = (packet.report_buffer_len as usize).min(SET_FEATURE_READ_LEN);
        let report = packet.report_buffer.as_ref().map(|buffer| {
            let mut prefix = [0; SET_FEATURE_READ_LEN];
            prefix[..take].copy_from_slice(
                buffer
                    .get(..take)
                    .expect("the allocation holds the bytes read"),
            );
            prefix
        });
        Some(SetFeaturePacket {
            report_id: packet.report_id,
            report_buffer_len: packet.report_buffer_len,
            report,
        })
    }
}
