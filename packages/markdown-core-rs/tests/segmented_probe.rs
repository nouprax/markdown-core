//! Temporary probe: the segmented parse against the fixtures.
use std::{fs, path::Path};

#[test]
fn probe() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/fixtures");
    let mut names: Vec<_> = fs::read_dir(&directory).unwrap().filter_map(|e| { let n = e.ok()?.file_name().into_string().ok()?; n.ends_with(".txt").then_some(n) }).collect();
    names.sort();
    let mut total = 0; let mut bad = 0; let mut segs = 0; let mut shown = 0;
    let fence = "````````````````````````````````";
    for name in &names {
        let text = fs::read_to_string(directory.join(name)).unwrap();
        let mut state = 0; let mut md = String::new();
        for raw in text.split('\n') {
            let line = raw.trim_end_matches(['\r', ' ', '\t']);
            if line.len() >= 40 && line.starts_with(fence) && line[32..].starts_with(" example") { state = 1; md.clear(); }
            else if line == fence && state != 0 {
                let source = md.strip_suffix("\u{2403}\n").unwrap_or(&md).replace('\u{2192}', "\t").replace('\u{2400}', "\0").replace('\u{240D}', "\r");
                total += 1;
                let legacy = markdown_core::dump::dump(&markdown_core::parse(&source), &source);
                let (doc, spans) = markdown_core::session::parse_segmented(&source);
                let new = markdown_core::dump::dump(&doc, &source); segs += spans.len();
                if legacy != new { bad += 1; if shown < 12 { shown += 1; println!("=== {name}\n{source:?}\nsegments {spans:?}\n--- legacy\n{legacy}--- new\n{new}"); } }
                state = 0;
            } else if state == 1 && line == "." { state = 2; }
            else if state == 1 { md.push_str(raw); md.push('\n'); }
        }
    }
    println!("{bad}/{total} differ, {segs} segments"); 
    assert_eq!(bad, 0);
}
