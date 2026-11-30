//! Decode USB interrupt packets into the five-slot PTP report. The reader completion that
//! delivers it is in [`crate::usb::reader`].

use amtptp_core::application::{Reporting, report_input};
use amtptp_core::domain::ContactMatching;
pub use amtptp_core::domain::ContactTracker;
use amtptp_core::hid::input::{PTP_REPORT_LEN, PtpReport};

use crate::bcm5974::input::{decode_usb_contacts, usb_button_pressed, usb_frame_contacts};
use crate::usb::config::{Firmware, TrackpadType, UsbModel};
use crate::usb::state::{DeviceState, InputGates};

pub use crate::bcm5974::input::TRACKPAD_FINGER_LEN;

/// The outcome of [`process_packet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketAction {
    /// The length gate failed: drop the packet and do not touch the `InputQueue` (the pended `READ_REPORT`
    /// stays queued).
    Discard,
    /// The report for the next parked `READ_REPORT`; if there is none, the packet is dropped.
    Deliver([u8; PTP_REPORT_LEN]),
}

/// Builds a tracked report from a raw packet (`packet.len()` = `NumBytesTransferred`), with the
/// given config row, gates, `ScanTime` and [`ContactTracker`].
#[must_use]
pub fn parse_packet(
    cfg: &UsbModel,
    packet: &[u8],
    gates: InputGates,
    scan_time: u16,
    contacts: &mut ContactTracker,
) -> PacketAction {
    action(parse_frame(cfg, packet, gates, contacts, || scan_time))
}

const fn action(report: Option<PtpReport>) -> PacketAction {
    match report {
        Some(report) => PacketAction::Deliver(report.to_bytes()),
        None => PacketAction::Discard,
    }
}

fn parse_frame<F: FnOnce() -> u16>(
    cfg: &UsbModel,
    packet: &[u8],
    gates: InputGates,
    contacts: &mut ContactTracker,
    scan_time: F,
) -> Option<PtpReport> {
    let format = cfg.profile.tp_type;
    let raw_count = usb_frame_contacts(format, packet)?;
    let count = if gates.report_touch { raw_count } else { 0 };
    let (decoded, count) = decode_usb_contacts(
        &cfg.profile,
        packet,
        count,
        (cfg.firmware == Firmware::T2).then_some(150),
    );
    let matching = if format == TrackpadType::Type5 {
        ContactMatching::HardwareId
    } else {
        ContactMatching::Position
    };
    let frame = report_input(
        contacts,
        matching,
        decoded.get(..count).unwrap_or_default(),
        u8::from(usb_button_pressed(format, packet)),
        Reporting {
            surface: gates.report_touch,
            button: gates.report_button,
        },
    );
    Some(PtpReport::from_frame(&frame, scan_time()))
}

/// Whether `packet` is a valid multitouch frame for the device's current format.
#[must_use]
pub fn is_valid_packet(state: &DeviceState, packet: &[u8]) -> bool {
    usb_frame_contacts(state.config().profile.tp_type, packet).is_some()
}

/// Whether this packet requires a passive-level mode reset (a mouse/other packet while raw mode
/// is requested).
#[must_use]
pub fn needs_mode_recovery(state: &DeviceState, packet: &[u8]) -> bool {
    state.can_recover_mode() && !is_valid_packet(state, packet)
}

/// The report of `packet` with the device's selected config, input gates and reporting clock
/// (`scan_time` samples it), or `None` if the packet is not a frame of the device's format.
pub fn frame_report<F: FnOnce() -> u16>(
    state: &DeviceState,
    contacts: &mut ContactTracker,
    packet: &[u8],
    scan_time: F,
) -> Option<PtpReport> {
    parse_frame(
        state.config(),
        packet,
        state.input_gates(),
        contacts,
        scan_time,
    )
}

/// Parses a packet using the device's selected config, mode gate, input gates, reporting clock and
/// [`ContactTracker`]. When the host gets no frames (`SET_FEATURE` 0x04 mouse mode, after `D0Exit`;
/// [`crate::usb::mode::ModeState::delivers_frames`]), `contacts` is reset and the packet is discarded
/// without dequeuing a pending `READ_REPORT`.
pub fn process_packet(
    state: &DeviceState,
    contacts: &mut ContactTracker,
    packet: &[u8],
    counter: i64,
) -> PacketAction {
    if !state.mode().delivers_frames() {
        contacts.reset();
        return PacketAction::Discard;
    }
    action(frame_report(state, contacts, packet, || {
        state.scan_clock.sample(counter)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::config::{FALLBACK_CONFIG, config_for_pid};

    #[test]
    fn golden_a_header_only() {
        let mut contacts = ContactTracker::new();
        let mut packet = [0_u8; 46];
        packet[31] = 1;
        let PacketAction::Deliver(r) =
            parse_packet(&FALLBACK_CONFIG, &packet, InputGates::ON, 0, &mut contacts)
        else {
            panic!("expected a report");
        };
        let mut expect = [0_u8; 50];
        expect[0] = 5;
        expect[49] = 1;
        assert_eq!(r, expect);
    }

    #[test]
    fn malformed_lengths_and_six_contact_frames() {
        let cfg = config_for_pid(0x027a);
        let mut contacts = ContactTracker::new();
        assert_eq!(
            parse_packet(cfg, &[0; 45], InputGates::ON, 0, &mut contacts),
            PacketAction::Discard
        );
        assert_eq!(
            parse_packet(cfg, &[0; 47], InputGates::ON, 0, &mut contacts),
            PacketAction::Discard
        );
        assert!(matches!(
            parse_packet(cfg, &[0; 226], InputGates::ON, 0, &mut contacts),
            PacketAction::Deliver(_)
        ));
        let gates = InputGates {
            report_touch: false,
            report_button: true,
        };
        assert!(matches!(
            parse_packet(cfg, &[0; 226], gates, 0, &mut contacts),
            PacketAction::Deliver(_)
        ));
    }
}
