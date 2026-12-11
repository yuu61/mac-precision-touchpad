//! `PtpFilterEvtDeviceAdd` (Driver.c:45-66), `PtpFilterCreateDevice` (Device.c:10-102) and
//! `PtpFilterIoQueueInitialize` (Queue.c:10-54): the framework objects of a device, in C order, then
//! the data source's objects (not in C).

use amtptp_core::hid::status::{NtStatus, STATUS_UNSUCCESSFUL, nt_success};

/// The framework calls of `AddDevice`, one object per method. The objects are configured as
/// [`crate::bluetooth::config`] says.
pub trait DeviceAdd {
    /// `WdfFdoInitSetFilter`.
    fn fdo_init_set_filter(&mut self);

    /// `WdfDeviceInitSetPnpPowerEventCallbacks`.
    fn set_pnp_power_event_callbacks(&mut self);

    /// `WdfDeviceCreate`, with the device context and its locks.
    fn create_device(&mut self) -> NtStatus;

    /// `WdfDeviceWdmGetDeviceObject`, stored in the device context. Returns whether there is one.
    fn store_wdm_device_object(&mut self) -> bool;

    /// `WdfLookasideListCreate`: the buffers of the lower reads.
    fn create_read_buffer_lookaside(&mut self) -> NtStatus;

    /// `WdfTimerCreate`: the recovery timer.
    fn create_recovery_timer(&mut self) -> NtStatus;

    /// `WdfWorkItemCreate`: the recovery work item.
    fn create_recovery_work_item(&mut self) -> NtStatus;

    /// `WdfIoQueueCreate`: the default queue.
    fn create_default_queue(&mut self) -> NtStatus;

    /// `WdfIoQueueCreate`: the manual queue of parked upper reads (`HidReadQueue`).
    fn create_read_queue(&mut self) -> NtStatus;

    /// `WdfIoTargetCreate`: the data source's remote target (not in C). The driver opens and closes
    /// it as the vendor collection comes and goes, and never deletes it.
    fn create_source_target(&mut self) -> NtStatus;

    /// `WdfWorkItemCreate`: the work item that opens the data source (not in C).
    fn create_source_work_item(&mut self) -> NtStatus;

    /// `WdfTimerCreate`: the timer that tries a link of the data source again (not in C).
    fn create_source_retry_timer(&mut self) -> NtStatus;
}

/// `AddDevice` in C order, then the data source's target, work item and retry timer. Returns the
/// first failure.
///
/// Deviations (port policy P2; C would later use a NULL handle and bugcheck):
/// - a NULL WDM device object returns `STATUS_UNSUCCESSFUL` (C returns SUCCESS and creates nothing
///   more, HF-B17);
/// - a failure creating the lookaside list, the timer or the work item is returned at once (C logs
///   it and continues, HF-B16).
///
/// The data source's objects exist for the device's whole life, so no callback finds one missing
/// (they were created at the first `SelfManagedIoInit` before, and every use checked for NULL).
pub fn add_device<Io: DeviceAdd>(io: &mut Io) -> NtStatus {
    io.fdo_init_set_filter();
    io.set_pnp_power_event_callbacks();
    let status = io.create_device();
    if !nt_success(status) {
        return status;
    }
    if !io.store_wdm_device_object() {
        return STATUS_UNSUCCESSFUL;
    }
    let steps: [fn(&mut Io) -> NtStatus; 8] = [
        Io::create_read_buffer_lookaside,
        Io::create_recovery_timer,
        Io::create_recovery_work_item,
        Io::create_default_queue,
        Io::create_read_queue,
        Io::create_source_target,
        Io::create_source_work_item,
        Io::create_source_retry_timer,
    ];
    for step in steps {
        let step_status = step(io);
        if !nt_success(step_status) {
            return step_status;
        }
    }
    status
}
