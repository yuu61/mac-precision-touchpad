use core::time::Duration;
use std::collections::VecDeque;
use std::path::Path;

use super::system::{base64, parse_nodes, parse_packages};
use super::*;

const PROVIDER: &str = "Bingxing Wang";
const COL01: &str =
    "HID\\{00001124-0000-1000-8000-00805F9B34FB}_VID&0001004C_PID&0265&COL01\\8&1A2B3C4D&2&0000";
const BTHENUM: &str = "BTHENUM\\{00001124-0000-1000-8000-00805F9B34FB}_VID&0001004C_PID&0265\\7&2B3C4D5E&0&AABBCCDDEEFF_C00000000";
const USB: &str = "USB\\VID_05AC&PID_0265&MI_01\\7&3C4D5E6F&0&0001";

fn target() -> Target {
    Target {
        version: [2026, 1202, 64, 1],
        date: [2026, 12, 2],
        provider: PROVIDER.to_owned(),
    }
}

fn node(id: &str, present: bool, flags: u32, version: &str, date: &str) -> Node {
    Node {
        instance_id: id.to_owned(),
        present,
        config_flags: flags,
        inf_path: if version.is_empty() {
            String::new()
        } else {
            format!("oem{}.inf", version.len())
        },
        version: version.to_owned(),
        date: date.to_owned(),
        provider: if version.is_empty() {
            String::new()
        } else {
            PROVIDER.to_owned()
        },
    }
}

const NEW: (&str, &str) = ("2026.1202.64.1", "2026-12-02");
const OLD: (&str, &str) = ("2026.1201.49.1", "2026-12-01");

fn updated(id: &str, present: bool) -> Node {
    node(id, present, 0, NEW.0, NEW.1)
}

fn old(id: &str, present: bool, flags: u32) -> Node {
    node(id, present, flags, OLD.0, OLD.1)
}

/// A scripted system: each `nodes` call returns the next snapshot (the last one repeats).
#[derive(Default)]
struct Fake {
    add_codes: VecDeque<i32>,
    snapshots: VecDeque<Vec<Node>>,
    packages: VecDeque<Vec<Package>>,
    calls: Vec<String>,
}

impl Pnp for Fake {
    fn add_driver(&mut self, _inf: &Path) -> Result<i32, String> {
        self.calls.push("add".to_owned());
        Ok(self.add_codes.pop_front().unwrap_or(0))
    }

    fn delete_driver(&mut self, published: &str) -> Result<i32, String> {
        self.calls.push(format!("delete {published}"));
        Ok(0)
    }

    fn nodes(&mut self, _hardware_ids: &[String]) -> Result<Vec<Node>, String> {
        self.calls.push("nodes".to_owned());
        let snapshot = if self.snapshots.len() > 1 {
            self.snapshots.pop_front()
        } else {
            self.snapshots.front().cloned()
        };
        Ok(snapshot.unwrap_or_default())
    }

    fn packages(&mut self) -> Result<Vec<Package>, String> {
        self.calls.push("packages".to_owned());
        let list = if self.packages.len() > 1 {
            self.packages.pop_front()
        } else {
            self.packages.front().cloned()
        };
        Ok(list.unwrap_or_default())
    }

    fn wait(&mut self, time: Duration) {
        self.calls.push(format!("wait {}", time.as_secs()));
    }
}

fn install(fake: &mut Fake) -> Result<Installed, String> {
    install_with(fake, Path::new("x.inf"), &target(), &[])
}

fn adds(fake: &Fake) -> usize {
    fake.calls.iter().filter(|c| *c == "add").count()
}

#[test]
fn node_states() {
    let t = target();
    assert_eq!(classify(&updated(COL01, true), &t), State::Updated);
    assert_eq!(classify(&updated(COL01, false), &t), State::Updated);
    assert_eq!(classify(&old(COL01, false, 0x20), &t), State::Pending);
    assert_eq!(classify(&old(COL01, true, 0x20), &t), State::Installing);
    // Skipped by pnputil: absent or present, without the reinstall mark (other flags do not count).
    assert_eq!(classify(&old(COL01, false, 0x40), &t), State::Missed);
    assert_eq!(classify(&old(COL01, true, 0), &t), State::Missed);
    // No driver at all.
    assert_eq!(classify(&node(USB, true, 0, "", ""), &t), State::Missed);
    // The same version with leading zeros is the same version.
    assert_eq!(
        classify(&node(USB, true, 0, "2026.1202.064.01", NEW.1), &t),
        State::Updated
    );
    // Newer by date, or by version on the same date: outranked, flagged or not.
    let newer_date = node(USB, false, 0x20, "1.0.0.0", "2026-12-03");
    assert_eq!(classify(&newer_date, &t), State::Outranked);
    let newer_version = node(USB, true, 0, "2026.1202.65.1", NEW.1);
    assert_eq!(classify(&newer_version, &t), State::Outranked);
    // A time-based version of an earlier day does not outrank.
    let earlier = node(USB, true, 0, "15.15.0.150", "2026-11-29");
    assert_eq!(classify(&earlier, &t), State::Missed);
    // A newer driver of another provider is not compared (rank decides first).
    let mut inbox = node(BTHENUM, true, 0, "10.0.26100.1", "2026-12-31");
    inbox.provider = "Microsoft".to_owned();
    assert_eq!(classify(&inbox, &t), State::Missed);
}

