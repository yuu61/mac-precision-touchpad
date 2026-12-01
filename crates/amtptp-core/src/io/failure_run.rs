//! A run of failures in a row, counted from any IRQL: the USB continuous reader and the Bluetooth
//! filter's lower reads each keep one, and act when it passes their limit.

use core::sync::atomic::{AtomicU32, Ordering};

/// How many operations have failed in a row since the last success (saturating at `u32::MAX`).
///
/// The accesses are `Relaxed`: the count only decides when to stop retrying, and orders no other data.
#[derive(Debug, Default)]
pub struct FailureRun(AtomicU32);

impl FailureRun {
    /// No failures.
    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// Counts a failure and returns the length of the run, this failure included.
    pub fn note_failure(&self) -> u32 {
        let mut current = self.0.load(Ordering::Relaxed);
        loop {
            match self.0.compare_exchange_weak(
                current,
                current.saturating_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return current.saturating_add(1),
                Err(actual) => current = actual,
            }
        }
    }

    /// Ends the run (a success, or a new start).
    pub fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    /// The length of the current run.
    pub fn count(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_saturates_and_resets() {
        let run = FailureRun::new();
        assert_eq!(run.note_failure(), 1);
        assert_eq!(run.note_failure(), 2);
        assert_eq!(run.count(), 2);
        run.reset();
        assert_eq!(run.count(), 0);
        let full = FailureRun(AtomicU32::new(u32::MAX));
        assert_eq!(full.note_failure(), u32::MAX);
    }
}
