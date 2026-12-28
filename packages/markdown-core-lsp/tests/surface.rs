//! S1: the server names only the public interface of the parser
//! (`docs/architecture/language-server.md` §1).

use std::fs;
use std::path::Path;

/// Items of `markdown_core::session` the server may name.
const SESSION: &[&str] = &[
    "Session",
    "Snapshot",
    "Edit",
    "CommittedEdit",
    "EditDiff",
    "TileDelta",
    "ContainerDelta",
    "ShellField",
    "ShellFields",
    "Cause",
    "Causes",
    "OwnerId",
    "Revision",
    "Unit",
    "SessionError",
    "SourceText",
    "TextChunks",
    "Token",
    "Class",
    "Mark",
    "MarkRole",
    "MarkState",
    "Partner",
    "TokenOwner",
    "TileNodes",
    "LeafPiece",
    "NodeHead",
    "ContainerOpener",
    "ResolvedRef",
    "UnresolvedReference",
    "normalize_label",
    "DialectProfile",
    "ProfileChoice",
    "Base",
    "Feature",
    "FeatureSet",
    "ProfileError",
];

/// Public methods that are for the parser's own verification, or that
/// read the whole document: the server calls none of them.
const REFUSED_CALLS: &[&str] = &[
    "piece_count",
    "piece_bounds_at",
    "shared_text_leaves",
    "shared_tile_addr",
    "shared_tile_inline_addr",
    "shared_block_addr",
    "shared_inline_addr",
    "shared_index_addrs",
    "shared_index_leaves",
    "host_pieces_at",
    "open_with_switches",
    "set_fault_switches",
    "materialize_ast",
    "block_owners",
];

/// Every `markdown_core::` path of `code`, with `use` groups flattened.
fn paths(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find("markdown_core::") {
        let tail = &rest[at + "markdown_core::".len()..];
        let end = tail
            .find(|c: char| {
                !(c.is_alphanumeric()
                    || c == '_'
                    || c == ':'
                    || c == '{'
                    || c == '}'
                    || c == ','
                    || c.is_whitespace())
            })
            .unwrap_or(tail.len());
        flatten("", tail[..end].trim(), &mut out);
        rest = &tail[end..];
    }
    out
}

/// The paths of a `use` tree such as `a::{b, c::{d}}`, each after `prefix`.
fn flatten(prefix: &str, tree: &str, out: &mut Vec<String>) {
    let tree = tree.trim().trim_end_matches(',').trim();
    if tree.is_empty() {
        return;
    }
    match tree.find('{') {
        None => out.push(format!(
            "{prefix}{}",
            tree.split_whitespace().next().unwrap_or("")
        )),
        Some(open) => {
            let head = &tree[..open];
            let close = tree.rfind('}').expect("a closed group");
            let inner = &tree[open + 1..close];
            let mut depth = 0;
            let mut start = 0;
            for (index, c) in inner.char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    ',' if depth == 0 => {
                        flatten(&format!("{prefix}{head}"), &inner[start..index], out);
                        start = index + 1;
                    }
                    _ => {}
                }
            }
            flatten(&format!("{prefix}{head}"), &inner[start..], out);
        }
    }
}

fn allowed(path: &str) -> bool {
    let mut parts = path.split("::");
    match (parts.next(), parts.next()) {
        (Some("ast"), Some(_)) => true,
        (Some("session"), Some(item)) => SESSION.contains(&item),
        _ => false,
    }
}

#[test]
fn the_server_names_only_the_public_interface() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut seen = 0;
    for entry in fs::read_dir(&directory).expect("src") {
        let path = entry.expect("an entry").path();
        let code = fs::read_to_string(&path).expect("a source file");
        for found in paths(&code) {
            seen += 1;
            assert!(
                allowed(&found),
                "{}: markdown_core::{found} is not in the allow list",
                path.display()
            );
        }
        for call in REFUSED_CALLS {
            assert!(
                !code.contains(&format!(".{call}(")),
                "{}: calls {call}, which the server must not",
                path.display()
            );
        }
    }
    assert!(seen > 10, "the scan found the server's imports");
}

#[test]
fn the_scan_refuses_internal_paths() {
    let code = "use markdown_core::session::{driver::DriverState, Snapshot};\nlet x = markdown_core::oracle::baseline_parse(s);";
    let found = paths(code);
    assert_eq!(
        found,
        [
            "session::driver::DriverState",
            "session::Snapshot",
            "oracle::baseline_parse"
        ]
    );
    assert!(!allowed(&found[0]) && allowed(&found[1]) && !allowed(&found[2]));
}
