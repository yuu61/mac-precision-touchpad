use super::*;

/// An in-memory repository of `(path, text)` files.
fn checked(files: &[(&str, &str)], doc: &str, target: &str) -> Result<(), String> {
    let texts: BTreeMap<String, String> = files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect();
    let read = |path: &str| texts.get(path).cloned();
    let repo = Repo::new(texts.keys().cloned(), &read);
    check_link(&repo, doc, target, &mut BTreeMap::new())
}

#[test]
fn slugs_follow_github() {
    for (heading, anchor) in [
        (
            "Not verified (no device test on this machine)",
            "not-verified-no-device-test-on-this-machine",
        ),
        (
            "Sleep and resume on hardware",
            "sleep-and-resume-on-hardware",
        ),
        (
            "Framework version and OS floor",
            "framework-version-and-os-floor",
        ),
        (
            "Fixture coverage (`crates/amtptp-core/tests/spi/`)",
            "fixture-coverage-cratesamtptp-coretestsspi",
        ),
        ("C function to Rust function", "c-function-to-rust-function"),
        (
            "Driver (stage 2): `drivers/usb`",
            "driver-stage-2-driversusb",
        ),
        (
            "Hardware verification (2026-11-27, `REV_0871`)",
            "hardware-verification-2026-11-27-rev_0871",
        ),
        ("A  B", "a--b"),
    ] {
        assert_eq!(slug(heading), anchor, "{heading}");
    }
}

#[test]
fn anchors_count_repeats_and_skip_code() {
    let markdown = "# Title\n\
                    ## Notes\n\
                    ```text\n\
                    # not a heading\n\
                    ```\n\
                    ## Notes ##\n\
                    #NoSpace\n\
                    \x20   # indented code\n\
                    ### Notes\n";
    assert_eq!(
        heading_anchors(markdown),
        BTreeSet::from([
            "title".to_owned(),
            "notes".to_owned(),
            "notes-1".to_owned(),
            "notes-2".to_owned(),
        ])
    );
}

#[test]
fn fenced_lines_are_left_out() {
    let markdown = "a\n```\n[x](gone.md)\n~~~\nstill code\n```\nb\n~~~\n```\n~~~\nc";
    let lines: Vec<(usize, &str)> = prose_lines(markdown);
    assert_eq!(lines, [(1, "a"), (7, "b"), (11, "c")]);
}

#[test]
fn link_targets_outside_code() {
    assert_eq!(
        link_targets("See [a](a.md), [`b`](../b.md#x \"title\") and `[c](c.md)`."),
        ["a.md", "../b.md#x"]
    );
    assert_eq!(
        link_targets("[`VENDOR_TLC`]: ../../crates/sdp.rs"),
        ["../../crates/sdp.rs"]
    );
    assert_eq!(
        link_targets("[web](https://example.com/x) [mail](mailto:a@b) [here](#local)"),
        ["#local"]
    );
}

#[test]
fn links_resolve_against_the_listed_files() {
    let files = [
        ("README.md", "# Top\n"),
        ("docs/a.md", "# A\n## Local part\n"),
        ("docs/sub/b.md", "# B\n## Not verified (no device)\n"),
        ("src/x.rs", "fn a() {}\nfn b() {}\nfn c() {}\n"),
    ];
    let ok = |target| checked(&files, "docs/a.md", target);
    ok("sub/b.md").unwrap();
    ok("sub/b.md#not-verified-no-device").unwrap();
    ok("../README.md#top").unwrap();
    ok("#local-part").unwrap();
    ok("../src/").unwrap();
    ok("../src").unwrap();
    ok("../").unwrap();
    ok("/src/x.rs").unwrap();
    ok("../src/x.rs#L3").unwrap();
    ok("../src/x.rs#L1-L3").unwrap();
    for broken in [
        "sub/B.md",
        "../readme.md",
        "sub/b.md#missing",
        "#nope",
        "../src/x.rs#L4",
        "../src/x.rs#L1-L4",
        "../src/x.rs#fn-a",
        "../../README.md",
        "../src/x.rs/",
        "gone/",
    ] {
        ok(broken).unwrap_err();
    }
}

#[test]
fn history_documents_keep_their_crate_paths() {
    let texts: BTreeMap<String, String> = [
        ("crates/amtptp-core/src/lib.rs", "pub mod io;\n"),
        (
            "crates/amtptp-core/src/io.rs",
            "pub fn read() {} // old_name\n",
        ),
        (
            "docs/now.md",
            "`amtptp_core::io::read`, `amtptp_core::io::old_name()`\n",
        ),
        ("docs/rust-port/usbum.md", "`amtptp_core::io::old_name`\n"),
        ("docs/rust-port/specs/x.md", "`amtptp_core::gone::thing`\n"),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_owned(), text.to_owned()))
    .collect();
    let read = |path: &str| texts.get(path).cloned();
    let repo = Repo::new(texts.keys().cloned(), &read);
    assert_eq!(
        problems(&repo),
        [
            "docs/now.md:1: `amtptp_core::io::old_name`: no `old_name` in the code of \
          crates/amtptp-core/src/io.rs or its submodules"
        ]
    );
}

#[test]
fn crate_paths_are_the_qualified_ones() {
    assert_eq!(
        crate_paths(
            "`amtptp_core::io` `wdf_support::hid::read_xfer_packet()` `io::pipeline` \
             `amtptp_core` `amtptp_core::hid::{a, b}` `amtptp_usb_bt::usb::Packet::Delivered`"
        ),
        [
            "amtptp_core::io",
            "wdf_support::hid::read_xfer_packet",
            "amtptp_usb_bt::usb::Packet::Delivered",
        ]
    );
}

/// Paths into this repository's crates: modules, items, re-exports and methods resolve; removed
/// names do not.
#[test]
fn crate_paths_resolve_in_this_repository() {
    let root = repo_root();
    let read = |path: &str| fs::read_to_string(root.join(path)).ok();
    let repo = Repo::new(git_files(&[]).unwrap(), &read);
    let mut identifiers = BTreeMap::new();
    let mut check = |path| check_crate_path(&repo, path, &mut identifiers);
    for good in [
        "amtptp_core::io",
        "amtptp_core::io::pipeline::deliver_to_parked_read",
        "amtptp_core::domain::ContactTracker",
        "amtptp_core::spi::io::SpiIo::query_lower_attributes",
        "amtptp_usb_bt::usb::config::CONFIG_TABLE",
        "wdf_support::hid::read_xfer_packet",
    ] {
        check(good).unwrap();
    }
    for stale in [
        "wdf_support::wdm::request_user_buffer",
        "amtptp_core::application::ReportingState",
        "amtptp_core::io::pipeline::no_such_function",
    ] {
        check(stale).unwrap_err();
    }
}

#[test]
fn comments_are_not_code() {
    assert_eq!(
        code_identifiers("let a_1 = b; // c d\n/// e\nfn f() {}"),
        BTreeSet::from(["a_1", "b", "let", "fn", "f"].map(str::to_owned))
    );
}
