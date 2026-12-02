//! `cargo xtask check docs`: the links and anchors of the Markdown files, the crate paths that the
//! current documents name, and the host workspace's rustdoc.
//!
//! - Links: every relative link (`[text](target)` or `[label]: target`) of every Markdown file git
//!   lists must name a file or directory git lists. The list, not the file system, decides, so a
//!   link that differs from the file name in case fails here as it does on GitHub. An anchor on a
//!   Markdown file must be one of its headings' GitHub anchors; on another file only a line anchor
//!   (`#L29`, `#L29-L35`) is allowed, within the file. Fenced code is not read.
//! - Crate paths: a path in backticks that starts with a crate name (`amtptp_core::…`,
//!   `amtptp_usb_bt::…`, `wdf_support::…`) must name modules that exist, and its remaining names must
//!   occur in the code (comments aside) of the last module or of its submodules. The [`HISTORY`]
//!   documents describe old code and are left out. Paths without a crate name and bare file names
//!   are not checked.
//! - Rustdoc: `cargo doc --no-deps --workspace` in the host workspace with `-D warnings`, which
//!   includes the intra-doc links. The driver workspace is not documented: it needs the WDK.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

use crate::check::git_files;
use crate::drivers::cargo_program;
use crate::paths::repo_root;
use crate::process;

/// Documents (or folders of them) whose crate paths name the code as it was.
const HISTORY: [&str; 3] = [
    // The C drivers' specs, written before the port.
    "docs/rust-port/specs/",
    // The record of the retired UMDF driver.
    "docs/rust-port/usbum.md",
    "docs/rust-port/packaging-history.md",
];

/// The crates whose paths the documents name, with their source folder (which holds `lib.rs`).
const CRATES: [(&str, &str); 3] = [
    ("amtptp_core", "crates/amtptp-core/src"),
    ("amtptp_usb_bt", "crates/amtptp-usb-bt/src"),
    ("wdf_support", "drivers/wdf-support"),
];

/// Runs the three checks and reports every problem.
pub fn docs() -> Result<(), String> {
    let root = repo_root();
    let read = |path: &str| fs::read_to_string(root.join(path)).ok();
    let repo = Repo::new(git_files(&[])?, &read);
    let problems = problems(&repo);
    for problem in &problems {
        eprintln!("xtask: {problem}");
    }
    let documents = if problems.is_empty() {
        let count = repo.files.iter().filter(|f| has_extension(f, "md")).count();
        println!("xtask: {count} Markdown files: every link, anchor and crate path resolves");
        Ok(())
    } else {
        Err(format!(
            "{} broken link(s), anchor(s) or crate path(s) in the documents",
            problems.len()
        ))
    };
    let mut rustdoc = Command::new(cargo_program());
    rustdoc
        .current_dir(&root)
        .env_remove("CARGO_ENCODED_RUSTDOCFLAGS")
        .env("RUSTDOCFLAGS", "-D warnings")
        .args(["doc", "--locked", "--no-deps", "--workspace"]);
    let rustdoc = process::run(&mut rustdoc, "cargo doc (host workspace)");
    documents.and(rustdoc)
}

/// The files git lists, the folders that hold them, and a way to read a file.
struct Repo<'a> {
    files: BTreeSet<String>,
    /// Every folder with a listed file below it; `""` is the repository root.
    dirs: BTreeSet<String>,
    read: &'a dyn Fn(&str) -> Option<String>,
}

impl<'a> Repo<'a> {
    fn new(
        files: impl IntoIterator<Item = String>,
        read: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let files: BTreeSet<String> = files.into_iter().collect();
        let mut dirs = BTreeSet::from([String::new()]);
        for file in &files {
            let mut path = file.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                dirs.insert(parent.to_owned());
                path = parent;
            }
        }
        Self { files, dirs, read }
    }
}

