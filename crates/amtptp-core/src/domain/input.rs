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
    pub(crate) button: bool,
}

impl InputFrame {
    /// The tracked contacts.
    #[must_use]
    pub const fn contacts(&self) -> &TrackedContacts {
        &self.contacts
    }

    /// Whether the button is pressed: false when button reporting is off.
    #[must_use]
    pub const fn button(&self) -> bool {
        self.button
    }
}

/// Applies the reporting settings to one set of contact observations.
///
/// `button` is whether the button is pressed, and the frame keeps it when button reporting is on.
/// The report has Button 1 in bit 0 and padding above it, so an adapter cannot set a padding bit
/// (SPI-X16).
#[must_use]
pub fn report_input(
    tracker: &mut ContactTracker,
    matching: ContactMatching,
    observations: &[Contact],
    button: bool,
    reporting: Reporting,
) -> InputFrame {
    InputFrame {
        contacts: tracker.update(matching, reporting.surface, observations),
        button: reporting.button && button,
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
            true,
            Reporting {
                surface: true,
                button: false,
            },
        );
        assert_eq!(surface.contacts.count(), 1);
        assert!(!surface.button);

        let button = report_input(
            &mut tracker,
            ContactMatching::Position,
            &[touch],
            true,
            Reporting {
                surface: false,
                button: true,
            },
        );
        assert_eq!(button.contacts, TrackedContacts::EMPTY);
        assert!(button.button);
        assert!(!tracker.has_active_contacts());
    }
}
