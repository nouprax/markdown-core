//! The inputs of the shared correctness fixtures (`specs/fixtures/*.txt`),
//! for unit tests of what the public interface does not show.

use std::fs;
use std::path::Path;

const FENCE: &str = "````````````````````````````````";

/// The input of every example of every fixture file, as `tests/fixtures.rs`
/// reads them.
pub fn inputs() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/fixtures");
    let mut names: Vec<_> = fs::read_dir(&root)
        .expect("expected the fixtures")
        .map(|item| item.expect("expected a fixture").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .collect();
    names.sort();
    let mut list = vec![];
    for name in names {
        let text = fs::read_to_string(&name).expect("expected text");
        let mut input: Option<String> = None;
        let mut open = false;
        for raw in text.split('\n') {
            let line = raw.trim_end_matches(['\r', ' ', '\t']);
            if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
                input = Some(String::new());
                open = true;
            } else if line == "." && open {
                open = false;
            } else if line == FENCE {
                if let Some(input) = input.take() {
                    list.push(
                        input
                            .strip_suffix("\u{2403}\n")
                            .unwrap_or(&input)
                            .replace('\u{2192}', "\t")
                            .replace('\u{2400}', "\0")
                            .replace('\u{240D}', "\r"),
                    );
                }
            } else if open {
                if let Some(input) = input.as_mut() {
                    input.push_str(raw);
                    input.push('\n');
                }
            }
        }
    }
    list
}