/// Every broken link, anchor and crate path, as `file:line: problem`.
fn problems(repo: &Repo<'_>) -> Vec<String> {
    let mut anchors = BTreeMap::new();
    let mut identifiers = BTreeMap::new();
    let mut problems = Vec::new();
    for doc in repo.files.iter().filter(|f| has_extension(f, "md")) {
        let Some(text) = (repo.read)(doc) else {
            continue;
        };
        let history = HISTORY.iter().any(|h| doc.starts_with(h));
        for (number, line) in prose_lines(&text) {
            for target in link_targets(line) {
                if let Err(e) = check_link(repo, doc, target, &mut anchors) {
                    problems.push(format!("{doc}:{number}: {e}"));
                }
            }
            if history {
                continue;
            }
            for path in crate_paths(line) {
                if let Err(e) = check_crate_path(repo, path, &mut identifiers) {
                    problems.push(format!("{doc}:{number}: {e}"));
                }
            }
        }
    }
    problems
}

/// The lines outside fenced code, numbered from 1. The fence lines are left out too.
fn prose_lines(markdown: &str) -> Vec<(usize, &str)> {
    let mut fence: Option<char> = None;
    let mut lines = Vec::new();
    for (index, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        let marker = ['`', '~']
            .into_iter()
            .find(|&c| trimmed.starts_with(&String::from(c).repeat(3)));
        match (fence, marker) {
            (None, Some(c)) => fence = Some(c),
            (Some(open), Some(c)) if open == c => fence = None,
            (None, None) => lines.push((index + 1, line)),
            (Some(_), _) => {}
        }
    }
    lines
}

/// The targets of the links on `line`, outside code spans.
fn link_targets(line: &str) -> Vec<&str> {
    let mut targets = Vec::new();
    if let Some(rest) = line.trim_start().strip_prefix('[')
        && let Some((_, definition)) = rest.split_once("]: ")
    {
        targets.extend(definition.split_whitespace().next());
    }
    for prose in line.split('`').step_by(2) {
        for after in prose.split("](").skip(1) {
            if let Some((inside, _)) = after.split_once(')') {
                targets.extend(inside.split_whitespace().next());
            }
        }
    }
    targets.retain(|t| !t.contains("://") && !t.starts_with("mailto:"));
    targets
}

/// Checks one link of `doc`: the file or folder it names, then its anchor.
fn check_link(
    repo: &Repo<'_>,
    doc: &str,
    target: &str,
    anchors: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let (path, anchor) = target
        .split_once('#')
        .map_or((target, None), |(path, anchor)| (path, Some(anchor)));
    let resolved = if path.is_empty() {
        Some(doc.to_owned())
    } else {
        resolve(doc, path)
    };
    let Some(resolved) =
        resolved.filter(|r| repo.files.contains(r) || repo.dirs.contains(r.trim_end_matches('/')))
    else {
        return Err(format!("`{target}`: git lists no such file or folder"));
    };
    let Some(anchor) = anchor else {
        return Ok(());
    };
    if has_extension(&resolved, "md") {
        let headings = anchors.entry(resolved.clone()).or_insert_with(|| {
            (repo.read)(&resolved).map_or_else(BTreeSet::new, |text| heading_anchors(&text))
        });
        if headings.contains(anchor) {
            Ok(())
        } else {
            Err(format!("`{target}`: no heading has the anchor `#{anchor}`"))
        }
    } else if let Some(last) = line_anchor(anchor) {
        let lines = (repo.read)(&resolved).map_or(0, |text| text.lines().count());
        if (1..=lines).contains(&last) {
            Ok(())
        } else {
            Err(format!("`{target}`: the file has {lines} lines"))
        }
    } else {
        Err(format!(
            "`{target}`: only a line anchor can follow a file that is not Markdown"
        ))
    }
}

/// `path` relative to the folder of `doc` (or, with a leading `/`, to the repository root),
/// normalized; `None` if it climbs above the root.
fn resolve(doc: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = if path.starts_with('/') {
        Vec::new()
    } else {
        let mut parts: Vec<&str> = doc.split('/').collect();
        parts.pop();
        parts
    };
    let folder = path.ends_with('/');
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    let mut resolved = parts.join("/");
    if folder && !resolved.is_empty() {
        resolved.push('/');
    }
    Some(resolved)
}

/// The last line a line anchor names: `L29` or `L29-L35`.
fn line_anchor(anchor: &str) -> Option<usize> {
    let number = |l: &str| l.strip_prefix('L')?.parse::<usize>().ok();
    match anchor.split_once('-') {
        None => number(anchor),
        Some((first, last)) => {
            number(first)?;
            number(last)
        }
    }
}