#[test]
fn one_run_when_every_node_is_updated_or_pending() {
    let mut fake = Fake {
        snapshots: VecDeque::from([vec![
            updated(USB, true),
            updated(BTHENUM, true),
            old(COL01, false, 0x20),
        ]]),
        ..Fake::default()
    };
    let installed = install(&mut fake).unwrap();
    assert_eq!(
        installed,
        Installed {
            runs: 1,
            reboot: false,
            updated: 2,
            pending: 1
        }
    );
    assert_eq!(fake.calls, ["add", "wait 2", "nodes"]);
}

/// The race of `setupapi.dev.log`: the first run skips Col01 without the mark, the second marks it.
#[test]
fn a_skipped_node_runs_pnputil_again() {
    let mut fake = Fake {
        snapshots: VecDeque::from([
            vec![updated(BTHENUM, true), old(COL01, false, 0)],
            vec![updated(BTHENUM, true), old(COL01, false, 0x20)],
        ]),
        ..Fake::default()
    };
    let installed = install(&mut fake).unwrap();
    assert_eq!((installed.runs, installed.pending), (2, 1));
    assert_eq!(adds(&fake), 2);
}

#[test]
fn gives_up_after_three_runs() {
    let mut fake = Fake {
        snapshots: VecDeque::from([vec![updated(BTHENUM, true), old(COL01, true, 0)]]),
        ..Fake::default()
    };
    let error = install(&mut fake).unwrap_err();
    assert!(error.contains(COL01), "{error}");
    assert_eq!(adds(&fake), usize::try_from(RUNS).unwrap());
}

#[test]
fn waits_while_a_present_node_installs() {
    let mut fake = Fake {
        snapshots: VecDeque::from([
            vec![old(COL01, true, 0x20)],
            vec![old(COL01, true, 0x20)],
            vec![updated(COL01, true)],
        ]),
        ..Fake::default()
    };
    assert_eq!(install(&mut fake).unwrap().runs, 1);
    assert_eq!(
        fake.calls,
        [
            "add", "wait 2", "nodes", "wait 1", "nodes", "wait 1", "nodes"
        ]
    );
}

#[test]
fn a_node_that_stays_installing_counts_as_missed() {
    let mut fake = Fake {
        snapshots: VecDeque::from([vec![old(COL01, true, 0x20)]]),
        ..Fake::default()
    };
    install(&mut fake).unwrap_err();
    assert_eq!(adds(&fake), usize::try_from(RUNS).unwrap());
    let waits = fake.calls.iter().filter(|c| *c == "wait 1").count();
    assert_eq!(waits, usize::try_from(RUNS * POLLS).unwrap());
}

#[test]
fn an_outranked_package_fails_at_once() {
    let mut fake = Fake {
        snapshots: VecDeque::from([vec![node(USB, true, 0, "2026.1202.65.1", NEW.1)]]),
        ..Fake::default()
    };
    let error = install(&mut fake).unwrap_err();
    assert!(error.contains("--driver-version"), "{error}");
    assert_eq!(adds(&fake), 1);
}

#[test]
fn pnputil_exit_codes() {
    let run = |code| {
        let mut fake = Fake {
            add_codes: VecDeque::from([code]),
            snapshots: VecDeque::from([vec![updated(USB, true)]]),
            ..Fake::default()
        };
        install(&mut fake)
    };
    assert!(!run(0).unwrap().reboot);
    assert!(!run(ERROR_NO_MORE_ITEMS).unwrap().reboot);
    assert!(run(ERROR_SUCCESS_REBOOT_REQUIRED).unwrap().reboot);
    assert!(run(5).unwrap_err().contains("exit code 5"));
}

