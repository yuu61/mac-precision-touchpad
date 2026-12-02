//! Reading INF files: comments, `DriverVer`, `Provider` and the hardware IDs of the models sections.

use crate::cli::parse_driver_version;

/// The part of an INF line before a `;` comment (ignoring `;` inside quotes).
pub fn strip_inf_comment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => return line.get(..i).unwrap_or(line),
            _ => {}
        }
    }
    line
}

/// The lines of each section, in order: `(name, lines)` with comments stripped, lines trimmed and
/// empty lines dropped.
fn sections(text: &str) -> Vec<(&str, Vec<&str>)> {
    let mut sections: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in text.lines() {
        let line = strip_inf_comment(line).trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.trim(), Vec::new()));
            continue;
        }
        if let Some((_, lines)) = sections.last_mut()
            && !line.is_empty()
        {
            lines.push(line);
        }
    }
    sections
}

/// The value of `key` in section `section` (both ASCII case-insensitive), trimmed.
fn value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    sections(text)
        .into_iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(section))
        .flat_map(|(_, lines)| lines)
        .filter_map(|line| line.split_once('='))
        .find_map(|(k, v)| k.trim().eq_ignore_ascii_case(key).then(|| v.trim()))
}

/// `DriverVer = <date>,<version>` of a stamped INF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverVer {
    /// `mm/dd/yyyy`, as stampinf writes it.
    pub date: String,
    /// `a.b.c.d`, without leading zeros.
    pub version: String,
}

impl DriverVer {
    pub fn from_inf(text: &str) -> Result<Self, String> {
        let value = value(text, "Version", "DriverVer").ok_or("no DriverVer in stamped INF")?;
        let (date, version) = value
            .split_once(',')
            .filter(|(date, _)| !date.trim().is_empty())
            .ok_or_else(|| format!("DriverVer = `{value}` was not stamped (date,version)"))?;
        let [a, b, c, d] = parse_driver_version(version.trim())?;
        Ok(Self {
            date: date.trim().to_owned(),
            version: format!("{a}.{b}.{c}.{d}"),
        })
    }

    /// `[year, month, day]` of the date.
    pub fn ymd(&self) -> Result<[u16; 3], String> {
        let invalid = || {
            format!(
                "invalid DriverVer date `{}` (expected mm/dd/yyyy)",
                self.date
            )
        };
        let mut parts = self.date.split('/').map(str::parse::<u16>);
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(Ok(m)), Some(Ok(d)), Some(Ok(y)), None) => Ok([y, m, d]),
            _ => Err(invalid()),
        }
    }
}

/// `Provider` of the `[Version]` section, with a `%key%` resolved from `[Strings]`.
pub fn provider(text: &str) -> Option<String> {
    let provider = value(text, "Version", "Provider")?;
    let resolved = match provider.strip_prefix('%').and_then(|p| p.strip_suffix('%')) {
        Some(key) => value(text, "Strings", key)?,
        None => provider,
    };
    Some(resolved.trim_matches('"').to_owned())
}

/// One entry of a models section: `<description> = <install section>, <hardware ID>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The models section, e.g. `Standard.NT$ARCH$.10.0...19044` or `Standard.NTamd64.10.0...19044`.
    pub section: String,
    /// The install section, lower case.
    pub install: String,
    pub hardware_id: String,
}

