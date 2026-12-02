//! The real [`Pnp`]: pnputil for changes, Windows PowerShell for reading.
//!
//! The scripts print tab-separated lines with a tag (`N` for a node, `P` for a package) and end
//! with `END`, so a script that stops early is an error and not an empty list. They write UTF-8 and
//! format dates and numbers with the invariant culture, so the output does not depend on the
//! system's language. `powershell.exe` (5.1) is used because every supported Windows has it; its
//! `Get-WindowsDriver` comes from the DISM module, which PowerShell 7 does not load by default.

use core::time::Duration;
use std::path::Path;
use std::process::Command;

use super::{Node, Package, Pnp};
use crate::process;

pub struct System;

impl Pnp for System {
    fn add_driver(&mut self, inf: &Path) -> Result<i32, String> {
        let mut cmd = Command::new("pnputil");
        cmd.arg("/add-driver").arg(inf).arg("/install");
        process::run_code(&mut cmd, "pnputil")
    }

    fn delete_driver(&mut self, published: &str) -> Result<i32, String> {
        let mut cmd = Command::new("pnputil");
        cmd.args(["/delete-driver", published, "/uninstall"]);
        process::run_code(&mut cmd, "pnputil")
    }

    fn nodes(&mut self, hardware_ids: &[String]) -> Result<Vec<Node>, String> {
        let ids: Vec<String> = hardware_ids
            .iter()
            .map(|id| format!("'{}'", id.replace('\'', "''")))
            .collect();
        let script = format!("{PRELUDE}$ids = @({})\n{NODES}{EPILOGUE}", ids.join(", "));
        parse_nodes(&powershell(&script, "read the device nodes")?)
    }

    fn packages(&mut self) -> Result<Vec<Package>, String> {
        let script = format!("{PRELUDE}{PACKAGES}{EPILOGUE}");
        parse_packages(&powershell(
            &script,
            "list the AmtPtpDevice packages in the driver store",
        )?)
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Error unless this process runs elevated (pnputil needs it to change drivers).
pub fn require_elevated() -> Result<(), String> {
    let script = format!("{PRELUDE}{ELEVATED}{EPILOGUE}");
    let out = powershell(&script, "check for an elevated terminal")?;
    if out.lines().any(|line| line.trim_end() == "ELEVATED") {
        Ok(())
    } else {
        Err("pnputil changes drivers only from an elevated terminal; run this from one".to_owned())
    }
}

/// The scripts collect their lines in `$out`; [`EPILOGUE`] writes them.
const PRELUDE: &str = "\
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$inv = [Globalization.CultureInfo]::InvariantCulture
$out = [Collections.Generic.List[string]]::new()
";

/// Switch the output to UTF-8 only after the queries: set before them, it made each PnP cmdlet
/// about five times slower (Windows 11 26300, PowerShell 5.1).
const EPILOGUE: &str = "\
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$out
'END'
";

const ELEVATED: &str = "\
$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { $out.Add('ELEVATED') }
";

/// One `N` line per node, present or not, with one of `$ids` among its hardware IDs:
/// instance ID, present (1/0), `ConfigFlags` (decimal), driver INF, version, date (UTC), provider.
/// `Get-PnpDeviceProperty` reads one node per call (about 0.6 s each): given several instance IDs
/// at once, it labeled the properties with the wrong nodes (Windows 11 26300, PowerShell 5.1).
const NODES: &str = "\
$set = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($id in $ids) { [void]$set.Add($id) }
$keys = 'DEVPKEY_Device_IsPresent', 'DEVPKEY_Device_ConfigFlags', 'DEVPKEY_Device_DriverInfPath',
    'DEVPKEY_Device_DriverVersion', 'DEVPKEY_Device_DriverDate', 'DEVPKEY_Device_DriverProvider'
foreach ($device in Get-PnpDevice) {
    $matched = $false
    foreach ($id in @($device.HardwareID)) {
        if ($null -ne $id -and $set.Contains($id)) { $matched = $true; break }
    }
    if (-not $matched) { continue }
    $v = @{}
    foreach ($p in $device | Get-PnpDeviceProperty -KeyName $keys) { $v[$p.KeyName] = $p.Data }
    $date = $v['DEVPKEY_Device_DriverDate']
    $date = if ($date -is [datetime]) { $date.ToUniversalTime().ToString('yyyy-MM-dd', $inv) } else { '' }
    $flags = $v['DEVPKEY_Device_ConfigFlags']
    $flags = if ($null -ne $flags) { ([uint32]$flags).ToString($inv) } else { '0' }
    $present = if ($v['DEVPKEY_Device_IsPresent']) { '1' } else { '0' }
    $out.Add(\"N`t\" + (@($device.InstanceId, $present, $flags, $v['DEVPKEY_Device_DriverInfPath'],
        $v['DEVPKEY_Device_DriverVersion'], $date, $v['DEVPKEY_Device_DriverProvider']) -join \"`t\"))
}
";

/// One `P` line per driver store package whose original INF is `AmtPtpDevice.inf`:
/// published name, version, date, the simple name of its catalog's signer.
const PACKAGES: &str = "\
foreach ($driver in Get-WindowsDriver -Online) {
    if ([IO.Path]::GetFileName($driver.OriginalFileName) -ne 'AmtPtpDevice.inf') { continue }
    $signer = ''
    $folder = [IO.Path]::GetDirectoryName($driver.OriginalFileName)
    $cat = Get-ChildItem -LiteralPath $folder -Filter '*.cat' | Select-Object -First 1
    if ($cat) {
        $certificate = (Get-AuthenticodeSignature -LiteralPath $cat.FullName).SignerCertificate
        if ($certificate) {
            $signer = $certificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
        }
    }
    $out.Add(\"P`t\" + (@($driver.Driver, $driver.Version, $driver.Date.ToString('yyyy-MM-dd', $inv),
        $signer) -join \"`t\"))
}
";

/// Run `script` with Windows PowerShell and return its output.
///
/// Started from PowerShell 7, the child inherits a `PSModulePath` that lists PowerShell 7's module
/// folders first, and Windows PowerShell then fails to load `Microsoft.PowerShell.Security`
/// (`Get-AuthenticodeSignature`). Without the variable it builds its own default path.
fn powershell(script: &str, what: &str) -> Result<String, String> {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut cmd = Command::new("powershell.exe");
    cmd.env_remove("PSModulePath")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
        ])
        .arg(base64(&utf16));
    process::stdout(&mut cmd, &format!("powershell.exe: {what}"), what)
}

