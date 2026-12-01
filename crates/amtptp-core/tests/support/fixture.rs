//! The C-oracle fixture format that the replay tests of both host crates share: one record per line,
//! `key=value` tokens separated by single spaces, hex byte strings with `-` for none, and a tally that
//! puts every record of a file into exactly one named bucket.
//!
//! Included through `#[path]` by the harnesses of the `spi` test binary here and of the `usb` and
//! `bluetooth` test binaries of `amtptp-usb-bt`. Each harness keeps its own record type, because the
//! field notations of the three fixture sets differ (status as `c0000206` or `0xc0000206`, numbers as
//! hex or decimal).
#![allow(
    dead_code,
    reason = "Each integration test target uses a different subset of the format"
)]

use core::fmt::Write as _;
use std::collections::BTreeMap;

/// Lowercase hex digits to bytes; `-` is no bytes.
pub fn hex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    assert!(s.len().is_multiple_of(2), "odd hex length: {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2).expect("ASCII hex bytes"), 16).expect("hex"))
        .collect()
}

/// Bytes to lowercase hex digits; no bytes is `-`.
pub fn to_hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".to_owned();
    }
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").expect("formatting hex into a String");
    }
    hex
}

/// The `key=value` tokens of one record, in file order. Panics on a token without `=` and on a key
/// that appears twice.
pub fn fields(line_no: usize, line: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for token in line.split(' ') {
        let (key, value) = token
            .split_once('=')
            .unwrap_or_else(|| panic!("line {line_no}: token without '=': {token:?}"));
        assert!(
            fields.iter().all(|(k, _)| k != key),
            "line {line_no}: duplicate key {key}"
        );
        fields.push((key.to_owned(), value.to_owned()));
    }
    fields
}

/// The records of `tests/<set>/fixtures/<name>` under `manifest_dir`, with their 1-based line numbers.
/// Empty lines and `#` comment lines are skipped.
pub fn records(manifest_dir: &str, set: &str, name: &str) -> Vec<(usize, Vec<(String, String)>)> {
    let path = format!("{manifest_dir}/tests/{set}/fixtures/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|(i, line)| (i + 1, fields(i + 1, line)))
        .collect()
}

/// Counts the records of a file per named bucket, so that the test can check that every record was
/// accounted for exactly once.
#[derive(Debug, Default)]
pub struct Tally {
    counts: BTreeMap<String, usize>,
}

impl Tally {
    /// Counts one record in `bucket`.
    pub fn add(&mut self, bucket: &str) {
        *self.counts.entry(bucket.to_owned()).or_default() += 1;
    }

    /// The records counted in `bucket`.
    pub fn get(&self, bucket: &str) -> usize {
        self.counts.get(bucket).copied().unwrap_or(0)
    }

    /// All records counted.
    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }

    /// Asserts the exact count of every bucket (buckets expected with 0 records may be listed) and
    /// returns the total.
    pub fn assert_counts(&self, expected: &[(&str, usize)]) -> usize {
        let expected: BTreeMap<String, usize> = expected
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(bucket, count)| ((*bucket).to_owned(), *count))
            .collect();
        assert_eq!(self.counts, expected, "records per bucket");
        self.total()
    }

    /// Prints the buckets of `file`, then asserts the total and the exact count of every bucket.
    pub fn assert_exact(&self, file: &str, total: usize, expected: &[(&str, usize)]) {
        for (bucket, count) in &self.counts {
            println!("{file}: {bucket} = {count}");
        }
        assert_eq!(self.total(), total, "{file}: records accounted");
        self.assert_counts(expected);
    }
}
