//! Values the glue passes when it creates its framework objects (`PtpFilterCreateDevice`,
//! Device.c:10-102): the recovery timer's due times, the lookaside list's pool tag and the recovery
//! work item's `AutomaticSerialization` (a P2 deviation). The mode switch's short retry after a
//! timeout is here too.
//!
//! The rest of the configuration comes from the wdf-support helpers the glue calls: the lookaside
//! list parented to the device (HF-B15), the one-shot passive-level timer (HF-B16) and the two
//! queues. The glue notes each deviation from C at the call.

/// `WDF_REL_TIMEOUT_IN_SEC(n)`: a relative due time in 100 ns units (negative).
#[must_use]
pub(crate) const fn rel_timeout_in_sec(seconds: i64) -> i64 {
    -(seconds * 10_000_000)
}

/// `WDF_REL_TIMEOUT_IN_MS(n)`: a relative due time in 100 ns units (negative).
#[must_use]
pub(crate) const fn rel_timeout_in_ms(milliseconds: i64) -> i64 {
    -(milliseconds * 10_000)
}

/// Due time of the recovery timer after a failed mode switch (Device.c:232, 266): 2 s.
pub(crate) const CONFIGURE_RETRY_DUE_TIME: i64 = rel_timeout_in_sec(2);

/// Due time of the recovery timer after a configuring mode switch that timed out, and after the
/// failures that follow it ([`TIMED_OUT_RETRY_LIMIT`]): 300 ms (not in C).
///
/// After a reconnect, the trackpad leaves a switch that reaches it before the interrupt channel
/// opens unanswered: its answer came 5.03 to 5.18 s after the switch went out, and the stack below
/// fails the request 5.0 s after it was sent, whatever the timeout. A switch sent in between is
/// refused at once (`STATUS_DEVICE_NOT_READY`, in 16 to 64 ms). From the timeout on, a switch goes
/// out every 0.34 s or so, and the first one after the late answer succeeds: on hardware within
/// 0.28 s of it, where the 2 s timer left 0 to 2 s. When the first switch went out as soon as it
/// was sent (the collection arrived with the link up), the first retry is already past the late
/// answer; that saved 1.9 s with a 100 ms retry, and should save about 1.7 s with this one.
pub(crate) const TIMED_OUT_RETRY_DUE_TIME: i64 = rel_timeout_in_ms(300);

/// How many configuring mode switches may fail, from a timeout on, and still get
/// [`TIMED_OUT_RETRY_DUE_TIME`]; the failures after them get [`CONFIGURE_RETRY_DUE_TIME`].
///
/// 16 rounds of about 0.34 s reach about 5.4 s past the timeout. The late answer comes 3.6 s past
/// it when the link came up 3.5 s after the switch was sent, the latest seen after a resume. A
/// trackpad that never links would get 16 switches back to back, each failing after 5 s, then one
/// every 7 s as before. That was not seen: when the link failed after a resume, Windows removed
/// the collections 9 s after `D0Entry`, which ended the run.
pub(crate) const TIMED_OUT_RETRY_LIMIT: u32 = 16;

/// Due time of the recovery timer after a lower-read create/send failure or a malformed packet
/// (Input.c:63, 107, 171): 3 s.
pub(crate) const TRANSPORT_RETRY_DUE_TIME: i64 = rel_timeout_in_sec(3);

/// `PTP_LIST_POOL_TAG` `'LTPA'` (Driver.h:32): the MSVC multi-character constant 0x4C545041, which
/// reads "APTL" in memory. Pool tag of the lookaside list (`NonPagedPoolNx`, entry size
/// [`crate::bluetooth::REPORT_BUFFER_SIZE`]).
pub const READ_BUFFER_POOL_TAG: u32 = u32::from_le_bytes(*b"APTL");

/// `WDF_WORKITEM_CONFIG.AutomaticSerialization` of the recovery work item (parent = device). C uses
/// the INIT default TRUE, which can make the creation fail with
/// `STATUS_WDF_INCOMPATIBLE_EXECUTION_LEVEL` (the device's execution level is Dispatch); with
/// synchronization scope None it has no effect. The port uses FALSE (HF-B16).
pub const RECOVERY_WORK_ITEM_AUTOMATIC_SERIALIZATION: bool = false;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        assert_eq!(CONFIGURE_RETRY_DUE_TIME, -20_000_000);
        assert_eq!(TIMED_OUT_RETRY_DUE_TIME, -3_000_000);
        assert_eq!(TIMED_OUT_RETRY_LIMIT, 16);
        assert_eq!(TRANSPORT_RETRY_DUE_TIME, -30_000_000);
        assert_eq!(READ_BUFFER_POOL_TAG, 0x4C54_5041);
    }
}
