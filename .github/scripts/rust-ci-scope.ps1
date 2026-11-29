#Requires -Version 7

[CmdletBinding()]
param(
    [string]$EventName = $env:GITHUB_EVENT_NAME,
    [string]$BaseSha = '',
    [string]$HeadSha = 'HEAD',
    [string[]]$ChangedFiles = $null,
    [string]$GitHubOutput = $env:GITHUB_OUTPUT,
    [string]$GitHubStepSummary = $env:GITHUB_STEP_SUMMARY,
    [switch]$PassThru
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$ZeroSha = '0000000000000000000000000000000000000000'

$AllHostPackages = @('amtptp-core', 'amtptp-usb-bt', 'xtask')
$UsbBluetoothPackages = @('amtptp-device-usb-km', 'amtptp-hid-filter', 'amtptp-bth-filter')
$AllKmPackages = @(
    'amtptp-device-usb-km',
    'amtptp-device-spi-km',
    'amtptp-hid-filter',
    'amtptp-bth-filter'
)

function Test-GitCommit {
    param([string]$Ref)
    if ([string]::IsNullOrWhiteSpace($Ref) -or $Ref -eq $ZeroSha) {
        return $false
    }
    $null = & git cat-file -e "$Ref^{commit}" 2>$null
    return ($LASTEXITCODE -eq 0)
}

function Get-ChangedFilesFromGit {
    param(
        [string]$TriggerEvent,
        [string]$Base,
        [string]$Head
    )

    if ($TriggerEvent -eq 'workflow_dispatch') {
        return @{ Full = $true; Reason = 'workflow_dispatch'; Files = @() }
    }

    if ($TriggerEvent -eq 'pull_request') {
        # GitHub Actions checks out the PR merge commit (HEAD^1 = base, HEAD^2 = head).
        $null = & git rev-parse --verify -q 'HEAD^2' 2>$null
        if ($LASTEXITCODE -eq 0) {
            $files = @(& git -c core.quotepath=false diff --name-only --no-renames 'HEAD^1' 'HEAD')
            if ($LASTEXITCODE -eq 0) {
                return @{ Full = $false; Reason = 'pull_request merge diff (HEAD^1..HEAD)'; Files = $files }
            }
        }

        if (Test-GitCommit $Base) {
            $files = @(& git -c core.quotepath=false diff --name-only --no-renames "$Base...$Head")
            if ($LASTEXITCODE -eq 0) {
                return @{ Full = $false; Reason = "pull_request diff ($Base...$Head)"; Files = $files }
            }
        }

        return @{ Full = $true; Reason = 'pull_request base commit unavailable'; Files = @() }
    }

    if ($TriggerEvent -eq 'push') {
        if (-not (Test-GitCommit $Base)) {
            return @{ Full = $true; Reason = 'push base commit unavailable (new branch or force-push)'; Files = @() }
        }
        $files = @(& git -c core.quotepath=false diff --name-only --no-renames $Base $Head)
        if ($LASTEXITCODE -eq 0) {
            return @{ Full = $false; Reason = "push diff ($Base..$Head)"; Files = $files }
        }
        return @{ Full = $true; Reason = 'git diff failed on push'; Files = @() }
    }

    return @{ Full = $true; Reason = "unhandled event '$TriggerEvent'"; Files = @() }
}

function Add-All {
    param(
        [System.Collections.Generic.HashSet[string]]$Set,
        [string[]]$Items
    )
    foreach ($item in $Items) {
        [void]$Set.Add($item)
    }
}

$hostSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
$kmSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
# `cargo xtask package` (build, link, stamp, verify and catalog the driver package) runs whenever a
# driver is affected, and when the INF template or xtask changes.
$packageInputsChanged = $false

if ($null -ne $ChangedFiles) {
    $resolution = @{
        Full   = $false
        Reason = 'explicit ChangedFiles parameter'
        Files  = @($ChangedFiles)
    }
}
else {
    $resolution = Get-ChangedFilesFromGit -TriggerEvent $EventName -Base $BaseSha -Head $HeadSha
}

$normalizedFiles = @(
    $resolution.Files |
    ForEach-Object { ($_ -replace '\\', '/').Trim() -replace '^\./', '' } |
    Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
    Sort-Object -Unique
)

$fullRun = [bool]$resolution.Full
$fullReason = [string]$resolution.Reason

if ($fullRun) {
    Add-All $hostSet $AllHostPackages
    Add-All $kmSet $AllKmPackages
}
else {
    foreach ($path in $normalizedFiles) {
        # Global Rust, Clippy, and CI configuration affects every workspace and support crate.
        if (
            $path -in @('.cargo/config.toml', 'clippy.toml', 'Cargo.toml', '.github/workflows/rust-ci.yml') -or
            $path -like '.github/scripts/rust-ci*.ps1'
        ) {
            $fullRun = $true
            $fullReason = "global config changed ($path)"
            Add-All $hostSet $AllHostPackages
            Add-All $kmSet $AllKmPackages
            continue
        }

        if ($path -eq 'Cargo.lock') {
            Add-All $hostSet $AllHostPackages
            continue
        }

        # The recording framework model is compiled into the tests of both host crates.
        if ($path -like 'crates/amtptp-core/tests/support/*') {
            Add-All $hostSet @('amtptp-core', 'amtptp-usb-bt')
            continue
        }
        # Other test changes only affect their host package.
        if ($path -like 'crates/amtptp-core/tests/*') {
            [void]$hostSet.Add('amtptp-core')
            continue
        }
        if ($path -like 'crates/amtptp-usb-bt/tests/*') {
            [void]$hostSet.Add('amtptp-usb-bt')
            continue
        }
        # Transport-specific source changes also reach xtask's INF model table tests.
        if ($path -like 'crates/amtptp-core/src/interface/spi/*') {
            Add-All $hostSet @('amtptp-core', 'xtask')
            [void]$kmSet.Add('amtptp-device-spi-km')
            continue
        }
        if ($path -like 'crates/amtptp-usb-bt/src/interface/usb/*') {
            Add-All $hostSet @('amtptp-usb-bt', 'xtask')
            [void]$kmSet.Add('amtptp-device-usb-km')
            continue
        }
        if ($path -like 'crates/amtptp-usb-bt/src/interface/bluetooth/*') {
            Add-All $hostSet @('amtptp-usb-bt', 'xtask')
            Add-All $kmSet @('amtptp-hid-filter', 'amtptp-bth-filter')
            continue
        }
        if ($path -like 'crates/amtptp-usb-bt/*') {
            Add-All $hostSet @('amtptp-usb-bt', 'xtask')
            Add-All $kmSet $UsbBluetoothPackages
            continue
        }
        if ($path -like 'crates/*') {
            Add-All $hostSet $AllHostPackages
            Add-All $kmSet $AllKmPackages
            continue
        }

        # xtask and the INF templates its tests check (SourceDisksFiles, model bindings).
        if ($path -like 'tools/xtask/*' -or $path -like 'packaging/*.inx') {
            [void]$hostSet.Add('xtask')
            $packageInputsChanged = $true
            continue
        }

        # Other files xtask's tests check against the driver list.
        if ($path -eq 'README.md' -or $path -like 'tools/tracing/*') {
            [void]$hostSet.Add('xtask')
            continue
        }
        if (
            $path -eq 'drivers/infrastructure/driver_list.rs' -or
            $path -like 'drivers/*Cargo.toml' -or
            $path -like 'drivers/*lib.rs'
        ) {
            [void]$hostSet.Add('xtask')
        }

        # The HID filter's callbacks are also exercised by the Bluetooth host tests.
        if ($path -like 'drivers/interface/bluetooth/hid/*') {
            [void]$hostSet.Add('amtptp-usb-bt')
            [void]$kmSet.Add('amtptp-hid-filter')
            continue
        }
        if ($path -like 'drivers/interface/bluetooth/bth/*') {
            [void]$kmSet.Add('amtptp-bth-filter')
            continue
        }
        if ($path -like 'drivers/interface/usb/*') {
            [void]$kmSet.Add('amtptp-device-usb-km')
            continue
        }
        if ($path -like 'drivers/interface/spi/*') {
            [void]$kmSet.Add('amtptp-device-spi-km')
            continue
        }
        if ($path -like 'drivers/*') {
            Add-All $kmSet $AllKmPackages
            continue
        }
    }
}

$hostPackages = @($AllHostPackages | Where-Object { $hostSet.Contains($_) })
$kmPackages = @($AllKmPackages | Where-Object { $kmSet.Contains($_) })

$driverInclude = [System.Collections.Generic.List[object]]::new()
$arches = @(
    @{ Name = 'x64'; Target = 'x86_64-pc-windows-msvc' },
    @{ Name = 'arm64'; Target = 'aarch64-pc-windows-msvc' }
)

if ($kmPackages.Count -gt 0) {
    $kmPkgStr = $kmPackages -join ' '
    foreach ($a in $arches) {
        $driverInclude.Add([ordered]@{
                label        = 'KMDF'
                arch         = $a.Name
                target       = $a.Target
                packages     = $kmPkgStr
            })
    }
}

$runHost = $hostPackages.Count -gt 0
$runDrivers = $driverInclude.Count -gt 0
$runPackage = $runDrivers -or $packageInputsChanged
$hostPackagesStr = $hostPackages -join ' '
$driverMatrixObj = [ordered]@{ include = @($driverInclude.ToArray()) }
$driverMatrixJson = $driverMatrixObj | ConvertTo-Json -Compress -Depth 4

$hostSummary = if ($runHost) { '`' + $hostPackagesStr + '`' } else { 'skipped' }
$kmSummary = if ($kmPackages.Count -gt 0) {
    '`' + ($kmPackages -join ' ') + '`' + ' (x64, arm64)'
}
else {
    'skipped'
}
$packageSummary = if ($runPackage) { 'x64, arm64 (release, unsigned)' } else { 'skipped' }

$summaryLines = @(
    '### Rust CI Test Scope',
    '',
    "- **Resolution**: $fullReason",
    "- **Changed files**: $($normalizedFiles.Count)",
    "- **Host workspace**: $hostSummary",
    "- **KMDF drivers**: $kmSummary",
    "- **Driver package**: $packageSummary"
)

if (-not [string]::IsNullOrWhiteSpace($GitHubOutput)) {
    @(
        "run_host=$($runHost.ToString().ToLowerInvariant())",
        "host_packages=$hostPackagesStr",
        "run_drivers=$($runDrivers.ToString().ToLowerInvariant())",
        "driver_matrix=$driverMatrixJson",
        "run_package=$($runPackage.ToString().ToLowerInvariant())"
    ) | Out-File -FilePath $GitHubOutput -Encoding utf8 -Append
}

if (-not [string]::IsNullOrWhiteSpace($GitHubStepSummary)) {
    $summaryLines | Out-File -FilePath $GitHubStepSummary -Encoding utf8 -Append
}

if ($PassThru) {
    [pscustomobject]@{
        FullRun       = $fullRun
        Reason        = $fullReason
        ChangedFiles  = $normalizedFiles
        RunHost       = $runHost
        HostPackages  = $hostPackages
        RunDrivers    = $runDrivers
        KmPackages    = $kmPackages
        DriverMatrix  = $driverMatrixJson
        RunPackage    = $runPackage
    }
}
else {
    $summaryLines | ForEach-Object { Write-Information -MessageData $_ -InformationAction Continue }
}
