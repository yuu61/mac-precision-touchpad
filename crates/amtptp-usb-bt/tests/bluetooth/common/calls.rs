//! The framework calls of a C oracle record (`ev`) in the notation of the recording model, so a
//! replay can compare them, in order, with the calls the port made.
//!
//! The port makes the C driver's calls with three deliberate differences, which the translation
//! applies:
//! - the mode switch is one synchronous `IOCTL_HID_SET_FEATURE` to the data source
//!   ([`MODE_SWITCH`]). C built a request for the PDO in up to six calls (`WdfRequestCreate` ...
//!   `WdfObjectDelete(cfg_req)`);
//! - a lower read is formatted as a read of the data source (`WdfIoTargetFormatRequestForRead`).
//!   C formatted the minidriver `IOCTL_HID_READ_REPORT`;
//! - calls the port makes and C did not are left out of the comparison ([`PORT_ONLY_CALLS`]).
//!
//! The model numbers the lower reads and their memory (`l1`, `m1`); the C harness names every one
//! `lower_read` and `lower_mem`. Both sides are compared without the numbers.

use super::fixture::{ev_args, ev_name_result};

/// The mode switch, without its report and its status (a replay checks those from the record's own
/// fields).
pub const MODE_SWITCH: &str = "WdfIoTargetSendIoctlSynchronously";

/// Framework calls the port makes and the C driver did not.
const PORT_ONLY_CALLS: [&str; 7] = [
    // The data source's opening (C read the Bluetooth device through the HIDCLASS detour).
    "WdfIoTargetOpen",
    "SourceOpened",
    // The flush of the source's queue after a configuring mode switch. It is filtered before a call
    // of this prefix is taken for the mode switch ([`MODE_SWITCH`]).
    "WdfIoTargetSendIoctlSynchronously(FLUSH_QUEUE",
    // The backlog: one lower read per parked upper read that has none.
    "WdfIoQueueGetState",
    // D0Exit and the closing of the data source stop the timer and cancel the reads in flight
    // (HF-B14).
    "WdfTimerStop",
    "WdfObjectReference",
    "WdfRequestCancelSentRequest",
];

fn arg<'a>(args: &'a [(String, String)], key: &str, event: &str) -> &'a str {
    args.iter()
        .find(|(k, _)| k == key)
        .map_or_else(|| panic!("{event}: no {key}"), |(_, v)| v.as_str())
}

/// `upper3` -> `u3`.
fn upper_label(name: &str) -> String {
    let number = name
        .strip_prefix("upper")
        .unwrap_or_else(|| panic!("upper request {name}"));
    format!("u{number}")
}

/// `0xc0000023` -> `c0000023`.
fn status_text(value: &str) -> &str {
    value
        .strip_prefix("0x")
        .unwrap_or_else(|| panic!("status {value}"))
}

/// The model's call for one C event outside a mode switch. `upper` is the upper request the record
/// named last: the C harness prints its output memory as `upper_mem`.
fn translate(event: &str, upper: &mut String) -> String {
    let (name, result) = ev_name_result(event);
    let args = ev_args(event);
    let result = result.unwrap_or_default();
    if let Some((_, request)) = args.iter().find(|(key, _)| key == "req")
        && request.starts_with("upper")
    {
        *upper = upper_label(request);
    }
    match name.as_str() {
        "WdfRequestCreate" | "WdfMemoryCreateFromLookaside" => {
            let object = if name == "WdfRequestCreate" { "l" } else { "m" };
            match status_text(&result) {
                "00000000" => format!("{name}={object}"),
                failed => format!("{name}={failed}"),
            }
        }
        "WdfIoTargetFormatRequestForInternalIoctl" => {
            assert_eq!(arg(&args, "req", event), "lower_read", "{event}");
            format!(
                "WdfIoTargetFormatRequestForRead(l,m)={}",
                status_text(&result)
            )
        }
        "WdfRequestSetCompletionRoutine" => format!("{name}(l)"),
        "WdfRequestSend" => {
            assert_eq!(arg(&args, "req", event), "lower_read", "{event}");
            format!("{name}(l)={}", u8::from(result == "TRUE"))
        }
        "WdfObjectDelete" => match arg(&args, "obj", event) {
            "lower_read" => format!("{name}(l)"),
            "lower_mem" => format!("{name}(m)"),
            other => panic!("{event}: unknown object {other}"),
        },
        "WdfIoQueueRetrieveNextRequest" => match result.split_once(':') {
            Some((_, request)) => {
                *upper = upper_label(request);
                format!("{name}={upper}")
            }
            None => format!("{name}={}", status_text(&result)),
        },
        "KeQueryPerformanceCounter" | "WdfWorkItemEnqueue" => name,
        "WdfRequestForwardToIoQueue" | "WdfRequestRetrieveOutputMemory" => {
            format!("{name}({upper})={}", status_text(&result))
        }
        "WdfMemoryCopyFromBuffer" => format!(
            "{name}({upper},len={})={}",
            arg(&args, "len", event),
            status_text(&result)
        ),
        "WdfRequestSetInformation" => {
            format!("{name}({upper},{})", arg(&args, "info", event))
        }
        "WdfRequestComplete" => format!(
            "{name}({upper},{},info={})",
            status_text(arg(&args, "status", event)),
            arg(&args, "info", event)
        ),
        "WdfRequestRetrieveOutputBuffer" => format!(
            "{name}({upper},min={})={}",
            arg(&args, "min", event),
            status_text(&result)
        ),
        "WdfTimerStart" => format!("{name}(recovery,{})", arg(&args, "due", event)),
        "WdfDeviceSetFailed" => match arg(&args, "action", event) {
            "attempt_restart" => format!("{name}(AttemptRestart)"),
            other => panic!("{event}: unknown action {other}"),
        },
        other => panic!("no translation for the C call {other}: {event}"),
    }
}