#[test]
fn no_matching_node_is_not_an_error() {
    let mut fake = Fake::default();
    let installed = install(&mut fake).unwrap();
    assert_eq!((installed.updated, installed.pending), (0, 0));
}

fn package(published: &str, version: &str, date: &str, signer: &str) -> Package {
    Package {
        published: published.to_owned(),
        version: version.to_owned(),
        date: date.to_owned(),
        signer: signer.to_owned(),
    }
}

const TEST_SIGNER: &str = "WDKTestCert user,133000000000000000";

fn store() -> Vec<Package> {
    vec![
        package("oem253.inf", "2026.1201.49.1", "2026-12-01", TEST_SIGNER),
        package(
            "oem66.inf",
            "2021.3979.1.1000",
            "2021-06-02",
            UPSTREAM_SIGNER,
        ),
        package("oem239.inf", "15.15.0.150", "2026-11-29", TEST_SIGNER),
        package("oem251.inf", "2026.1130.28.1", "2026-11-30", TEST_SIGNER),
        package("oem250.inf", "2026.1130.27.1", "2026-11-30", TEST_SIGNER),
        package("oem107.inf", "2026.1127.12.1", "2026-11-27", TEST_SIGNER),
    ]
}

fn on(id: &str, published: &str, present: bool) -> Node {
    Node {
        inf_path: published.to_owned(),
        ..old(id, present, 0)
    }
}

#[test]
fn uninstall_order() {
    let packages = store();
    // The BT nodes run the newest; an absent USB node still has an older one, older than two
    // packages no node uses (one day, two versions).
    let nodes = [
        on(BTHENUM, "oem253.inf", true),
        on(COL01, "OEM253.INF", false),
        on(USB, "oem239.inf", false),
    ];
    let names = |list: Vec<&Package>| -> Vec<String> {
        list.into_iter().map(|p| p.published.clone()).collect()
    };
    let (delete, kept) = plan_uninstall(&packages, &nodes, false);
    assert_eq!(
        names(delete),
        [
            "oem107.inf",
            "oem250.inf",
            "oem251.inf",
            "oem239.inf",
            "oem253.inf"
        ]
    );
    assert_eq!(names(kept), ["oem66.inf"]);
    let (delete, kept) = plan_uninstall(&packages, &nodes, true);
    assert_eq!(
        names(delete),
        [
            "oem66.inf",
            "oem107.inf",
            "oem250.inf",
            "oem251.inf",
            "oem239.inf",
            "oem253.inf"
        ]
    );
    assert_eq!(names(kept), Vec::<String>::new());
}

#[test]
fn uninstall_deletes_in_order_and_checks_the_store() {
    let upstream_only = vec![store().swap_remove(1)];
    let mut fake = Fake {
        packages: VecDeque::from([store(), upstream_only.clone()]),
        snapshots: VecDeque::from([vec![on(BTHENUM, "oem253.inf", true)]]),
        ..Fake::default()
    };
    uninstall_with(&mut fake, &[], false).unwrap();
    let deletes: Vec<&str> = fake
        .calls
        .iter()
        .filter_map(|c| c.strip_prefix("delete "))
        .collect();
    assert_eq!(
        deletes,
        [
            "oem107.inf",
            "oem239.inf",
            "oem250.inf",
            "oem251.inf",
            "oem253.inf"
        ]
    );
    // With --all, the upstream package left over is an error.
    let mut fake = Fake {
        packages: VecDeque::from([upstream_only.clone(), upstream_only]),
        ..Fake::default()
    };
    let error = uninstall_with(&mut fake, &[], true).unwrap_err();
    assert!(error.contains("oem66.inf"), "{error}");
}

