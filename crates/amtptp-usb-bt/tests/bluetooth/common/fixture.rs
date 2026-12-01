//! Parsing and accounting for Bluetooth C-oracle fixture records.

use core::fmt::Write as _;

use amtptp_core::hid::status::NtStatus;
use amtptp_usb_bt::bluetooth::DeviceSnapshot;

/// One fixture record: the `key=value` tokens in file order.
#[derive(Debug, Clone)]
pub struct Rec {
    pub fields: Vec<(String, String)>,
}

impl Rec {
    pub fn opt(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn get(&self, key: &str) -> &str {
        self.opt(key)
            .unwrap_or_else(|| panic!("{}: missing key {key}", self.case()))
    }

    pub fn case(&self) -> &str {
        self.fields.first().map_or("?", |(_, v)| v.as_str())
    }

    pub fn num(&self, key: &str) -> i128 {
        num(self.get(key))
    }

    pub fn bytes(&self, key: &str) -> Vec<u8> {
        hex(self.get(key))
    }
}

/// Loads all records of `tests/bluetooth/fixtures/<name>` (comment lines skipped).
pub fn load(name: &str) -> Vec<Rec> {
    let path = format!(
        "{}/tests/bluetooth/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| Rec {
            fields: line
                .split(' ')
                .map(|tok| {
                    let (k, v) = tok
                        .split_once('=')
                        .unwrap_or_else(|| panic!("bad token {tok}"));
                    (k.to_owned(), v.to_owned())
                })
                .collect(),
        })
        .collect()
}

/// `0x..` hex or signed decimal.
pub fn num(s: &str) -> i128 {
    if let Some(h) = s.strip_prefix("0x") {
        i128::from_str_radix(h, 16).unwrap_or_else(|_| panic!("bad hex {s}"))
    } else {
        s.parse().unwrap_or_else(|_| panic!("bad number {s}"))
    }
}

/// Lowercase hex bytes, `-` = empty.
pub fn hex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    assert!(s.len().is_multiple_of(2), "odd hex {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2).expect("ASCII hex bytes"), 16).unwrap())
        .collect()
}

pub fn to_hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        write!(s, "{x:02x}").unwrap();
    }
    s
}

pub fn st(status: NtStatus) -> String {
    format!("0x{:08x}", status as u32)
}

pub fn status(s: &str) -> NtStatus {
    num(s) as u32 as i32
}

/// The identity of the Bluetooth Magic Trackpad 2, the only device the filter is installed on.
const BLUETOOTH_TRACKPAD: (i128, i128) = (0x004C, 0x0265);

/// The VID and PID in a state (README 2.1): zero before C identified the device.
pub fn state_identity(text: &str) -> (i128, i128) {
    let value = |key: &str| {
        text.split(',')
            .find_map(|pair| pair.strip_prefix(&format!("{key}:")))
            .map_or_else(|| panic!("{key} in {text}"), num)
    };
    (value("vid"), value("pid"))
}

/// Whether the record is of the Bluetooth Magic Trackpad 2, or of a device C never identified. The
/// identity is the one C was configuring with (`vid`, `pid`) or had read at start (`attr_vid`,
/// `attr_pid`), else the first non-zero one of its state after the operation (a start reads it) and
/// before it.
pub fn is_bluetooth_trackpad(r: &Rec) -> bool {
    let identity = [("vid", "pid"), ("attr_vid", "attr_pid")]
        .into_iter()
        .find_map(|(vid, pid)| Some((num(r.opt(vid)?), num(r.opt(pid)?))))
        .or_else(|| {
            ["st_out", "st_in"]
                .into_iter()
                .filter_map(|key| r.opt(key))
                .map(state_identity)
                .find(|identity| *identity != (0, 0))
        });
    identity.is_none_or(|identity| identity == BLUETOOTH_TRACKPAD)
}

/// The values the rest of C's identity and its input layout (`ver` .. `y`) may hold in a replayed
/// state: those of the Bluetooth Magic Trackpad 2 (version 0x0100, header 4, finger record 9,
/// button byte 1, the trackpad's X and Y bounds), zero before C identified the device, or 77, the
/// oracle's marker for a layout `ConfigureMultiTouch` overwrites.
const C_CONSTANTS: [(&str, &[&str]); 7] = [
    ("ver", &["0x0000", "0x0100"]),
    ("hdr", &["0", "4", "77"]),
    ("fsz", &["0", "9", "77"]),
    ("fdelta", &["0", "77"]),
    ("bdelta", &["0", "1", "77"]),
    ("x", &["0/0/0", "77/77/77", "250/-3678/3934"]),
    ("y", &["0/0/0", "77/77/77", "250/-2479/2586"]),
];

