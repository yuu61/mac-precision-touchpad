//! Touchpad use cases shared by the input adapters.

mod input;
mod reporting;

pub use input::{InputFrame, Reporting, report_input};
pub use reporting::{FeatureChange, ReportingState};
