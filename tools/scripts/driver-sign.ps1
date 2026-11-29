#Requires -Version 7

[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('list-certs', 'test-cert', 'trust-test-cert', 'package', 'verify')]
    [string]$Action,

    [ValidateSet('x64', 'arm64', 'all')]
    [string]$Arch = 'x64',

    [ValidateSet('release', 'debug')]
    [string]$BuildProfile = 'release',

    [string]$Cargo = 'cargo',

    [string]$DriverVersion = '',

    [string]$TimestampUrl = '',

    [string]$TestCertSubject = 'CN=AmtPtpDevice Test Sign',

    [string]$TestCertFile = 'target/certs/AmtPtpDevice-TestSign.cer'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-TrustedThumbprintSet {
    $rootSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $pubSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

    Get-ChildItem Cert:\LocalMachine\Root -ErrorAction SilentlyContinue |
        ForEach-Object { [void]$rootSet.Add($_.Thumbprint) }
    Get-ChildItem Cert:\LocalMachine\TrustedPublisher -ErrorAction SilentlyContinue |
        ForEach-Object { [void]$pubSet.Add($_.Thumbprint) }

    return @{
        Root             = $rootSet
        TrustedPublisher = $pubSet
    }
}

function Test-CertTrusted {
    param(
        [Parameter(Mandatory)]
        [string]$Thumbprint,

        [Parameter(Mandatory)]
        [hashtable]$TrustedSet
    )

    return $TrustedSet.Root.Contains($Thumbprint) -and $TrustedSet.TrustedPublisher.Contains($Thumbprint)
}

function Export-CertToFile {
    param(
        [Parameter(Mandatory)]
        [System.Security.Cryptography.X509Certificates.X509Certificate2]$Cert,

        [Parameter(Mandatory)]
        [string]$Path
    )

    $certDir = Split-Path -Parent $Path
    if (-not [string]::IsNullOrWhiteSpace($certDir)) {
        New-Item -ItemType Directory -Path $certDir -Force | Out-Null
    }
    Export-Certificate -Cert $Cert -FilePath $Path -Force | Out-Null
}

function New-OrReuseTestCert {
    [CmdletBinding(SupportsShouldProcess)]
    param(
        [Parameter(Mandatory)]
        [string]$Subject,

        [Parameter(Mandatory)]
        [string]$CertFile
    )

    $now = Get-Date
    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert -ErrorAction SilentlyContinue |
        Where-Object { $_.Subject -eq $Subject -and $_.HasPrivateKey -and $_.NotBefore -le $now -and $_.NotAfter -gt $now } |
        Sort-Object NotAfter -Descending |
        Select-Object -First 1

    if ($null -eq $cert) {
        if (-not $PSCmdlet.ShouldProcess("Cert:\CurrentUser\My ($Subject)", 'Create self-signed code-signing certificate')) {
            return $null
        }
        Write-Output "Creating self-signed code-signing certificate '$Subject' in Cert:\CurrentUser\My..."
        $cert = New-SelfSignedCertificate `
            -Type CodeSigningCert `
            -Subject $Subject `
            -CertStoreLocation Cert:\CurrentUser\My `
            -HashAlgorithm SHA256 `
            -KeyLength 2048 `
            -NotAfter ($now.AddYears(5))
    }
    else {
        Write-Output "Reusing existing code-signing certificate '$($cert.Subject)'."
    }

    Export-CertToFile -Cert $cert -Path $CertFile
    return $cert
}

function Invoke-ListCert {
    $now = Get-Date
    $trusted = Get-TrustedThumbprintSet
    $certs = @(
        Get-ChildItem Cert:\CurrentUser\My, Cert:\LocalMachine\My -CodeSigningCert -ErrorAction SilentlyContinue |
            Sort-Object NotAfter -Descending |
            ForEach-Object {
                $store = if ($_.PSParentPath -like '*LocalMachine*') { 'LocalMachine\My' } else { 'CurrentUser\My' }
                [pscustomobject]@{
                    Store      = $store
                    Thumbprint = $_.Thumbprint
                    ValidNow   = ($_.HasPrivateKey -and $_.NotBefore -le $now -and $_.NotAfter -gt $now)
                    Trusted    = (Test-CertTrusted -Thumbprint $_.Thumbprint -TrustedSet $trusted)
                    NotAfter   = $_.NotAfter.ToString('yyyy-MM-dd')
                    Subject    = $_.Subject
                }
            }
    )

    if ($certs.Count -eq 0) {
        Write-Output 'No code-signing certificates found in CurrentUser\My or LocalMachine\My.'
        Write-Output "Run 'make test-cert' to create a local test-signing certificate."
    }
    else {
        $certs | Format-Table -AutoSize
    }
}

function Invoke-TestCert {
    param(
        [Parameter(Mandatory)]
        [string]$Subject,

        [Parameter(Mandatory)]
        [string]$CertFile
    )

    $cert = New-OrReuseTestCert -Subject $Subject -CertFile $CertFile
    Write-Output "Thumbprint: $($cert.Thumbprint)"
    Write-Output "Exported:   $CertFile"
    Write-Output "To trust on this machine, run 'make trust-test-cert' in an elevated terminal."
}

