#Requires -Version 7

[CmdletBinding()]
param(
    [ValidateSet('x64', 'arm64', 'all')]
    [string]$Arch = 'all',

    [string]$Cargo = 'cargo'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$targets = switch ($Arch) {
    'x64'   { @('x86_64-pc-windows-msvc') }
    'arm64' { @('aarch64-pc-windows-msvc') }
    'all'   { @('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc') }
}

foreach ($target in $targets) {
    $deps = & $Cargo tree --manifest-path drivers/Cargo.toml --locked --target $target -p amtptp-device-spi-km --edges normal,build --prefix none --color never
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
    if ($deps -match '^amtptp-usb-bt v') {
        throw "The MIT SPI driver must not depend on the GPLv2 amtptp-usb-bt crate ($target)."
    }
    Write-Output "SPI dependency check passed ($target)"
}
