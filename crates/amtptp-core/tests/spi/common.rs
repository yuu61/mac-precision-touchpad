//! Shared fixture parsing for the C-oracle replay tests (see `tests/spi/fixtures/README.md`).

use std::collections::BTreeMap;

#[path = "../support/fixture.rs"]
mod format;
pub use format::{Tally, hex, to_hex};

/// One fixture line: `key=value` fields, split at the first `=`.
#[derive(Debug, Clone)]
pub struct Record {
    pub line: usize,
    pub fields: BTreeMap<String, String>,
}

impl Record {
    pub fn get(&self, key: &str) -> &str {
        match self.fields.get(key) {
            Some(v) => v.as_str(),
            None => panic!("line {}: missing field `{key}`", self.line),
        }
    }

    pub fn opt(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    pub fn case(&self) -> &str {
        self.opt("case").or_else(|| self.opt("seq")).unwrap_or("?")
    }

    /// 8-hex-digit status/code field as the raw 32 bits.
    pub fn hex32(&self, key: &str) -> u32 {
        u32::from_str_radix(self.get(key), 16)
            .unwrap_or_else(|e| panic!("line {}: {key}: {e}", self.line))
    }

    /// Status field as NTSTATUS (i32 bit pattern).
    pub fn status(&self, key: &str) -> i32 {
        self.hex32(key) as i32
    }

    pub fn hex16(&self, key: &str) -> u16 {
        u16::from_str_radix(self.get(key), 16)
            .unwrap_or_else(|e| panic!("line {}: {key}: {e}", self.line))
    }

    pub fn dec<T: core::str::FromStr>(&self, key: &str) -> T
    where
        T::Err: core::fmt::Debug,
    {
        self.get(key)
            .parse()
            .unwrap_or_else(|e| panic!("line {}: {key}: {e:?}", self.line))
    }

    /// Hex byte string; `-` is empty.
    pub fn bytes(&self, key: &str) -> Vec<u8> {
        hex(self.get(key))
    }

    pub fn has(&self, key: &str) -> bool {
        self.fields.contains_key(key)
    }
}

/// Loads `tests/spi/fixtures/<name>` and parses every non-empty line.
pub fn load(name: &str) -> Vec<Record> {
    format::records(env!("CARGO_MANIFEST_DIR"), "spi", name)
        .into_iter()
        .map(|(line, fields)| Record {
            line,
            fields: fields.into_iter().collect(),
        })
        .collect()
}

/// `PRE(i) = (0xA0 + i) mod 256`: the prefill of every caller-owned buffer.
pub fn prefill(len: usize) -> Vec<u8> {
    (0..len).map(|i| (0xA0_usize + i) as u8).collect()
}

/// `offset:value` list of bytes that differ between `before` and `after`, or `-`.
pub fn chg(before: &[u8], after: &[u8]) -> String {
    let parts: Vec<String> = before
        .iter()
        .zip(after)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (_, b))| format!("{i}:{b:02x}"))
        .collect();
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(",")
    }
}

/// Splits the `wdf` field into `(function, status)` pairs.
pub fn wdf_failures(r: &Record) -> Vec<(String, String)> {
    let w = r.get("wdf");
    if w == "-" {
        return Vec::new();
    }
    w.split(',')
        .map(|e| {
            let (f, s) = e.split_once(':').expect("wdf entry");
            (f.to_owned(), s.to_owned())
        })
        .collect()
}