/// Whether the file name in `path` ends in `.extension`, in this case (git's, and GitHub's).
fn has_extension(path: &str, extension: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, e)| e == extension)
}

/// The GitHub anchors of the ATX headings of `markdown`. A repeated anchor gets `-1`, `-2`, …
fn heading_anchors(markdown: &str) -> BTreeSet<String> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut anchors = BTreeSet::new();
    for (_, line) in prose_lines(markdown) {
        let Some(text) = atx_heading(line) else {
            continue;
        };
        let slug = slug(text);
        let count = seen.entry(slug.clone()).or_insert(0);
        anchors.insert(if *count == 0 {
            slug
        } else {
            format!("{slug}-{count}")
        });
        *count += 1;
    }
    anchors
}

/// The text of an ATX heading (`## Text`), without a closing sequence of `#`.
fn atx_heading(line: &str) -> Option<&str> {
    let indented = line.trim_start_matches(' ');
    if line.len() - indented.len() > 3 || !indented.starts_with('#') {
        return None;
    }
    let text = indented.trim_start_matches('#');
    if indented.len() - text.len() > 6 || !(text.is_empty() || text.starts_with(' ')) {
        return None;
    }
    let text = text.trim();
    let open = text.trim_end_matches('#');
    Some(if open.is_empty() || open.ends_with(' ') {
        open.trim_end()
    } else {
        text
    })
}

/// GitHub's anchor of a heading: lower case, punctuation removed (`-` and `_` kept), each space a
/// `-`.
fn slug(heading: &str) -> String {
    heading
        .to_lowercase()
        .chars()
        .filter(|&c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// The paths in the code spans of `line` that start with one of [`CRATES`], without a trailing
/// `()`.
fn crate_paths(line: &str) -> Vec<&str> {
    line.split('`')
        .skip(1)
        .step_by(2)
        .map(|span| {
            let span = span.trim();
            span.strip_suffix("()").unwrap_or(span)
        })
        .filter(|span| {
            let mut segments = span.split("::");
            segments
                .next()
                .is_some_and(|name| CRATES.iter().any(|(krate, _)| *krate == name))
                && span.contains("::")
                && segments.all(is_identifier)
        })
        .collect()
}

fn is_identifier(word: &str) -> bool {
    word.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Checks a crate path: the modules it names, then that its other names occur in the last module or
/// in its submodules.
fn check_crate_path(
    repo: &Repo<'_>,
    path: &str,
    identifiers: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let mut segments = path.split("::");
    let source = segments
        .next()
        .and_then(|name| CRATES.iter().find(|(krate, _)| *krate == name))
        .map_or("", |(_, source)| source);
    let mut dir = source.to_owned();
    let mut module = format!("{source}/lib.rs");
    let names: Vec<&str> = segments.collect();
    let mut rest = names.as_slice();
    while let Some((first, tail)) = rest.split_first() {
        let Some(file) = [format!("{dir}/{first}.rs"), format!("{dir}/{first}/mod.rs")]
            .into_iter()
            .find(|file| repo.files.contains(file))
        else {
            break;
        };
        module = file;
        dir = format!("{dir}/{first}");
        rest = tail;
    }
    let below = format!("{dir}/");
    let subtree: Vec<&String> = repo
        .files
        .iter()
        .filter(|f| **f == module || (f.starts_with(&below) && has_extension(f, "rs")))
        .collect();
    for name in rest {
        let found = subtree.iter().any(|file| {
            identifiers
                .entry((*file).clone())
                .or_insert_with(|| code_identifiers(&(repo.read)(file).unwrap_or_default()))
                .contains(*name)
        });
        if !found {
            return Err(format!(
                "`{path}`: no `{name}` in the code of {module} or its submodules"
            ));
        }
    }
    Ok(())
}

/// The identifiers of Rust code, with line comments (doc comments included) left out.
fn code_identifiers(code: &str) -> BTreeSet<String> {
    code.lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .flat_map(|code| code.split(|c: char| !(c.is_alphanumeric() || c == '_')))
        .filter(|word| is_identifier(word))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests;
