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
/// Exact-file downward-import prohibitions across the 8-tier DAG (`L0..L7`).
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
            "crate::session",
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
            "crate::wire",
            "crate::ffi",
        ],
    ),
    (
        "session/tree.rs",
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
        "session/scope.rs",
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
        "session/part.rs",
        &[
            "crate::session::driver",
            "crate::session::read",
            "crate::session::index",
            "crate::session::profile",
            "crate::session::context",
            "crate::session::command",
            "crate::session::format",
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
        &["crate::session::driver", "crate::wire", "crate::ffi"],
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
            "crate::wire",
            "crate::ffi",
        ],
    ),
    ("element/", &["crate::session", "crate::wire", "crate::ffi"]),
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
        "LINK_REFERENCE_SIZE_MAX",
    ];
    let mut bad = vec![];
    for (file, full_text) in sources() {
        if file.starts_with("session/") {
            let text = non_test_code(&full_text);
            for (index, line) in text.lines().enumerate() {
                if line.contains("RuleId::") {
                    bad.push(format!(
                        "{file}:{}: names RuleId:: in L4/L5 session",
                        index + 1
                    ));
                }
            }
            continue;
        }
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
        "construct-specific branches in L2/L4/L5:\n{}",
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

/// Single-scheduler & syntax-blind `L2`/`L4`/`L5` invariant:
/// - `session/{driver,tree,scope,read}.rs` never reference `TapeBuilder`, `BlockProbe`, or `ClaimSink`
///   (`Kernel` in `L2` is the sole block scheduler and sole `TapeBuilder` writer).
/// - Every `L2` scheduler file (`kernel/{mod,table,run,inline,pair,probe,walk}.rs`, i.e. all of
///   `src/kernel/` outside §3.4 byte-stream monoids in `kernel/seam.rs`) and every `L4`/`L5`
///   session file (`session/{mod,profile,index,scope,tree,driver,read}.rs`) contains zero
///   non-whitespace character byte literals (`b'...'`) and zero non-whitespace byte-string
///   literals (`b"..."`).
#[test]
fn kernel_is_sole_block_scheduler_and_tape_writer() {
    const SESSION_FILES: &[&str] = &[
        "session/driver.rs",
        "session/part.rs",
        "session/tree.rs",
        "session/scope.rs",
        "session/read.rs",
    ];
    const FORBIDDEN_SESSION_ITEMS: &[&str] = &["TapeBuilder", "BlockProbe", "ClaimSink"];
    const BLIND_RULE_FILES: &[&str] = &[
        "kernel/mod.rs",
        "kernel/table.rs",
        "kernel/run.rs",
        "kernel/inline.rs",
        "kernel/pair.rs",
        "kernel/probe.rs",
        "kernel/walk.rs",
        "session/mod.rs",
        "session/profile.rs",
        "session/index.rs",
        "session/scope.rs",
        "session/tree.rs",
        "session/part.rs",
        "session/driver.rs",
        "session/read.rs",
    ];

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = vec![];

    for &file in SESSION_FILES {
        let raw_src = fs::read_to_string(root.join(file)).expect("session source");
        let clean = code(non_test_code(&raw_src));
        for (line_num, word) in words(&clean) {
            if FORBIDDEN_SESSION_ITEMS.contains(&word.as_str()) {
                bad.push(format!("{file}:{line_num}: references {word} outside L2"));
            }
        }
    }

    let is_pure_ws_slice = |inner: &str| -> bool {
        let bytes = inner.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            match bytes[idx] {
                b' ' | b'\t' => idx += 1,
                b'\\' => match bytes.get(idx + 1).copied() {
                    Some(b't' | b'r' | b'n') => idx += 2,
                    _ => return false,
                },
                _ => return false,
            }
        }
        true
    };

    for &file in BLIND_RULE_FILES {
        let raw_src = fs::read_to_string(root.join(file)).expect("syntax-blind source");
        let raw_non_test = non_test_code(&raw_src);
        for (idx, line) in raw_non_test.lines().enumerate() {
            let line_num = idx + 1;
            let code_part = line.split("//").next().unwrap_or("");
            let bytes = code_part.as_bytes();
            let mut pos = 0usize;
            while pos < bytes.len() {
                if bytes[pos] == b'"'
                    && (pos == 0 || (bytes[pos - 1] != b'b' && bytes[pos - 1] != b'r'))
                {
                    pos += 1;
                    while pos < bytes.len() && bytes[pos] != b'"' {
                        pos += if bytes[pos] == b'\\' { 2 } else { 1 };
                    }
                    pos += 1;
                    continue;
                }
                if bytes[pos] == b'b'
                    && pos + 1 < bytes.len()
                    && bytes[pos + 1] == b'"'
                    && (pos == 0
                        || (!bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_'))
                {
                    let start = pos;
                    pos += 2;
                    while pos < bytes.len() && bytes[pos] != b'"' {
                        pos += if bytes[pos] == b'\\' { 2 } else { 1 };
                    }
                    if pos < bytes.len() {
                        let inner = &code_part[(start + 2)..pos];
                        if !is_pure_ws_slice(inner) {
                            let lit = &code_part[start..=pos];
                            bad.push(format!(
                                "{file}:{line_num}: non-whitespace syntax byte-string literal {lit}"
                            ));
                        }
                        pos += 1;
                        continue;
                    }
                }
                if pos + 3 < bytes.len()
                    && bytes[pos] == b'b'
                    && bytes[pos + 1] == b'\''
                    && (pos == 0
                        || (!bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_'))
                {
                    let end_q = if bytes[pos + 2] == b'\\' {
                        pos + 4
                    } else {
                        pos + 3
                    };
                    if end_q < bytes.len() && bytes[end_q] == b'\'' {
                        let lit = &code_part[pos..=end_q];
                        if !matches!(lit, "b' '" | "b'\\t'" | "b'\\r'" | "b'\\n'") {
                            bad.push(format!(
                                "{file}:{line_num}: non-whitespace syntax byte literal {lit}"
                            ));
                        }
                        pos = end_q + 1;
                        continue;
                    }
                }
                pos += 1;
            }
        }
    }

    assert!(
        bad.is_empty(),
        "scheduler or syntax-boundary violations:\n{}",
        bad.join("\n")
    );
}

/// Ownership & anti-drift invariant:
/// - `src/` contains zero shadow unveiled caches (`unveiled_cache`), selective veil-stamping patches
///   (`collect_veil_stamp_pieces`, `needs_veil_stamp`), or line-tail byte-guessing heuristics
///   (`next_line_has_setext_mark`, `is_inline_span_attr`).
/// - `session/{tree,driver,read}.rs` contain zero ad-hoc linear piece-index decrement walks;
///   cross-piece range predicates must execute via `SumTree` monoid views in `O(log B)`.
#[test]
fn no_shadow_caches_or_linear_piece_walks_in_session() {
    const FORBIDDEN_SHADOW_TERMS: &[&str] = &[
        "unveiled_cache",
        "collect_veil_stamp_pieces",
        "needs_veil_stamp",
        "next_line_has_setext_mark",
        "is_inline_span_attr",
    ];
    const SESSION_WALK_FILES: &[&str] = &[
        "session/tree.rs",
        "session/part.rs",
        "session/driver.rs",
        "session/read.rs",
    ];
    const FORBIDDEN_STEP_LOOPS: &[&str] = &[
        "cur_hp -= 1",
        "cur_tp -= 1",
        "p_walk -= 1",
        "group.start_piece -= 1",
        "while pref > 0",
        "while suff > 0",
        "while s_old > 0",
    ];

    const FORBIDDEN_SIZE_BRANCHES: &[&str] = &[
        "span >= 512",
        "t_hi.saturating_sub(t_lo) <=",
        "> 4096",
        "<= 4096",
        "saturating_add(4096)",
    ];

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = vec![];

    for (file, _) in sources() {
        let raw_src = fs::read_to_string(root.join(&file)).expect("src file");
        let clean = non_test_code(&raw_src);
        for (idx, line) in clean.lines().enumerate() {
            let line_num = idx + 1;
            let code_part = line.split("//").next().unwrap_or("");
            for term in FORBIDDEN_SHADOW_TERMS {
                if code_part.contains(term) {
                    bad.push(format!(
                        "{file}:{line_num}: forbidden shadow/heuristic `{term}`"
                    ));
                }
            }
            for pat in FORBIDDEN_SIZE_BRANCHES {
                if code_part.contains(pat) {
                    bad.push(format!(
                        "{file}:{line_num}: forbidden size/cardinality branch `{pat}`"
                    ));
                }
            }
        }
    }

    fn has_small_len_threshold(line_code: &str) -> Option<&str> {
        let mut rest = line_code;
        while let Some(pos) = rest.find(".len()") {
            let after_len = &rest[pos + ".len()".len()..];
            let rest_trim = after_len.trim_start();
            for op in ["<=", ">=", "==", "!=", "<", ">"] {
                if let Some(after_op) = rest_trim.strip_prefix(op) {
                    let num_trim = after_op.trim_start();
                    let num_end = num_trim
                        .find(|c: char| !c.is_ascii_digit() && c != '_')
                        .unwrap_or(num_trim.len());
                    if num_end > 0 {
                        let clean_num: String =
                            num_trim[..num_end].chars().filter(|&c| c != '_').collect();
                        if let Ok(val) = clean_num.parse::<usize>() {
                            if val >= 2 {
                                let span_len = (num_trim.as_ptr() as usize + num_end)
                                    .saturating_sub(rest[pos..].as_ptr() as usize);
                                return Some(&rest[pos..pos + span_len]);
                            }
                        }
                    }
                    break;
                }
            }
            rest = after_len;
        }
        None
    }

    for &file in SESSION_WALK_FILES {
        let raw_src = fs::read_to_string(root.join(file)).expect("session file");
        let clean = non_test_code(&raw_src);
        for (idx, line) in clean.lines().enumerate() {
            let line_num = idx + 1;
            let code_part = line.split("//").next().unwrap_or("");
            for pat in FORBIDDEN_STEP_LOOPS {
                if code_part.contains(pat) {
                    bad.push(format!(
                        "{file}:{line_num}: forbidden linear piece walk `{pat}`"
                    ));
                }
            }
            if let Some(expr) = has_small_len_threshold(code_part) {
                bad.push(format!(
                    "{file}:{line_num}: forbidden cardinality threshold `{expr}`"
                ));
            }
        }
    }

    assert!(
        bad.is_empty(),
        "anti-drift ownership or complexity violations:\n{}",
        bad.join("\n")
    );
}

/// Anti-shadow IR boundary gate:
/// Neither `session/driver.rs` (`L4`) nor `session/read.rs` (`L5`) may touch raw tape records,
/// tape flags, or `.tape` / `block_tape` fields directly; all tape lowering routes through
/// `kernel/walk.rs` and `session/part.rs`.
#[test]
fn driver_and_read_hold_no_shadow_tape_access() {
    const SCOPE_FILES: &[&str] = &["session/driver.rs", "session/read.rs"];
    const FORBIDDEN_TAPE_WORDS: &[&str] = &[
        "TapeRec",
        "TapeAux",
        "RecTag",
        "EXIT_FOLDED",
        "EXIT_BEFORE_PIECE",
        "SPLIT_CONT_LEAF",
        "LONE_DELIM_LEAF",
        "LINE_TAIL_SPACE_LEAF",
        "block_tape",
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();

    for &file in SCOPE_FILES {
        let raw_src = fs::read_to_string(root.join(file)).expect("session file");
        let clean = code(non_test_code(&raw_src));
        for (line_num, word) in words(&clean) {
            if FORBIDDEN_TAPE_WORDS.contains(&word.as_str()) {
                bad.push(format!("{file}:{line_num}: direct tape token `{word}`"));
            }
        }
        for (idx, line) in clean.lines().enumerate() {
            let mut rest = line;
            while let Some(pos) = rest.find(".tape") {
                let after = &rest[pos + 5..];
                let word_end = after
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
                if word_end {
                    bad.push(format!("{file}:{}: direct `.tape` field access", idx + 1));
                }
                rest = after;
            }
        }
    }

    assert!(
        bad.is_empty(),
        "shadow tape access in session/driver.rs or session/read.rs:\n{}",
        bad.join("\n")
    );
}

fn parse_struct_pub_fields(clean_probe: &str, struct_name: &str) -> Vec<String> {
    let header = format!("pub struct {struct_name}");
    let start = clean_probe
        .find(&header)
        .unwrap_or_else(|| panic!("missing {header} in kernel/probe.rs"));
    let after_header = &clean_probe[start + header.len()..];
    let brace_open = after_header.find('{').expect("opening brace");
    let body_from = &after_header[brace_open + 1..];
    let mut depth = 1usize;
    let mut end_idx = body_from.len();
    for (idx, ch) in body_from.char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                end_idx = idx;
                break;
            }
        }
    }
    let body = &body_from[..end_idx];
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("pub ") {
            if let Some(colon) = rest.find(':') {
                let name = rest[..colon].trim();
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

fn contains_struct_field_access(clean_code: &str, field: &str) -> Option<usize> {
    for (idx, line) in clean_code.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            if bytes[pos] == b'.' && (pos == 0 || bytes[pos - 1] != b'.') {
                let mut cur = pos + 1;
                while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
                    cur += 1;
                }
                if line[cur..].starts_with(field) {
                    let after_field = cur + field.len();
                    let word_end = after_field >= bytes.len()
                        || (!bytes[after_field].is_ascii_alphanumeric()
                            && bytes[after_field] != b'_');
                    if word_end {
                        let mut next_ns = after_field;
                        while next_ns < bytes.len() && bytes[next_ns].is_ascii_whitespace() {
                            next_ns += 1;
                        }
                        // Method calls have `(` directly after `.method`; hook field reads/fn-ptr calls do not.
                        if next_ns >= bytes.len() || bytes[next_ns] != b'(' {
                            return Some(idx + 1);
                        }
                    }
                }
            }
            pos += 1;
        }
    }
    None
}

/// Dynamic `*Hooks` capability ownership gate:
/// Parses every `pub` field of `BlockHooks`, `InlineHooks`, and `SemanticHooks` directly from
/// `src/kernel/probe.rs` and verifies:
/// 1. Every hook field is registered in the explicit layer-ownership table below (new hooks fail
///    unless explicitly assigned an architectural consumer).
/// 2. Non-`element/` consumers across `src/` are strictly bounded to that hook's designated layer
///    owners (preventing parallel shadow lowering or scheduler pipelines from ever re-appearing).
#[test]
fn hook_consumers_are_bounded() {
    const BLOCK_HOOK_OWNERS: &[(&str, &[&str])] = &[
        (
            "open",
            &[
                "kernel/inline.rs",
                "kernel/probe.rs",
                "kernel/run.rs",
                "session/read.rs",
                "util/properties/reader.rs",
            ],
        ),
        ("cont", &["kernel/probe.rs", "kernel/run.rs"]),
        ("step_slice", &["kernel/run.rs"]),
        ("slice_holds", &["session/driver.rs"]),
        ("find_tail_start", &["kernel/table.rs"]),
        ("folds_prior_prose_at", &["kernel/table.rs"]),
        ("veto_cut_at", &["kernel/probe.rs", "kernel/table.rs"]),
        ("cont_prefix_bytes", &["kernel/table.rs"]),
        ("tail_end_bytes", &["kernel/table.rs"]),
        (
            "peer_kind",
            &[
                "kernel/run.rs",
                "kernel/walk.rs",
                "session/driver.rs",
                "session/part.rs",
                "session/tree.rs",
            ],
        ),
        ("accepts_block_attrs", &["session/part.rs"]),
        ("wrap_shell", &["session/part.rs"]),
        ("shell_of", &["session/part.rs"]),
        ("piece_literal", &["session/part.rs"]),
        ("table_columns", &["session/part.rs"]),
        ("table_delim_bounds", &["session/driver.rs"]),
        ("same_table_columns", &["session/driver.rs"]),
        ("can_interrupt_prose", &["session/profile.rs"]),
        ("is_prose_fallback", &["kernel/table.rs"]),
        ("is_blank_line", &["kernel/table.rs"]),
        ("preempts_container", &["kernel/probe.rs"]),
        (
            "excludes_tail_blanks",
            &[
                "kernel/probe.rs",
                "kernel/walk.rs",
                "session/part.rs",
                "session/tree.rs",
            ],
        ),
        ("retains_tail_blanks", &["kernel/run.rs", "session/tree.rs"]),
        ("absorbs_tail_blank", &["kernel/walk.rs", "session/tree.rs"]),
        ("peels_inline_tail", &["kernel/table.rs"]),
        (
            "host_delim",
            &[
                "kernel/inline.rs",
                "kernel/probe.rs",
                "kernel/run.rs",
                "kernel/walk.rs",
                "session/driver.rs",
                "session/part.rs",
                "session/profile.rs",
                "session/tree.rs",
            ],
        ),
        ("peel_prose_tail", &["kernel/run.rs", "kernel/table.rs"]),
    ];

    const INLINE_HOOK_OWNERS: &[(&str, &[&str])] = &[
        ("scan", &["kernel/inline.rs"]),
        ("pair", &["kernel/inline.rs", "text.rs"]),
        ("depends_on_bra_ctx_bytes", &["kernel/table.rs"]),
        ("is_word_break", &["kernel/inline.rs"]),
        ("is_escape_prefix", &["kernel/inline.rs", "kernel/table.rs"]),
        ("is_cross_seam_post_text", &["kernel/table.rs"]),
        ("forms_link", &["kernel/inline.rs"]),
        ("is_section_key", &["kernel/inline.rs"]),
        (
            "splits_section_scope",
            &["kernel/inline.rs", "kernel/table.rs", "kernel/walk.rs"],
        ),
        (
            "attaches_inline_attrs",
            &["kernel/inline.rs", "kernel/walk.rs"],
        ),
        ("absorbs_tail_attrs", &["kernel/walk.rs"]),
        (
            "is_tail_space_break",
            &["kernel/inline.rs", "kernel/table.rs"],
        ),
        ("unpaired_prefix_len", &["kernel/inline.rs"]),
        (
            "post_text_mode",
            &["kernel/inline.rs", "kernel/table.rs", "kernel/walk.rs"],
        ),
        (
            "decode_for_post_text",
            &["kernel/inline.rs", "kernel/table.rs"],
        ),
        ("scan_post_text", &["kernel/inline.rs"]),
        (
            "peel_line_tail",
            &["kernel/inline.rs", "kernel/probe.rs", "kernel/run.rs"],
        ),
        ("find_tail_start", &["kernel/table.rs"]),
        ("veto_cut_at", &["kernel/probe.rs", "kernel/table.rs"]),
        ("allow_sub_cut", &["kernel/table.rs"]),
        ("fallback_cut_at", &["kernel/table.rs"]),
        ("tail_end_bytes", &["kernel/table.rs"]),
        ("section_split_bytes", &["kernel/table.rs"]),
        ("piece_filter_bytes", &["kernel/table.rs"]),
        ("splits_scope_on_semi", &["kernel/inline.rs"]),
        ("fuses_prior_atom", &["kernel/inline.rs"]),
        ("settle_brackets", &["kernel/inline.rs"]),
        ("ref_def_of_state", &["kernel/inline.rs"]),
        ("unresolved_ref", &["kernel/table.rs"]),
        (
            "custom_fn",
            &["kernel/inline.rs", "kernel/table.rs", "session/profile.rs"],
        ),
    ];

    const SEMANTIC_HOOK_OWNERS: &[(&str, &[&str])] = &[
        (
            "role",
            &[
                "kernel/seam.rs",
                "kernel/walk.rs",
                "session/part.rs",
                "session/read.rs",
                "session/tree.rs",
                "wire.rs",
            ],
        ),
        ("lower", &["kernel/walk.rs", "session/part.rs"]),
        ("lower_block", &["kernel/walk.rs"]),
        ("lower_inline", &["kernel/walk.rs"]),
        ("extend_folded", &["kernel/walk.rs"]),
        ("group_blocks", &["kernel/walk.rs"]),
        ("coalesce_inline", &["kernel/walk.rs"]),
        ("slots", &["session/index.rs"]),
        ("spell", &[]),
        ("command", &[]),
    ];

    let all_sources = sources();
    let (_, probe_clean) = all_sources
        .iter()
        .find(|(name, _)| name == "kernel/probe.rs")
        .expect("kernel/probe.rs");
    let probe_non_test = non_test_code(probe_clean);

    let non_elem_sources: Vec<(&str, &str)> = all_sources
        .iter()
        .filter(|(name, _)| !name.starts_with("element/"))
        .map(|(name, clean)| (name.as_str(), non_test_code(clean)))
        .collect();

    let mut bad = Vec::new();
    for (struct_name, table) in [
        ("BlockHooks", BLOCK_HOOK_OWNERS),
        ("InlineHooks", INLINE_HOOK_OWNERS),
        ("SemanticHooks", SEMANTIC_HOOK_OWNERS),
    ] {
        let actual_fields = parse_struct_pub_fields(probe_non_test, struct_name);
        assert!(
            !actual_fields.is_empty(),
            "failed to parse fields of {struct_name}"
        );
        for field in &actual_fields {
            if !table.iter().any(|(f, _)| f == field) {
                bad.push(format!(
                    "{struct_name}::{field} is missing from hook_consumers_are_bounded ownership table"
                ));
            }
        }
        for &(field, allowed) in table {
            if !actual_fields.iter().any(|f| f == field) {
                bad.push(format!(
                    "{struct_name}::{field} in ownership table no longer exists in kernel/probe.rs"
                ));
                continue;
            }
            for &(file, clean_src) in &non_elem_sources {
                if !allowed.contains(&file) {
                    if let Some(line_num) = contains_struct_field_access(clean_src, field) {
                        bad.push(format!(
                            "{file}:{line_num}: unauthorized consumer of {struct_name}::{field} (allowed: {allowed:?})"
                        ));
                    }
                }
            }
        }
    }

    assert!(
        bad.is_empty(),
        "hook capability ownership violations:\n{}",
        bad.join("\n")
    );
}

/// Flat 1-tier algebraic `SumTree` gate:
/// Forbids nested 2-tier folded piece subtrees, prototype veil/slice wrappers, and secondary
/// bounds channels across all of `src/`.
#[test]
fn flat_one_tier_tree_structure() {
    const BANNED_TREE_WORDS: &[&str] = &[
        "FoldedVeil",
        "FoldedVeilSubtree",
        "folded_seam_tree",
        "SliceAhead",
        "SeamPiece",
        "sub_bounds",
        "UnfoldPiece",
        "InlineFoldShiftCtx",
    ];
    let mut bad = Vec::new();
    for (file, clean_src) in sources() {
        for (line_num, word) in words(&clean_src) {
            if BANNED_TREE_WORDS.contains(&word.as_str()) {
                bad.push(format!(
                    "{file}:{line_num}: forbidden 2-tier or prototype tree item `{word}`"
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "2-tier or prototype tree artifacts in src/:\n{}",
        bad.join("\n")
    );
}

/// Single-pipeline & single-channel gate:
/// - Forbids parallel Stage 2/3 prototype inline/block/lowering pipelines and post-hoc boundary
///   repair channels across all of `src/`.
/// - Enforces that `.raw_cursor(` in `kernel/` and `session/` is called exclusively from the
///   single `seam_cur!` macro site in `kernel/seam.rs`.
#[test]
fn no_parallel_pipelines_or_shadow_channels() {
    const BANNED_PIPELINE_WORDS: &[&str] = &[
        "fallback_literal",
        "WalkToken",
        "WalkOutput",
        "parse_with_kernel",
        "parse_pieces_with_kernel",
        "OneSlotAccess",
        "MidTapeOp",
        "MidHost",
        "HeldProse",
        "SettledProse",
        "KernelPieceOut",
        "KernelSkeletonOut",
        "PieceScanOut",
        "run_inline_host",
        "run_inline_host_with_sub_hosts",
        "seal_partitioned",
        "text_spans",
    ];
    let mut bad = Vec::new();
    let mut raw_cursor_hits = 0usize;

    for (file, clean_src) in sources() {
        for (line_num, word) in words(&clean_src) {
            if BANNED_PIPELINE_WORDS.contains(&word.as_str()) {
                bad.push(format!(
                    "{file}:{line_num}: forbidden parallel pipeline or shadow channel `{word}`"
                ));
            }
        }
        if file.starts_with("kernel/") || file.starts_with("session/") {
            let non_test = non_test_code(&clean_src);
            for (idx, line) in non_test.lines().enumerate() {
                if line.contains(".raw_cursor(") {
                    if file == "kernel/seam.rs" {
                        raw_cursor_hits += 1;
                    } else {
                        bad.push(format!(
                            "{file}:{}: `.raw_cursor(` bypass outside `seam_cur!` in kernel/seam.rs",
                            idx + 1
                        ));
                    }
                }
            }
        }
    }
    if raw_cursor_hits > 1 {
        bad.push(format!(
            "kernel/seam.rs: expected at most 1 `.raw_cursor(` call inside `seam_cur!`, found {raw_cursor_hits}"
        ));
    }
    assert!(
        bad.is_empty(),
        "parallel pipelines or shadow cursor channels in src/:\n{}",
        bad.join("\n")
    );
}

fn extract_fn_block<'a>(clean_src: &'a str, fn_header: &str) -> &'a str {
    let start = clean_src
        .find(fn_header)
        .unwrap_or_else(|| panic!("missing `{fn_header}`"));
    let after = &clean_src[start..];
    let open_at = after.find('{').expect("function opening brace");
    let tail = &after[open_at + 1..];
    let mut depth = 1usize;
    let mut end_at = tail.len();
    for (idx, ch) in tail.char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                end_at = idx;
                break;
            }
        }
    }
    &tail[..end_at]
}

fn find_span_loop_piece_calls(file: &str, clean_src: &str, bad: &mut Vec<String>) {
    let lines: Vec<&str> = clean_src.lines().collect();
    let total = lines.len();
    let mut line_idx = 0usize;
    while line_idx < total {
        let trimmed = lines[line_idx].trim_start();
        let is_span_for = trimmed.starts_with("for ")
            && trimmed.contains(" in ")
            && trimmed.contains("..")
            && !trimmed.contains(".drain(..)")
            && !trimmed.contains("[..");
        if is_span_for {
            let mut depth = 0isize;
            let mut saw_open = false;
            let mut scan_idx = line_idx;
            while scan_idx < total {
                let cur_line = lines[scan_idx];
                if saw_open
                    && (cur_line.contains(".piece_item(") || cur_line.contains(".tree.item("))
                {
                    bad.push(format!(
                        "{file}:{}: linear span loop calls `.piece_item(` or `.tree.item(` at line {}",
                        line_idx + 1,
                        scan_idx + 1
                    ));
                    break;
                }
                for ch in cur_line.chars() {
                    if ch == '{' {
                        depth += 1;
                        saw_open = true;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if saw_open && depth <= 0 {
                    break;
                }
                scan_idx += 1;
            }
        }
        line_idx += 1;
    }
}

/// Uncapped `O(log B)` / `O(N)` gate:
/// - `SeamTreeCtx::holes_in_window` in `kernel/seam.rs` and `PhaseTable::next_line_folds_prose`
///   in `kernel/table.rs` contain zero hardcoded byte/piece horizon caps.
/// - `element/*.rs` and `kernel/*.rs` contain zero fixed candidate-attempt counters (`attempts`),
///   and `find_tail_*` hooks contain zero magic byte-horizon caps (`257`, `8192`, etc.) while
///   sharing single-source locators with their corresponding `peel_*` hooks.
/// - `session/{tree,part,driver,read}.rs` contain zero linear span-loops calling `.piece_item(` or `.tree.item(`.
#[test]
fn no_horizon_caps_or_piece_step_loops() {
    const BANNED_WINDOW_CAPS: &[&str] = &[
        "8192",
        "8_192",
        "+ 8",
        "saturating_add(8)",
        "+ 64",
        "saturating_add(64)",
        "257",
    ];
    const SESSION_TREE_USERS: &[&str] = &[
        "session/tree.rs",
        "session/part.rs",
        "session/driver.rs",
        "session/read.rs",
    ];
    let all_src = sources();
    let mut bad = Vec::new();

    let (_, seam_clean) = all_src
        .iter()
        .find(|(name, _)| name == "kernel/seam.rs")
        .expect("kernel/seam.rs");
    let win_fn = extract_fn_block(non_test_code(seam_clean), "fn holes_in_window(");
    for cap in BANNED_WINDOW_CAPS {
        if win_fn.contains(cap) {
            bad.push(format!(
                "kernel/seam.rs: `holes_in_window` contains hardcoded horizon cap `{cap}`"
            ));
        }
    }

    let (_, table_clean) = all_src
        .iter()
        .find(|(name, _)| name == "kernel/table.rs")
        .expect("kernel/table.rs");
    let prose_fn = extract_fn_block(non_test_code(table_clean), "fn next_line_folds_prose(");
    for cap in BANNED_WINDOW_CAPS {
        if prose_fn.contains(cap) {
            bad.push(format!(
                "kernel/table.rs: `next_line_folds_prose` contains hardcoded horizon cap `{cap}`"
            ));
        }
    }

    for (file, clean_src) in &all_src {
        if file.starts_with("element/") || file.starts_with("kernel/") {
            let non_test = non_test_code(clean_src);
            for (line_num, word) in words(non_test) {
                if word == "attempts" {
                    bad.push(format!(
                        "{file}:{line_num}: fixed candidate retry counter `attempts` is forbidden"
                    ));
                }
            }
        }
        if file.starts_with("element/") {
            let non_test = non_test_code(clean_src);
            let mut rest = non_test;
            while let Some(pos) = rest.find("fn find_tail_") {
                let after = &rest[pos..];
                let end_name = after.find('(').unwrap_or(after.len());
                let full_header = &after[..=end_name.min(after.len() - 1)];
                let tail_fn = extract_fn_block(after, full_header);
                for cap in BANNED_WINDOW_CAPS {
                    if tail_fn.contains(cap) {
                        bad.push(format!(
                            "{file}: `{full_header}` contains hardcoded horizon cap `{cap}`"
                        ));
                    }
                }
                if tail_fn.contains("saturating_sub(") {
                    bad.push(format!(
                        "{file}: `{full_header}` contains `saturating_sub(` horizon cap"
                    ));
                }
                rest = &after[end_name..];
            }
        }
    }

    let (_, attr_clean) = all_src
        .iter()
        .find(|(name, _)| name == "element/attributes.rs")
        .expect("element/attributes.rs");
    let attr_non_test = non_test_code(attr_clean);
    let find_attr_fn = extract_fn_block(attr_non_test, "fn find_tail_attr_open(");
    let peel_attr_fn = extract_fn_block(attr_non_test, "fn peel_line_tail_attributes(");
    if !find_attr_fn.contains("locate_tail_attributes(")
        || !peel_attr_fn.contains("locate_tail_attributes(")
    {
        bad.push(
            "element/attributes.rs: `find_tail_attr_open` and `peel_line_tail_attributes` must share `locate_tail_attributes`".to_string(),
        );
    }

    let (_, bid_clean) = all_src
        .iter()
        .find(|(name, _)| name == "element/block_id.rs")
        .expect("element/block_id.rs");
    let bid_non_test = non_test_code(bid_clean);
    let find_bid_fn = extract_fn_block(bid_non_test, "fn find_tail_block_id_open(");
    let scan_bid_fn = extract_fn_block(bid_non_test, "fn scan_block_id_token(");
    let peel_bid_fn = extract_fn_block(bid_non_test, "fn peel_prose_tail(");
    if !find_bid_fn.contains("locate_tail_block_id(")
        || !scan_bid_fn.contains("locate_tail_block_id(")
        || !peel_bid_fn.contains("locate_tail_block_id(")
    {
        bad.push(
            "element/block_id.rs: `find_tail_block_id_open`, `scan_block_id_token`, and `peel_prose_tail` must share `locate_tail_block_id`".to_string(),
        );
    }

    let (_, atx_clean) = all_src
        .iter()
        .find(|(name, _)| name == "element/heading_atx.rs")
        .expect("element/heading_atx.rs");
    let atx_non_test = non_test_code(atx_clean);
    let find_atx_fn = extract_fn_block(atx_non_test, "fn find_tail_close_start(");
    let open_atx_fn = extract_fn_block(atx_non_test, "fn open(");
    let step_atx_fn = extract_fn_block(atx_non_test, "fn step_slice(");
    if !find_atx_fn.contains("locate_close_hashes(")
        || !open_atx_fn.contains("locate_close_hashes(")
        || !step_atx_fn.contains("locate_close_hashes(")
    {
        bad.push(
            "element/heading_atx.rs: `find_tail_close_start`, `open`, and `step_slice` must share `locate_close_hashes`".to_string(),
        );
    }

    let (_, parts_clean) = all_src
        .iter()
        .find(|(name, _)| name == "util/parts.rs")
        .expect("util/parts.rs");
    let parts_non_test = non_test_code(parts_clean);
    let run_attr_fn = extract_fn_block(parts_non_test, "fn run_attributes_cur<");
    let total_unq_hits = parts_non_test.matches("is_attr_unquoted_byte").count();
    let inner_unq_hits = run_attr_fn.matches("is_attr_unquoted_byte").count();
    if total_unq_hits != inner_unq_hits + 1 {
        bad.push(format!(
            "util/parts.rs: `is_attr_unquoted_byte` used outside single-source `run_attributes_cur` ({total_unq_hits} vs {})",
            inner_unq_hits + 1
        ));
    }

    let (_, text_clean) = all_src
        .iter()
        .find(|(name, _)| name == "text.rs")
        .expect("text.rs");
    for (line_num, word) in words(non_test_code(text_clean)) {
        if word.contains("attr") {
            bad.push(format!(
                "text.rs:{line_num}: construct-specific identifier `{word}` in L0 text layer"
            ));
        }
    }

    let (_, bra_clean) = all_src
        .iter()
        .find(|(name, _)| name == "element/bracket.rs")
        .expect("element/bracket.rs");
    let bra_non_test = non_test_code(bra_clean);
    let peel_alt_fn = extract_fn_block(bra_non_test, "fn peel_embed_alt_dimensions(");
    if peel_alt_fn.contains("prev_pos_before(inner.start, from)")
        || !peel_alt_fn.contains("prev_char_pos_before(inner.start, from)")
    {
        bad.push(
            "element/bracket.rs: `peel_embed_alt_dimensions` must step by UTF-8 scalar via `prev_char_pos_before`".to_string(),
        );
    }

    let (_, inline_clean) = all_src
        .iter()
        .find(|(name, _)| name == "kernel/inline.rs")
        .expect("kernel/inline.rs");
    let lone_new_blk = extract_fn_block(inline_clean, "impl LoneSpanAccess {");
    let lone_access_blk =
        extract_fn_block(inline_clean, "impl HostPieceAccess for LoneSpanAccess {");
    if lone_new_blk.contains("EmailStats::default()")
        || lone_access_blk.contains("EmailStats::default()")
        || !lone_new_blk.contains("slot_space_and_email_with_mask(")
    {
        bad.push(
            "kernel/inline.rs: `LoneSpanAccess` must compute real `PieceSeam::slot_space_and_email_with_mask` rather than stubbing `EmailStats::default()`".to_string(),
        );
    }
    if inline_clean.contains("plan.init_unveiled") {
        bad.push(
            "kernel/inline.rs: `VeilFoldPlan` protection and emission must not branch on `plan.init_unveiled` mode flag".to_string(),
        );
    }
    if inline_clean.contains("unwrap_or(RuleId(0))")
        || inline_clean.contains("veiled_mid_rule")
        || inline_clean.contains("unmatched_exits")
        || !inline_clean.contains("first_lex.lead_veil_opaque.as_slice()")
    {
        bad.push(
            "kernel/inline.rs: `entry_opaque_for_piece` must read exact `lead_veil_opaque` rather than `RuleId(0)` or `unmatched_exits` heuristics".to_string(),
        );
    }

    let (_, attr_clean) = all_src
        .iter()
        .find(|(name, _)| name == "element/attributes.rs")
        .expect("element/attributes.rs");
    let attr_lower_fn = extract_fn_block(non_test_code(attr_clean), "fn lower_inline(");
    if attr_lower_fn.contains("slice_in(")
        || !attr_lower_fn.contains("scan_attributes_slice_cur(")
        || !attr_lower_fn.contains("last_attr_anchor_span(")
    {
        bad.push(
            "element/attributes.rs: `lower_inline` must parse windowed attributes via `scan_attributes_slice_cur` and `last_attr_anchor_span`, never raw `slice_in` strings".to_string(),
        );
    }

    for &file in SESSION_TREE_USERS {
        let (_, clean_src) = all_src
            .iter()
            .find(|(name, _)| name == file)
            .unwrap_or_else(|| panic!("expected {file}"));
        find_span_loop_piece_calls(file, non_test_code(clean_src), &mut bad);
    }

    assert!(
        bad.is_empty(),
        "horizon caps or linear piece-index loops:\n{}",
        bad.join("\n")
    );
}