/// Parses an `st_in` / `st_out` value (README 2.1).
///
/// The port has no field for C's identity and input layout: they are constants of the Bluetooth
/// Magic Trackpad 2. The state must still hold its identity or none, and each other field one of
/// its [`C_CONSTANTS`], so a record of another device cannot be replayed as this one.
pub fn parse_state(text: &str) -> DeviceSnapshot {
    assert!(
        matches!(state_identity(text), (0, 0) | BLUETOOTH_TRACKPAD),
        "not the Bluetooth Magic Trackpad 2: {text}"
    );
    let mut state = DeviceSnapshot::default();
    // C's `IsHidIoDetourCompleted` and `HidIoTarget != NULL` together are the port's open data source.
    let (mut detour, mut target) = (false, false);
    for pair in text.split(',') {
        let (key, value) = pair
            .split_once(':')
            .unwrap_or_else(|| panic!("bad state {pair}"));
        if key == "vid" || key == "pid" {
            continue;
        }
        if let Some((_, allowed)) = C_CONSTANTS.iter().find(|(k, _)| *k == key) {
            assert!(
                allowed.contains(&value),
                "{key}:{value} is not the Bluetooth Magic Trackpad 2's, in {text}"
            );
            continue;
        }
        match key {
            "cfg" => state.device_configured = value == "1",
            "detour" => detour = value == "1",
            "target" => target = value == "1",
            "inp_on" => state.ptp_input_on = value == "1",
            "touch" => state.ptp_report_touch = value == "1",
            "btn" => state.ptp_report_button = value == "1",
            "last" => state.qpc_frequency = num(value) as i64,
            _ => panic!("unknown state key {key}"),
        }
    }
    state.source_open = detour && target;
    state
}

/// The `ev` list of a record (`-` = no events).
pub fn events(r: &Rec) -> Vec<String> {
    match r.opt("ev") {
        None | Some("-") => Vec::new(),
        Some(v) => v.split('|').map(str::to_owned).collect(),
    }
}

/// Splits an event into (name, result) — `Name(args)=result` or `Name(args)`.
pub fn ev_name_result(e: &str) -> (String, Option<String>) {
    let name = e.split('(').next().unwrap_or(e).to_owned();
    let result = e.rsplit_once(")=").map(|(_, value)| value.to_owned());
    (name, result)
}

/// The arguments of an event as (key, value) pairs.
pub fn ev_args(e: &str) -> Vec<(String, String)> {
    let start = e.find('(').map_or(e.len(), |i| i + 1);
    let end = e.rfind(')').unwrap_or(e.len());
    e.get(start..end)
        .expect("valid event argument delimiters")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

/// The state of a started device: configured, its data source open.
pub fn started() -> DeviceSnapshot {
    DeviceSnapshot {
        device_configured: true,
        source_open: true,
        ptp_input_on: true,
        // Both selective-reporting switches on: what the C input path behaved like (it ignored them).
        ptp_report_touch: true,
        ptp_report_button: true,
        qpc_frequency: 10_000_000,
    }
}

/// Counts records per named category and checks the totals at the end.
#[derive(Debug, Default)]
pub struct Tally {
    pub counts: Vec<(String, usize)>,
}

impl Tally {
    pub fn add(&mut self, category: &str) {
        match self.counts.iter_mut().find(|(c, _)| c == category) {
            Some((_, n)) => *n += 1,
            None => self.counts.push((category.to_owned(), 1)),
        }
    }

    pub fn get(&self, category: &str) -> usize {
        self.counts
            .iter()
            .find(|(c, _)| c == category)
            .map_or(0, |(_, n)| *n)
    }

    /// Asserts the exact per-category counts (order-insensitive) and returns the total.
    pub fn assert(&self, expected: &[(&str, usize)]) -> usize {
        let mut got: Vec<(String, usize)> = self.counts.clone();
        got.sort();
        let mut want: Vec<(String, usize)> = expected
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(c, n)| ((*c).to_owned(), *n))
            .collect();
        want.sort();
        assert_eq!(got, want, "per-category record counts");
        got.iter().map(|(_, n)| n).sum()
    }
}