/// Standard base64 with padding (RFC 4648), for `-EncodedCommand`.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (b(0) << 16) | (b(1) << 8) | b(2);
        for (i, shift) in [18_u32, 12, 6, 0].into_iter().enumerate() {
            let c = if i <= chunk.len() {
                usize::try_from((n >> shift) & 63)
                    .ok()
                    .and_then(|i| ALPHABET.get(i))
                    .map_or('=', |&c| char::from(c))
            } else {
                '='
            };
            out.push(c);
        }
    }
    out
}

/// The tab-separated fields of each `tag` line, after checking that the output ends with `END`.
fn tagged<'a, const N: usize>(out: &'a str, tag: &str) -> Result<Vec<[&'a str; N]>, String> {
    let mut rows = Vec::new();
    let mut ended = false;
    for line in out.lines().map(|l| l.trim_end_matches('\r')) {
        if line == "END" {
            ended = true;
            continue;
        }
        let Some(rest) = line.strip_prefix(tag).and_then(|r| r.strip_prefix('\t')) else {
            continue;
        };
        let row: Vec<&str> = rest.split('\t').collect();
        let row = <[&str; N]>::try_from(row).map_err(|row| {
            format!(
                "PowerShell printed {} fields where {N} were expected: `{line}`",
                row.len()
            )
        })?;
        rows.push(row);
    }
    if ended {
        Ok(rows)
    } else {
        Err("the PowerShell query stopped before its end".to_owned())
    }
}

pub fn parse_nodes(out: &str) -> Result<Vec<Node>, String> {
    tagged(out, "N")?
        .into_iter()
        .map(|[id, present, flags, inf_path, version, date, provider]| {
            Ok(Node {
                instance_id: id.to_owned(),
                present: present == "1",
                config_flags: flags
                    .parse()
                    .map_err(|e| format!("ConfigFlags `{flags}` of {id}: {e}"))?,
                inf_path: inf_path.to_owned(),
                version: version.to_owned(),
                date: date.to_owned(),
                provider: provider.to_owned(),
            })
        })
        .collect()
}

pub fn parse_packages(out: &str) -> Result<Vec<Package>, String> {
    Ok(tagged(out, "P")?
        .into_iter()
        .map(|[published, version, date, signer]| Package {
            published: published.to_owned(),
            version: version.to_owned(),
            date: date.to_owned(),
            signer: signer.to_owned(),
        })
        .collect())
}