/// Shaped like the output of the scripts on Windows 11 26300 (2026-12-02, MT2 on USB).
#[test]
fn powershell_output() {
    let out = "N\tUSB\\VID_05AC&PID_0265&MI_01\\7&3C4D5E6F&0&0001\t1\t0\toem253.inf\t2026.1201.49.1\t2026-12-01\tBingxing Wang\r\n\
               N\tHID\\X&COL02\\8&1A2B3C4D&2&0001\t0\t32\t\t\t\t\r\n\
               WARNING: something else\r\nEND\r\n";
    let nodes = parse_nodes(out).unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].inf_path, "oem253.inf");
    assert!(nodes[0].present);
    assert_eq!(
        (
            nodes[1].present,
            nodes[1].config_flags,
            nodes[1].version.as_str()
        ),
        (false, 0x20, "")
    );
    // A query that stopped early, or a line of the wrong shape, is an error.
    parse_nodes("N\tA\t1\t0\t\t\t\t\n").unwrap_err();
    parse_nodes("N\tA\t1\t0\t\t\t\nEND\n").unwrap_err();
    parse_nodes("N\tA\t1\tx\t\t\t\t\nEND\n").unwrap_err();
    assert_eq!(parse_nodes("END\n").unwrap(), []);

    // An unsigned package has no signer, so it is not the upstream one (two were in the store).
    let packages = parse_packages(
        "P\toem66.inf\t2021.3979.1.1000\t2021-06-02\tMicrosoft Windows Hardware Compatibility Publisher\n\
         P\toem237.inf\t2026.1128.5.0\t2026-11-28\t\nEND\n",
    )
    .unwrap();
    assert!(is_upstream(&packages[0]));
    assert!(!is_upstream(&packages[1]));
    parse_packages("P\toem66.inf\t2021.3979.1.1000\n").unwrap_err();
}

/// The node reads of the first hardware run (2026-12-02 13:31, trackpad on Bluetooth, package
/// 2026.1202.72.1). The first pnputil run skipped Col01: `setupapi.dev.log` has "is not present"
/// and "does not need to be installed" for it, though pnputil printed it as installed. Col01 came
/// back with the old driver; the second run installed it.
#[test]
fn bluetooth_install_of_the_first_hardware_run() {
    const HID: &str = "HID\\{00001124-0000-1000-8000-00805F9B34FB}_VID&0001004C_PID&0265";
    let row = |id: &str, present: u8, flags: u8, new: bool| {
        let (inf, version, date) = if new {
            ("oem254.inf", "2026.1202.72.1", "2026-12-02")
        } else {
            ("oem253.inf", "2026.1201.49.1", "2026-12-01")
        };
        format!("N\t{id}\t{present}\t{flags}\t{inf}\t{version}\t{date}\t{PROVIDER}\n")
    };
    let read = |col01_new: bool| {
        let out = [
            row(USB, 0, 32, false),
            row(BTHENUM, 1, 0, true),
            row(&format!("{HID}&COL01\\8&1A2B3C4D&2&0000"), 1, 0, col01_new),
            row(&format!("{HID}&COL02\\8&1A2B3C4D&2&0001"), 1, 0, true),
            row(&format!("{HID}&COL03\\8&1A2B3C4D&2&0002"), 1, 0, true),
        ]
        .concat();
        parse_nodes(&format!("{out}END\n")).unwrap()
    };
    let target = Target {
        version: [2026, 1202, 72, 1],
        date: [2026, 12, 2],
        provider: PROVIDER.to_owned(),
    };
    let mut fake = Fake {
        snapshots: VecDeque::from([read(false), read(true)]),
        ..Fake::default()
    };
    let installed = install_with(&mut fake, Path::new("x.inf"), &target, &[]).unwrap();
    assert_eq!(
        installed,
        Installed {
            runs: 2,
            reboot: false,
            updated: 4,
            pending: 1
        }
    );
}

#[test]
fn base64_vectors() {
    // RFC 4648, section 10.
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(plain.as_bytes()), encoded);
    }
}

#[test]
fn target_of_a_stamped_inf() {
    let text = "[Version]\nProvider = %M%\nDriverVer = 12/02/2026,2026.1202.64.1\n\
                [Strings]\nM = \"Bingxing Wang\"\n";
    assert_eq!(Target::from_inf(text), Ok(target()));
}

/// The template's hardware IDs cover every Magic Trackpad 2 node (USB, BTHENUM, the three HID
/// collections), so `uninstall` sees the nodes that use the packages.
#[test]
fn template_ids_cover_the_magic_trackpad_2_nodes() {
    let ids = inf::hardware_ids(&fs::read_to_string(inx()).unwrap());
    let has = |id: &str| ids.iter().any(|i| i.eq_ignore_ascii_case(id));
    assert!(has("USB\\Vid_05ac&Pid_0265&MI_01"));
    assert!(has(
        "BTHENUM\\{00001124-0000-1000-8000-00805f9b34fb}_VID&0001004c_PID&0265"
    ));
    for col in ["Col01", "Col02", "Col03"] {
        assert!(has(&format!(
            "HID\\{{00001124-0000-1000-8000-00805f9b34fb}}_VID&0001004c_PID&0265&{col}"
        )));
    }
}
