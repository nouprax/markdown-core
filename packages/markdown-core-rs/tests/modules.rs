//! Architecture compliance of `src/` (`docs/architecture/editor-integration.md` §1, §7.1):
//! layer import direction (A0.1), no interior mutability (A0.2), and UTF-16
//! offset arithmetic in the text layer alone (A0.4).

use markdown_core::session::Snapshot;
use std::fs;
use std::path::{Path, PathBuf};

/// A0.2: a snapshot can cross threads and outlive the session.
const _: fn() = || {
    fn shared<T: Send + Sync + 'static>() {}
    shared::<Snapshot>();
};

fn files(directory: &Path, found: &mut Vec<PathBuf>) {
    for item in fs::read_dir(directory).expect("expected a folder") {
        let path = item.expect("expected a folder item").path();
        if path.is_dir() {
            files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// Code with comments, strings, and characters blanked out.
fn code(text: &str) -> String {
    let source = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < source.len() {
        let rest = &source[index..];
        if rest.starts_with(b"//") {
            while index < source.len() && source[index] != b'\n' {
                index += 1;
            }
        } else if rest[0] == b'"' {
            index += 1;
            while index < source.len() && source[index] != b'"' {
                index += if source[index] == b'\\' { 2 } else { 1 };
            }
            index += 1;
            out.push_str("\"\"");
        } else if rest[0] == b'\''
            && (rest.get(2) == Some(&b'\'')
                || (rest.get(1) == Some(&b'\\') && rest.get(3) == Some(&b'\'')))
        {
            index += if rest[1] == b'\\' { 4 } else { 3 };
            out.push_str("' '");
        } else {
            out.push(char::from(rest[0]));
            index += 1;
        }
    }
    out
}

/// The words (identifiers, numbers) of `text`, with the line each is on.
fn words(text: &str) -> Vec<(usize, String)> {
    let mut out = vec![];
    let mut word = String::new();
    let mut line = 1;
    for c in text.chars().chain(Some(' ')) {
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if !word.is_empty() {
                out.push((line, core::mem::take(&mut word)));
            }
            if c == '\n' {
                line += 1;
            }
        }
    }
    out
}

fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = vec![];
    files(&root, &mut found);
    found.sort();
    found
        .iter()
        .map(|path| {
            let name = path
                .strip_prefix(&root)
                .expect("expected a source file")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(path).expect("expected a source file");
            (name, code(&text))
        })
        .collect()
}

/// The paths of the `use` items of `text`: `crate::session::text` for
/// `use crate::session::text::{A, B};`, one per item, with its line.
fn imports(text: &str) -> Vec<(usize, String)> {
    let mut out = vec![];
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_start();
        let rest = line
            .strip_prefix("pub use ")
            .or_else(|| line.strip_prefix("pub(crate) use "))
            .or_else(|| line.strip_prefix("use "));
        if let Some(rest) = rest {
            let end = rest.find(['{', ';']).unwrap_or(rest.len());
            out.push((
                index + 1,
                rest[..end].trim_end_matches("::").trim().to_string(),
            ));
        }
    }
    out
}

