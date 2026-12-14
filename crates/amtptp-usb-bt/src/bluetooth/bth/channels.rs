//! The L2CAP channels that carry the HID interrupt channel, as the lower filter sees them open and
//! close.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Interrupt channels tracked at once: one per connection, and a reconnect can open a new one
/// before the close of the old one is seen.
pub const INTERRUPT_CHANNEL_SLOTS: usize = 4;

/// The open interrupt channels (`ChannelHandle` values; 0 is a free slot), updated from the BRB
/// completions without a lock.
#[derive(Debug, Default)]
pub struct InterruptChannels {
    slots: [AtomicU64; INTERRUPT_CHANNEL_SLOTS],
    /// The slot to overwrite when every slot is taken (a channel whose close was never seen).
    next_eviction: AtomicUsize,
}

impl InterruptChannels {
    /// No channels.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; INTERRUPT_CHANNEL_SLOTS],
            next_eviction: AtomicUsize::new(0),
        }
    }

    /// Records an opened interrupt channel. Returns `false` when every slot was taken (closes that
    /// were never seen): it then overwrites the slots in turn. Channel 0 is ignored.
    pub fn add(&self, channel: u64) -> bool {
        if channel == 0 || self.contains(channel) {
            return true;
        }
        let stored = self.slots.iter().any(|slot| {
            slot.compare_exchange(0, channel, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        });
        if !stored {
            let victim =
                self.next_eviction.fetch_add(1, Ordering::Relaxed) % INTERRUPT_CHANNEL_SLOTS;
            if let Some(slot) = self.slots.get(victim) {
                slot.store(channel, Ordering::Release);
            }
        }
        stored
    }

    /// Forgets a closed channel, in every slot that holds it: two opens of the same channel that
    /// race past [`Self::contains`] can both store it. Returns whether it was there.
    pub fn remove(&self, channel: u64) -> bool {
        if channel == 0 {
            return false;
        }
        // Every slot is tried: `any` would stop at the first copy.
        let mut removed = false;
        for slot in &self.slots {
            removed |= slot
                .compare_exchange(channel, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        }
        removed
    }

    /// Whether any interrupt channel is open.
    pub fn any_open(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.load(Ordering::Acquire) != 0)
    }

    /// Whether `channel` is an open interrupt channel.
    pub fn contains(&self, channel: u64) -> bool {
        channel != 0
            && self
                .slots
                .iter()
                .any(|slot| slot.load(Ordering::Acquire) == channel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_come_and_go() {
        let channels = InterruptChannels::new();
        assert!(channels.add(0x10));
        assert!(channels.add(0x10));
        assert!(channels.contains(0x10));
        assert!(!channels.contains(0x20));
        assert!(channels.remove(0x10));
        assert!(!channels.remove(0x10));
        assert!(!channels.contains(0x10));
        assert!(channels.add(0));
        assert!(!channels.contains(0));
        assert!(!channels.remove(0));
    }

    #[test]
    fn a_full_table_overwrites_in_turn() {
        let channels = InterruptChannels::new();
        for channel in 1..=4 {
            assert!(channels.add(channel));
        }
        assert!(!channels.add(5));
        assert!(channels.contains(5) && !channels.contains(1));
        assert!(!channels.add(6));
        assert!(channels.contains(6) && !channels.contains(2));
    }

    #[test]
    fn a_close_forgets_every_copy() {
        let channels = InterruptChannels::new();
        // Two racing opens of one channel, both past the `contains` check.
        channels.slots[0].store(7, Ordering::Release);
        channels.slots[2].store(7, Ordering::Release);
        assert!(channels.remove(7));
        assert!(!channels.contains(7));
    }
}