/// The calls the port is expected to make for the C events `events`, in the notation of
/// [`port_calls`].
pub fn c_calls(events: &[String]) -> Vec<String> {
    let mut calls = Vec::new();
    let mut in_mode_switch = false;
    let mut upper = String::new();
    for event in events {
        if event.starts_with("WdfRequestCreate(attrs=null,") {
            calls.push(MODE_SWITCH.to_owned());
            // A request that was created is deleted at the end of the mode switch.
            in_mode_switch = event.ends_with("=0x00000000");
        } else if in_mode_switch {
            in_mode_switch = event != "WdfObjectDelete(obj=cfg_req)";
        } else {
            calls.push(translate(event, &mut upper));
        }
    }
    assert!(!in_mode_switch, "a mode switch without its end: {events:?}");
    calls
}

/// `call` without the numbers of the lower reads and their memory (`l12` -> `l`, `m12` -> `m`).
fn without_lower_numbers(call: &str) -> String {
    let mut out = String::with_capacity(call.len());
    let mut chars = call.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        out.push(c);
        if matches!(c, 'l' | 'm')
            && matches!(previous, '(' | ',' | '=')
            && chars.peek().is_some_and(char::is_ascii_digit)
        {
            let mut digits = String::new();
            while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                digits.push(digit);
            }
            // Not a handle after all (`len=50` never gets here: `e` follows its `l`).
            if !matches!(chars.peek(), None | Some(')' | ',')) {
                out.push_str(&digits);
            }
        }
        previous = c;
    }
    out
}

/// The calls the port made (the model's log), as [`c_calls`] writes them: without the calls only
/// the port makes, the mode switch by its name alone, the lower reads without their numbers.
pub fn port_calls(calls: &[String]) -> Vec<String> {
    calls
        .iter()
        .filter(|call| !PORT_ONLY_CALLS.iter().any(|only| call.starts_with(only)))
        .map(|call| {
            if call.starts_with(MODE_SWITCH) {
                MODE_SWITCH.to_owned()
            } else {
                without_lower_numbers(call)
            }
        })
        .collect()
}

#[test]
fn lower_numbers_are_dropped_and_nothing_else() {
    for (call, expected) in [
        ("WdfRequestCreate=l12", "WdfRequestCreate=l"),
        (
            "WdfIoTargetFormatRequestForRead(l3,m4)=00000000",
            "WdfIoTargetFormatRequestForRead(l,m)=00000000",
        ),
        ("WdfObjectDelete(m7)", "WdfObjectDelete(m)"),
        ("WdfRequestSend(l1)=1", "WdfRequestSend(l)=1"),
        (
            "WdfMemoryCopyFromBuffer(u1,len=50)=00000000",
            "WdfMemoryCopyFromBuffer(u1,len=50)=00000000",
        ),
        (
            "WdfRequestRetrieveOutputBuffer(u1,min=32)=00000000",
            "WdfRequestRetrieveOutputBuffer(u1,min=32)=00000000",
        ),
    ] {
        assert_eq!(without_lower_numbers(call), expected);
    }
}
