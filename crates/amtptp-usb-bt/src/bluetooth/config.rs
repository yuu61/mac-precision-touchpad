//! Values the glue passes when it creates its framework objects (`PtpFilterCreateDevice`,
//! Device.c:10-102): the recovery timer's due times, the lookaside list's pool tag and the recovery
//! work item's `AutomaticSerialization` (a P2 deviation).
//!
//! The rest of the configuration comes from the wdf-support helpers the glue calls: the lookaside
//! list parented to the device (HF-B15), the one-shot passive-level timer (HF-B16) and the two
//! queues. The glue notes each deviation from C at the call.

/// `WDF_REL_TIMEOUT_IN_SEC(n)`: a relative due time in 100 ns units (negative).
#[must_use]
pub(crate) const fn rel_timeout_in_sec(seconds: i64) -> i64 {
    -(seconds * 10_000_000)
}

/// Due time of the recovery timer after a failed mode switch (Device.c:232, 266): 2 s.
pub(crate) const CONFIGURE_RETRY_DUE_TIME: i64 = rel_timeout_in_sec(2);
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
        assert_eq!(TRANSPORT_RETRY_DUE_TIME, -30_000_000);
        assert_eq!(READ_BUFFER_POOL_TAG, 0x4C54_5041);
    }
}
