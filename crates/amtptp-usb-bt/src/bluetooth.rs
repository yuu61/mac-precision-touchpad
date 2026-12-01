//! Magic Trackpad transport state, input decoding and HID report handling.

pub mod bth;
pub mod config;
mod descriptor;
mod feature;
mod input;
pub mod io;
mod magic_trackpad;
mod state;

pub use descriptor::{DEVICE_ATTRIBUTES, DEVICE_VERSION, HID_DESCRIPTOR, REPORT_DESCRIPTOR};
pub use feature::decode_set_feature;
pub use input::{REPORT_BUFFER_SIZE, build_report, classify_lower_read, finish_tracked_report};
pub use magic_trackpad::{
    BUTTON_OFFSET, HEADER_LEN, HID_XFER_PACKET_SIZE, MODE_SWITCH, ModeSwitch,
    XFER_REPORT_BUFFER_LEN_OFFSET, XFER_REPORT_BUFFER_OFFSET, XFER_REPORT_ID_OFFSET,
    decode_raw_packet,
};
pub use state::{
    DeviceSnapshot, DeviceState, LowerReadClass, MAX_IMMEDIATE_READ_RETRIES, Power, PowerState,
    ReadAction, SwitchCaller, SwitchFinished, SwitchStart, SwitchTicket,
};