/// The layer modules of `src/session/`, and the canonical AST below them
/// all, by file, and the import paths each one is forbidden: imports go
/// down the layer table of §1 only, and a path written in place is one.
///
/// - `ast` is the data model at the bottom: it reaches no other module.
/// - `text` (L0) knows no syntax: nothing of the parser, the block tree, the
///   relation index, the driver or the readers.
/// - `tree` (L1, L2) and `index` (L3) are below the driver and the readers.
/// - `drive` (L1) walks the tiles of the block tree and makes nodes of their
///   items: it reaches no parser, and neither the driver nor the readers.
/// - `driver` (L4) is never reachable from a reader, and never reaches one.
/// - `read` (L5) reads L0–L3 and stores nothing; it never reaches the driver.
///
/// Exact-file downward-import prohibitions across the 8-tier DAG (`L0..L6`).
const FORBIDDEN: &[(&str, &[&str])] = &[
    (
        "ast.rs",
        &[
            "crate::contract",
            "crate::features",
            "crate::sum",
            "crate::text",
            "crate::util",
            "crate::kernel",
            "crate::element",
            "crate::to_ast",
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "features.rs",
        &[
            "crate::ast",
            "crate::contract",
            "crate::sum",
            "crate::text",
            "crate::util",
            "crate::kernel",
            "crate::element",
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "contract.rs",
        &[
            "crate::sum",
            "crate::text",
            "crate::util",
            "crate::kernel",
            "crate::element",
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "sum.rs",
        &[
            "crate::text",
            "crate::util",
            "crate::kernel",
            "crate::element",
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "text.rs",
        &[
            "crate::kernel",
            "crate::element",
            "crate::session",
            "crate::event",
            "crate::tokenizer",
            "crate::construct",
            "crate::parser",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/tree.rs",
        &[
            "crate::session::drive",
            "crate::session::driver",
            "crate::session::read",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/scope.rs",
        &[
            "crate::session::drive",
            "crate::session::driver",
            "crate::session::read",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/index.rs",
        &[
            "crate::session::driver",
            "crate::session::read",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/profile.rs",
        &[
            "crate::session::driver",
            "crate::session::read",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
            "crate::session::tree",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/driver.rs",
        &[
            "crate::session::read",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/read.rs",
        &[
            "crate::session::driver",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/drive.rs",
        &[
            "crate::session::driver",
            "crate::session::read",
            "crate::session::index",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::wire",
            "crate::ffi",
        ],
    ),
];

/// Directory-prefix downward-import prohibitions (`L1 util/`, `L2 kernel/`, `L3 element/`).
const FORBIDDEN_DIRS: &[(&str, &[&str])] = &[
    (
        "util/",
        &[
            "crate::kernel",
            "crate::element",
            "crate::session",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "kernel/",
        &[
            "crate::element",
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::oracle",
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "element/",
        &[
            "crate::session",
            "crate::parser",
            "crate::tokenizer",
            "crate::construct",
            "crate::event",
            "crate::state",
            "crate::resolve",
            "crate::subtokenize",
            "crate::to_ast",
            "crate::oracle",
            "crate::wire",
            "crate::ffi",
        ],
    ),
];

fn module_of(file: &str) -> String {
    let trimmed = file.strip_suffix(".rs").unwrap_or(file);
    let trimmed = trimmed.strip_suffix("/mod").unwrap_or(trimmed);
    if trimmed == "lib" {
        "crate".to_string()
    } else {
        format!("crate::{}", trimmed.replace('/', "::"))
    }
}

fn parent_of(module: &str) -> &str {
    match module.rfind("::") {
        Some(at) => &module[..at],
        None => "crate",
    }
}

fn resolve_path(file: &str, raw: &str) -> String {
    let module = module_of(file);
    let parent = parent_of(&module);
    if let Some(rest) = raw.strip_prefix("self::") {
        format!("{module}::{rest}")
    } else if raw == "self" {
        module
    } else if let Some(rest) = raw.strip_prefix("super::") {
        format!("{parent}::{rest}")
    } else if raw == "super" {
        parent.to_string()
    } else {
        raw.to_string()
    }
}

fn check_forbidden(file: &str, text: &str, forbidden: &[&str], bad: &mut Vec<String>) {
    for (line, raw) in imports(text) {
        let path = resolve_path(file, &raw);
        for stem in forbidden {
            if path == *stem || path.starts_with(&format!("{stem}::")) {
                bad.push(format!("{file}:{line}: imports {path}"));
            }
        }
    }
    for stem in forbidden {
        let inline = format!("{stem}::");
        for (index, line) in text.lines().enumerate() {
            if line.contains(&inline) && !line.trim_start().starts_with("use ") {
                bad.push(format!("{file}:{}: names {stem}", index + 1));
            }
        }
    }
}

/// A0.1: no `use` or inline path goes against the 8-tier DAG or element isolation.
#[test]
fn imports_follow_the_tier_order() {
    let sources = sources();
    let mut bad = vec![];
    for (file, forbidden) in FORBIDDEN {
        let (_, text) = sources
            .iter()
            .find(|(name, _)| name == file)
            .unwrap_or_else(|| panic!("expected {file}"));
        check_forbidden(file, text, forbidden, &mut bad);
    }
    for (file, text) in &sources {
        for (prefix, forbidden) in FORBIDDEN_DIRS {
            if file.starts_with(prefix) {
                check_forbidden(file, text, forbidden, &mut bad);
            }
        }
        if let Some(rule) = file
            .strip_prefix("element/")
            .and_then(|rest| rest.strip_suffix(".rs"))
        {
            if rule != "mod" {
                let own_mod = format!("crate::element::{rule}");
                for (line, raw) in imports(text) {
                    let path = resolve_path(file, &raw);
                    if path == "crate::element"
                        || (path.starts_with("crate::element::")
                            && path != own_mod
                            && !path.starts_with(&format!("{own_mod}::")))
                    {
                        bad.push(format!("{file}:{line}: element rule imports {path}"));
                    }
                }
                for (index, line) in text.lines().enumerate() {
                    let trimmed = line.trim_start();
                    if !trimmed.starts_with("use ")
                        && (line.contains("super::") || line.contains("crate::element::"))
                    {
                        bad.push(format!(
                            "{file}:{}: element rule names another element",
                            index + 1
                        ));
                    }
                }
            }
        }
    }
    bad.sort();
    bad.dedup();
    assert!(
        bad.is_empty(),
        "imports against the layers:\n{}",
        bad.join("\n")
    );
}

/// A0.2: nothing under `src/` holds state behind a shared reference.
#[test]
fn no_interior_mutation() {
    // `Cell` alone is also the name of table-cell variants here, so the plain
    // cell type is found by its module, which every use of it must name.
    const MODULES: &[&str] = &["cell", "atomic"];
    const CELLS: &[&str] = &[
        "RefCell",
        "OnceCell",
        "UnsafeCell",
        "LazyCell",
        "Mutex",
        "RwLock",
        "OnceLock",
        "LazyLock",
        "Condvar",
        "thread_local",
    ];
    let mut bad = vec![];
    for (file, text) in sources() {
        let list = words(&text);
        for (index, (line, word)) in list.iter().enumerate() {
            let after_root =
                index > 0 && matches!(list[index - 1].1.as_str(), "core" | "std" | "sync");
            if CELLS.contains(&word.as_str()) || (after_root && MODULES.contains(&word.as_str())) {
                bad.push(format!("{file}:{line}: {word}"));
            }
            if word == "static" && list.get(index + 1).is_some_and(|(_, next)| next == "mut") {
                bad.push(format!("{file}:{line}: static mut"));
            }
        }
    }
    assert!(bad.is_empty(), "interior mutation:\n{}", bad.join("\n"));
}

/// A0.4: offsets are UTF-8 bytes everywhere except in `text.rs`, which alone
/// counts UTF-16 and UTF-32 code units.
///
/// `util/properties/reader.rs` is outside this rule's scope: it decodes the
/// escapes of a frontmatter string into scalars, which is text decoding, not an
/// offset in a document.
#[test]
fn utf16_offsets_are_counted_in_the_text_module_alone() {
    const PAIR_UNITS: &[&str] = &["0xD800", "0xDBFF", "0xDC00", "0xDFFF", "0x10000"];
    let mut bad = vec![];
    for (file, text) in sources() {
        if file == "text.rs" || file == "util/properties/reader.rs" {
            continue;
        }
        let scoped = file.starts_with("session/")
            || file.starts_with("kernel/")
            || file.starts_with("element/")
            || file == "wire.rs"
            || file == "ffi.rs";
        for (line, word) in words(&text) {
            let lower = word.to_ascii_lowercase();
            let counts = (lower.contains("utf16") && word != "Utf16")
                || (lower.contains("utf32") && word != "Utf32");
            let constant = PAIR_UNITS
                .iter()
                .any(|each| each.eq_ignore_ascii_case(&word));
            if lower == "encode_utf16" || (scoped && (counts || constant)) {
                bad.push(format!("{file}:{line}: {word}"));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "UTF-16/UTF-32 arithmetic outside text.rs:\n{}",
        bad.join("\n")
    );
}

fn non_test_code(text: &str) -> &str {
    match text.find("#[cfg(test)]") {
        Some(cut_at) => &text[..cut_at],
        None => text,
    }
}

/// Callback-kernel invariant (§2.2.3, G-ARCH-3/4): non-test `L2` `src/kernel/*.rs`
/// code contains zero `RuleId::*` branches and zero construct `Kind::*` variants
/// (only `Kind::{Document, Text, SoftBreak}` root/text/soft-break assembly in `walk.rs`).
#[test]
fn kernel_is_free_of_construct_exceptions() {
    const FORBIDDEN_KERNEL_TERMS: &[&str] = &[
        "mailto",
        "xmpp",
        "scan_email_proto",
        "scan_email_domain",
        "find_decoded_emails",
        "unpipe",
        "in_table_cell",
        "EmailMode",
        "is_cite_atom",
        "cite_spans",
        "cite_from",
        "item_has_",
    ];
    let mut bad = vec![];
    for (file, full_text) in sources() {
        if !file.starts_with("kernel/") {
            continue;
        }
        let raw_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(&file);
        let raw_src = fs::read_to_string(&raw_path).expect("kernel source");
        let raw_non_test = non_test_code(&raw_src);
        for (index, line) in raw_non_test.lines().enumerate() {
            let code_part = line.split("//").next().unwrap_or("");
            for term in FORBIDDEN_KERNEL_TERMS {
                if code_part.contains(term) {
                    bad.push(format!(
                        "{file}:{}: construct-specific term `{term}` in L2 kernel",
                        index + 1
                    ));
                }
            }
        }

        let text = non_test_code(&full_text);
        for (index, line) in text.lines().enumerate() {
            if line.contains("RuleId::") {
                bad.push(format!("{file}:{}: names RuleId:: in L2 kernel", index + 1));
            }
            let mut rest = line;
            while let Some(at) = rest.find("Kind::") {
                let word_start = at == 0 || !rest.as_bytes()[at - 1].is_ascii_alphanumeric();
                let after = &rest[(at + 6)..];
                let end = after
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(after.len());
                let variant = &after[..end];
                if word_start
                    && !variant.is_empty()
                    && !matches!(variant, "Document" | "Text" | "SoftBreak")
                {
                    bad.push(format!(
                        "{file}:{}: constructs Kind::{variant} in L2 kernel",
                        index + 1
                    ));
                }
                rest = &after[end..];
            }
        }
    }
    assert!(
        bad.is_empty(),
        "construct-specific branches in L2 kernel:\n{}",
        bad.join("\n")
    );
}

/// No file under `src/` suppresses dead-code warnings via `allow(dead_code)`.
#[test]
fn no_dead_code_allows_in_src() {
    let mut bad = vec![];
    for (file, text) in sources() {
        for (index, line) in text.lines().enumerate() {
            if line.contains("allow(dead_code)") {
                bad.push(format!("{file}:{}: allow(dead_code)", index + 1));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "dead_code suppressions in src/:\n{}",
        bad.join("\n")
    );
}