/// Every entry of the models sections that `[Manufacturer]` names. `Standard,NTamd64.10.0...19044`
/// names `Standard.NTamd64.10.0...19044`; a name without decorations names itself.
pub fn model_bindings(text: &str) -> Vec<Binding> {
    let sections = sections(text);
    let mut models = Vec::new();
    for (_, lines) in sections
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("Manufacturer"))
    {
        for line in lines {
            let Some((_, entry)) = line.split_once('=') else {
                continue;
            };
            let mut parts = entry.split(',').map(str::trim);
            let base = parts.next().unwrap_or_default();
            let decorations: Vec<&str> = parts.collect();
            if decorations.is_empty() {
                models.push(base.to_owned());
            }
            models.extend(decorations.iter().map(|d| format!("{base}.{d}")));
        }
    }
    let mut bindings = Vec::new();
    for (name, lines) in &sections {
        if !models.iter().any(|m| m.eq_ignore_ascii_case(name)) {
            continue;
        }
        for line in lines {
            let Some((_, entry)) = line.split_once('=') else {
                continue;
            };
            let mut parts = entry.split(',').map(str::trim);
            let (Some(install), Some(hardware_id)) = (parts.next(), parts.next()) else {
                continue;
            };
            bindings.push(Binding {
                section: (*name).to_owned(),
                install: install.to_ascii_lowercase(),
                hardware_id: hardware_id.to_owned(),
            });
        }
    }
    bindings
}

/// The distinct hardware IDs of [`model_bindings`] (ASCII case-insensitive), in INF order.
pub fn hardware_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for binding in model_bindings(text) {
        if !ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(&binding.hardware_id))
        {
            ids.push(binding.hardware_id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    const INF: &str = "[Version]\nProvider = %Mfg% ; who\nDriverVer = 12/01/2026,2026.1201.049.1\n\
                       [Manufacturer]\n%Mfg%=Standard,NTamd64.10.0...19044,NTamd64.10.0...22000\n\
                       [Standard.NTamd64.10.0...19044]\n%A%=A_Device, USB\\VID_1&PID_2\n\n\
                       %B%=B_Device, HID\\VID_3&Col01 ; comment\n\
                       [standard.ntamd64.10.0...22000]\n%A%=A_Device_Win11, usb\\vid_1&pid_2\n\
                       [Standard.NTarm64.10.0...19044]\n%C%=C_Device, USB\\VID_9\n\
                       [Strings]\nMfg = \"Some One\"\n";

    #[test]
    fn comments() {
        assert_eq!(strip_inf_comment("A = 1 ; c"), "A = 1 ");
        assert_eq!(strip_inf_comment("A = \"x;y\" ; c"), "A = \"x;y\" ");
    }

    #[test]
    fn driver_ver_and_provider() {
        let ver = DriverVer::from_inf(INF).unwrap();
        assert_eq!(ver.date, "12/01/2026");
        assert_eq!(ver.version, "2026.1201.49.1");
        assert_eq!(ver.ymd(), Ok([2026, 12, 1]));
        assert_eq!(provider(INF).as_deref(), Some("Some One"));
        assert_eq!(
            provider("[Version]\nProvider = Plain\n").as_deref(),
            Some("Plain")
        );
        DriverVer::from_inf("[Version]\nDriverVer =\n").unwrap_err();
        // Only the [Version] section's DriverVer counts.
        DriverVer::from_inf("[Other]\nDriverVer = 1/2/2026,1.2.3.4\n").unwrap_err();
    }

    #[test]
    fn models_named_by_manufacturer() {
        let bindings = model_bindings(INF);
        let found: Vec<(&str, &str)> = bindings
            .iter()
            .map(|b| (b.install.as_str(), b.hardware_id.as_str()))
            .collect();
        // The arm64 section is not named by [Manufacturer]; section names are case-insensitive.
        assert_eq!(
            found,
            [
                ("a_device", "USB\\VID_1&PID_2"),
                ("b_device", "HID\\VID_3&Col01"),
                ("a_device_win11", "usb\\vid_1&pid_2"),
            ]
        );
        assert_eq!(hardware_ids(INF), ["USB\\VID_1&PID_2", "HID\\VID_3&Col01"]);
        let undecorated = "[Manufacturer]\n%M%=Models\n[Models]\n%D%=D, ROOT\\X\n";
        assert_eq!(hardware_ids(undecorated), ["ROOT\\X"]);
    }
}
