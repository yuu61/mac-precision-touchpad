//! Shared fixture parsing, and the comparison of the framework calls the port makes with the ones the
//! C oracle recorded (`tests/bluetooth/fixtures/README.md`).
#![allow(
    dead_code,
    reason = "Each integration test target uses a different subset of these helpers"
)]

use amtptp_usb_bt::bluetooth::NtStatus;

mod calls;
mod fixture;

pub use calls::{MODE_SWITCH, c_calls, port_calls};
pub use fixture::{
    Rec, Tally, ev_args, ev_name_result, events, is_bluetooth_trackpad, load, num, parse_state, st,
    started, state_identity, status, to_hex,
};

/// Information preset on every upper request (README 2.2).
pub const INFO_IN: usize = 23130;

// Fault statuses (README 5).
pub const RESOURCE_FAIL: NtStatus = 0xC000_009A_u32 as i32;
pub const FORMAT_FAIL: NtStatus = 0xC000_0184_u32 as i32;
pub const SEND_FAIL: NtStatus = 0xC000_009D_u32 as i32;
pub const EXEC_LEVEL_FAIL: NtStatus = 0xC020_0225_u32 as i32;
pub const TRUE_STATUS_FAIL: NtStatus = 0xC000_0001_u32 as i32;
