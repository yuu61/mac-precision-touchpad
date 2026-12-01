//! Use cases that turn decoded touchpad input into frames for reporting.

use crate::domain::{Contact, ContactMatching, ContactTracker, TrackedContacts};

/// The independently controlled surface and button reports: the Surface and Button Switches of
/// `SET_FEATURE` 0x06 (selective reporting), and what an input report includes once the input mode
/// of `SET_FEATURE` 0x04 is applied ([`super::ReportingState::effective`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reporting {
    /// Include surface contacts in the frame (Surface Switch, bit 0 of report 0x06).
    pub surface: bool,
    /// Include the button state in the frame (Button Switch, bit 1 of report 0x06).
    pub button: bool,
}

impl Reporting {
    /// The state after a cold boot or power reset: report surface contacts and the button state. The
    /// device does not keep it across a power reset, so the drivers restore it whenever the device
    /// (re)starts (`PrepareHardware`).
    pub const POWER_ON: Self = Self {
        surface: true,
        button: true,
    };

    /// Neither: what the input report carries in mouse mode.
    pub const OFF: Self = Self {
        surface: false,
        button: false,
    };
}

impl Default for Reporting {
    fn default() -> Self {
        Self::POWER_ON
    }
}

/// Contacts and button state ready for the output adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputFrame {
    pub(crate) contacts: TrackedContacts,
    pub(crate) button: u8,
}

impl InputFrame {
    /// The tracked contacts.
    #[must_use]
    pub const fn contacts(&self) -> &TrackedContacts {
        &self.contacts
    }

    /// The button value, 0 when button reporting is off.
    #[must_use]
    pub const fn button(&self) -> u8 {
        self.button
    }
}

/// Applies the reporting settings to one set of contact observations.
///
/// The input adapter supplies the button value in its own representation. The value is
/// preserved when button reporting is enabled.
#[must_use]
pub fn report_input(
    tracker: &mut ContactTracker,
    matching: ContactMatching,
    observations: &[Contact],
    button: u8,
    reporting: Reporting,
) -> InputFrame {
    InputFrame {
        contacts: tracker.update(matching, reporting.surface, observations),
        button: if reporting.button { button } else { 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_and_button_reporting_are_independent() {
        let mut tracker = ContactTracker::new();
        let touch = Contact {
            tip_switch: true,
            confidence: true,
            ..Contact::EMPTY
        };
        let surface = report_input(
            &mut tracker,
            ContactMatching::Position,
            &[touch],
            0x80,
            Reporting {
                surface: true,
                button: false,
            },
        );
        assert_eq!(surface.contacts.count(), 1);
        assert_eq!(surface.button, 0);

        let button = report_input(
            &mut tracker,
            ContactMatching::Position,
            &[touch],
            0x80,
            Reporting {
                surface: false,
                button: true,
            },
        );
        assert_eq!(button.contacts, TrackedContacts::EMPTY);
        assert_eq!(button.button, 0x80);
        assert!(!tracker.has_active_contacts());
    }
}