function Invoke-TrustTestCert {
    param(
        [Parameter(Mandatory)]
        [string]$CertFile
    )

    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Administrator privileges are required to install certificates into LocalMachine\Root and LocalMachine\TrustedPublisher. Re-run 'make trust-test-cert' in an elevated terminal."
    }
    if (-not (Test-Path -LiteralPath $CertFile -PathType Leaf)) {
        throw "Certificate file '$CertFile' not found. Run 'make test-cert' first."
    }

    Import-Certificate -FilePath $CertFile -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
    Import-Certificate -FilePath $CertFile -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null

    $cer = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new((Resolve-Path -LiteralPath $CertFile).Path)
    try {
        Write-Output "Trusted '$($cer.Subject)' ($($cer.Thumbprint)) in LocalMachine\Root and LocalMachine\TrustedPublisher."
    }
    finally {
        $cer.Dispose()
    }
}

function Invoke-SignPackage {
    param(
        [Parameter(Mandatory)]
        [string]$TargetArch,

        [Parameter(Mandatory)]
        [string]$TargetProfile,

        [Parameter(Mandatory)]
        [string]$CargoBin,

        [string]$Version = '',

        [string]$TsaUrl = '',

        [Parameter(Mandatory)]
        [string]$Subject,

        [Parameter(Mandatory)]
        [string]$CertFile
    )

    $now = Get-Date
    $trusted = Get-TrustedThumbprintSet
    $candidates = @(
        Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert -ErrorAction SilentlyContinue |
            Where-Object { $_.HasPrivateKey -and $_.NotBefore -le $now -and $_.NotAfter -gt $now }
    )

    $cert = $candidates | Sort-Object `
        @{ Expression = { if ($_.Subject -eq $Subject) { 0 } elseif ($_.Subject -like 'CN=*WDKTestCert*') { 1 } else { 2 } } }, `
        @{ Expression = { if (Test-CertTrusted -Thumbprint $_.Thumbprint -TrustedSet $trusted) { 0 } else { 1 } } }, `
        @{ Expression = { $_.NotAfter }; Descending = $true } |
        Select-Object -First 1

    if ($null -eq $cert) {
        Write-Output "No valid code-signing certificate found in Cert:\CurrentUser\My; creating '$Subject'..."
        $cert = New-OrReuseTestCert -Subject $Subject -CertFile $CertFile
        Write-Output "Exported test certificate to $CertFile"
    }

    Write-Output "Signing with: $($cert.Subject) ($($cert.Thumbprint))"

    $cmdArgs = @('xtask', 'package', '--arch', $TargetArch)
    if ($TargetProfile -eq 'release') {
        $cmdArgs += '--release'
    }
    if (-not [string]::IsNullOrWhiteSpace($Version)) {
        $cmdArgs += @('--driver-version', $Version)
    }
    $cmdArgs += @('--sign', '/sha1', $cert.Thumbprint)
    if (-not [string]::IsNullOrWhiteSpace($TsaUrl)) {
        $cmdArgs += @('/tr', $TsaUrl, '/td', 'sha256')
    }

    & $CargoBin @cmdArgs
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}

function Invoke-VerifySign {
    param(
        [Parameter(Mandatory)]
        [string]$TargetArch
    )

    $arches = if ($TargetArch -eq 'all') { @('x64', 'arm64') } else { @($TargetArch) }
    $expected = @(
        'AmtPtpDeviceUsbKm.sys',
        'AmtPtpDeviceSpiKm.sys',
        'AmtPtpHidFilter.sys',
        'AmtPtpBthFilter.sys',
        'AmtPtpDevice.cat'
    )

    $failed = 0
    $untrusted = $false

    foreach ($a in $arches) {
        $pkg = "target/package/$a/AmtPtpDevice"
        foreach ($name in $expected) {
            $path = Join-Path $pkg $name
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                Write-Error "Missing expected signed file: $path"
                $failed++
                continue
            }

            $sig = Get-AuthenticodeSignature -LiteralPath $path
            if ($sig.Status -eq 'Valid') {
                Write-Output "[$a] $name : Valid ($($sig.SignerCertificate.Subject), $($sig.SignerCertificate.Thumbprint))"
                continue
            }

            if ($sig.Status -eq 'NotSigned') {
                Write-Warning "[$a] $name : NotSigned"
            }
            else {
                $signer = if ($null -ne $sig.SignerCertificate) {
                    "$($sig.SignerCertificate.Subject) ($($sig.SignerCertificate.Thumbprint))"
                }
                else {
                    'none'
                }
                Write-Warning "[$a] $name : $($sig.Status) - $($sig.StatusMessage) [signer: $signer]"
                if ($null -ne $sig.SignerCertificate -and $sig.Status -eq 'UnknownError') {
                    $untrusted = $true
                }
            }
            $failed++
        }
    }

    if ($failed -gt 0) {
        if ($untrusted) {
            Write-Warning "The package is signed, but its signing certificate is not trusted on this machine. Run 'make trust-test-cert' in an elevated terminal (or install the signer certificate into LocalMachine\Root and LocalMachine\TrustedPublisher)."
        }
        throw "$failed file(s) failed signature verification."
    }
}

switch ($Action) {
    'list-certs' {
        Invoke-ListCert
    }
    'test-cert' {
        Invoke-TestCert -Subject $TestCertSubject -CertFile $TestCertFile
    }
    'trust-test-cert' {
        Invoke-TrustTestCert -CertFile $TestCertFile
    }
    'package' {
        Invoke-SignPackage `
            -TargetArch $Arch `
            -TargetProfile $BuildProfile `
            -CargoBin $Cargo `
            -Version $DriverVersion `
            -TsaUrl $TimestampUrl `
            -Subject $TestCertSubject `
            -CertFile $TestCertFile
    }
    'verify' {
        Invoke-VerifySign -TargetArch $Arch
    }
}
