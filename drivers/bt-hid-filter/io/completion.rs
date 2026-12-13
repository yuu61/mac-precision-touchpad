//! `PtpFilterInputRequestCompletionCallback` (Input.c:119-253): the completion of every lower read,
//! at IRQL <= `DISPATCH_LEVEL`.
//!
//! `wdf_support::pipeline` reads the device context, `RequestMemory` and the read's ticket from the
//! request context before anything is deleted (the C code read `RequestMemory` after deleting the
//! request: HF-B10, P2), and the completion status (C ignored it: HF-B7) and `Information`. The core
//! undoes the padding of `AmtPtpBthFilter`, handles the read and deletes the request and then the
//! memory on every path. Afterwards nothing here touches the request, its context or the memory.

use amtptp_core::hid::status::NtStatus;
use amtptp_core::io::pipeline::{CompletedRead, DeliveryStep};
use amtptp_usb_bt::bluetooth::LowerReadClass;
use amtptp_usb_bt::bluetooth::io::{ReadCompletion, ReportDelivery, lower_read_completed};
use tracelogging as tlg;
use wdf_support::pipeline::{LowerReadCompletion, LowerReadOwner};

use super::Filter;
use crate::context::DeviceContext;
use crate::{KW_INPUT, PROVIDER};

impl LowerReadOwner for DeviceContext {
    fn lower_read_completed(&self, completed: LowerReadCompletion<'_>) {
        let status = completed.status;
        let mut io = Filter::new(self);
        let completion = lower_read_completed(
            &mut io,
            &self.state,
            CompletedRead {
                read: completed.read,
                memory: completed.memory,
                ticket: completed.ticket,
                status,
                information: completed.information,
                packet: completed.buffer,
            },
        );
        trace_completion(completion, status);
    }
}

/// Traces the outcomes of a lower read that are not the normal report path. The events of the
/// steps that run under the pipeline lock are written here, once it is released.
fn trace_completion(completion: ReadCompletion, status: NtStatus) {
    let ReadCompletion::Handled {
        class,
        length,
        delivery,
    } = completion
    else {
        tlg::write_event!(
            PROVIDER,
            "StaleLowerReadDropped",
            level(Verbose),
            keyword(KW_INPUT),
            win_ntstatus("Status", &status)
        );
        return;
    };
    match class {
        LowerReadClass::Failed { status } => {
            tlg::write_event!(
                PROVIDER,
                "LowerReadFailed",
                level(Warning),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        LowerReadClass::Oversize | LowerReadClass::Malformed => {
            tlg::write_event!(
                PROVIDER,
                "MalformedInput",
                level(Informational),
                keyword(KW_INPUT),
                usize("Length", &length)
            );
        }
        LowerReadClass::OtherReport { report_id } => {
            tlg::write_event!(
                PROVIDER,
                "OtherInputReportDropped",
                level(Verbose),
                keyword(KW_INPUT),
                u8_hex("ReportId", &report_id),
                usize("Length", &length)
            );
        }
        LowerReadClass::Empty | LowerReadClass::Report { .. } => {}
    }
    match delivery {
        Some(ReportDelivery::NoParkedRead(status)) => {
            // Input.c:176-180: no parked upper read, the packet is dropped.
            tlg::write_event!(
                PROVIDER,
                "InputDroppedNoParkedRead",
                level(Error),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        Some(ReportDelivery::Completed {
            contact_count,
            button,
            failure: None,
        }) => {
            // Not in C: the report the host got, as the USB driver traces it.
            tlg::write_event!(
                PROVIDER,
                "InputReport",
                level(Verbose),
                keyword(KW_INPUT),
                u8("ContactCount", &contact_count),
                u8("Button", &button)
            );
        }
        Some(ReportDelivery::Completed {
            failure: Some((DeliveryStep::OutputMemory, status)),
            ..
        }) => {
            // Input.c:228.
            tlg::write_event!(
                PROVIDER,
                "RetrieveOutputMemoryFailed",
                level(Error),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        Some(ReportDelivery::Completed {
            failure: Some((DeliveryStep::Copy, status)),
            ..
        }) => {
            // Input.c:236.
            tlg::write_event!(
                PROVIDER,
                "CopyToOutputMemoryFailed",
                level(Error),
                keyword(KW_INPUT),
                win_ntstatus("Status", &status)
            );
        }
        // The report is always made (`DeliveryStep::Report` cannot fail here).
        Some(ReportDelivery::Completed {
            failure: Some((DeliveryStep::Report, _)),
            ..
        })
        | None => {}
    }
}
