# Driver Verifier

How to run the drivers under Driver Verifier and the KMDF verifier on a Magic Trackpad 2, and what
the run of 2026-12-02 showed. It ran the Bluetooth and USB drivers of a release package. Nothing
crashed. It did not check what it was run for, though: the IRQL of paged code in a release build with
LTO. See [what the run did not check](#what-the-run-did-not-check).

## What the run did not check

- **Paged code at raised IRQL.** The drivers put some PASSIVE_LEVEL callbacks in the `PAGE` section
  (`#[unsafe(link_section = "PAGE")]`). The release profile builds with LTO. In a release build,
  `wdk::paged_code!` checks nothing: it is a `debug_assert!` (wdk-sys 0.5.2), and the release profile
  keeps debug assertions off. Driver Verifier's IRQL check (flag 0x2) trims a driver's pageable code
  whenever that driver takes a spin lock, calls a synchronization routine or raises IRQL to
  DISPATCH_LEVEL. These drivers do none of these themselves: WDF does it for them, and Wdf01000.sys
  was not in the list. Raise IRQLs, Acquire Spin Locks and Trims
  stayed 0. A paged function reached at DISPATCH_LEVEL would fault only if its page were out of
  memory at the time, so the run does not rule one out.
- **Pool.** Driver Verifier counted 10 allocations in all, all from AmtPtpBthFilter, the only one of
  the three that calls `ExAllocatePool2` itself (its SDP scratch buffer). The other two take their
  read buffers from WDF lookaside lists, which Wdf01000.sys allocates; their peak was 0.
- **Not tried:** adding Wdf01000.sys to the `/driver` list, so that WDF's own raises cause trims; a
  release build with debug assertions on.

## Procedure

Run every command from an elevated PowerShell. Install the package under test first
(`cargo xtask install`, see [packaging.md](packaging.md#install-and-uninstall)).

1. Turn Driver Verifier on for the three drivers, for the next boot only:

   ```powershell
   verifier /standard /driver AmtPtpBthFilter.sys AmtPtpHidFilter.sys AmtPtpDeviceUsbKm.sys /bootmode oneboot
   ```

   It exits with 2, which means a restart is needed. `verifier /querysettings` then shows flags
   0x001209bb, the three drivers and the boot mode Oneboot. On Windows 11 build 26300, `/standard`
   includes the WDF rule class (34).

2. Turn the KMDF verifier on as well. `/standard` did not do it: a dump showed it on for
   AmtPtpBthFilter and off for AmtPtpHidFilter, and neither had a `VerifierOn` value. The cause was not
   found. Use `reg add`, which keeps the key's other values (`KmdfLibraryVersion`):

   ```powershell
   foreach ($s in 'AmtPtpHidFilter', 'AmtPtpBthFilter', 'AmtPtpDeviceUsbKm') {
       reg add "HKLM\SYSTEM\CurrentControlSet\Services\$s\Parameters\Wdf" /v VerifierOn /t REG_DWORD /d 1 /f
   }
   ```

   The value stays across restarts. In the 2026-12-02 run it was set after the restart. A restart of
   the Bluetooth node (step 6.4) reloaded the Bluetooth drivers, and AmtPtpDeviceUsbKm loaded when
   the cable was plugged in.

3. If the machine keeps only small memory dumps, consider an automatic memory dump for this boot
   (`CrashDumpEnabled` = 7 under `HKLM\SYSTEM\CurrentControlSet\Control\CrashControl`). Note the old
   value first. Then restart.

4. Check that both verifiers are on.
   - `verifier /query` lists each driver that has been loaded since the boot. AmtPtpDeviceUsbKm
     appears only after the trackpad has been plugged in.
   - For the KMDF verifier, take a live kernel dump (about a minute, 10 to 16 GB) and read it with
     kd from the Debugging Tools for Windows:

     ```powershell
     Get-StorageSubSystem | Where-Object FriendlyName -like 'Windows*' |
         Get-StorageDiagnosticInfo -DestinationPath <folder> -IncludeLiveDump
     kd -z <dump> -y 'srv*C:\Symbols*https://msdl.microsoft.com/download/symbols' `
         -c '.load wdfkd; !wdfkd.wdfdriverinfo AmtPtpHidFilter 0x1; q'
     ```

     Expect `WDF Verifier settings for AmtPtpHidFilter.sys is ON`, with pool tracking, handle
     verification, IO verification and lock verification on. A driver that is not loaded prints
     `Could not find ... in client list`. On Bluetooth AmtPtpDeviceUsbKm is not loaded, and on USB
     AmtPtpHidFilter is not, so take one dump on each. Delete the dumps afterwards.

5. Record the round with the repository's WPR profile, from the repository root:
   `wpr -start tools\tracing\AmtPtpDevice.wprp!AmtPtpDeviceTraceProvider.Verbose -filemode`. After
   the round, run `wpr -stop <file>.etl`.

6. Run the round. Use the trackpad for a few seconds after each step.
   1. Bluetooth.
   2. Plug in the USB cable.
   3. Unplug it. AmtPtpDeviceUsbKm unloads and the trackpad returns to Bluetooth.
   4. Restart the Bluetooth node: `pnputil /restart-device "<instance ID>"`, where `<instance ID>` is
     the one that
     `Get-PnpDevice -PresentOnly | Where-Object InstanceId -like 'BTHENUM\{00001124*PID&0265*'` prints.
   5. Sleep (Start, Power, Sleep), wait about 30 seconds, and resume.

7. Check the evidence.
   - No crash since the boot: `Get-WinEvent -FilterHashtable @{LogName='System'; Id=1001,41,6008;
     StartTime=<boot time>}` finds nothing. `C:\Windows\Minidump` and `C:\Windows\MEMORY.DMP` hold
     nothing from the run.
   - `verifier /query`: `Pool Allocations Failed` is 0. Each driver's `Current Pool Allocations` is 0.
   - The trace: each warning and error should come from an unplug, the node restart or a resume, and
     input should recover after it.

8. Clean up.

   ```powershell
   foreach ($s in 'AmtPtpHidFilter', 'AmtPtpBthFilter', 'AmtPtpDeviceUsbKm') {
       reg delete "HKLM\SYSTEM\CurrentControlSet\Services\$s\Parameters\Wdf" /v VerifierOn /f
   }
   verifier /reset
   ```

   Put `CrashDumpEnabled` back if you changed it. `oneboot` clears the settings at the boot, so
   `verifier /querysettings` already shows flags 0. Driver Verifier stays active until the next
   restart, though, and `verifier /query` still shows it.

## Run of 2026-12-02

The package was the release build 2026.1202.72.2, built from the drivers of commit 72d52c1. It ran
on x64 with Windows 11 build 26300 and one Magic Trackpad 2.

| Steps | Driver Verifier | KMDF verifier |
|---|---|---|
| Round 1: Bluetooth, USB plugged in and unplugged, Bluetooth node restart, two sleep and resume cycles on Bluetooth | On for all three | AmtPtpBthFilter on, AmtPtpHidFilter off (dump); AmtPtpDeviceUsbKm not checked |
| Round 2, after `VerifierOn` and a Bluetooth node restart: Bluetooth, USB plugged in, unplugged back to Bluetooth | On for all three | On for all three (one dump on Bluetooth, one on USB) |
| Six days of ordinary use on the same boot, on Bluetooth and USB | On for all three | `VerifierOn` still set for all three (no dump taken) |

- Nothing crashed. The machine stayed on the Driver Verifier boot from 2026-12-02 to 2026-12-08. In
  that time it logged no event 1001, 41 or 6008 and wrote no minidump and no `MEMORY.DMP`.
- `verifier /query` at the end: 10 pool allocations attempted, all from special pool and all from
  AmtPtpBthFilter, none failed. Raise IRQLs, Acquire Spin Locks, Synchronize Executions and Trims
  were all 0. Current Pool Allocations was 0 for each driver.
- In both rounds, each warning and error in the traces came from an unplug, the node restart or a
  resume, and input recovered after each. A logman session on the four providers ran through
  round 2 and the six days. It recorded about 2.18 million USB and 65,000 Bluetooth input reports.
- WPR recorded round 1 with the repository profile: 13,591 events, the same count as a logman
  session on the same providers.

Not run:

- Sleep and resume with the KMDF verifier on for AmtPtpHidFilter or AmtPtpDeviceUsbKm.
- Sleep on USB.
- AmtPtpDeviceSpiKm: no SPI device.
- ARM64.
