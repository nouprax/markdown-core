//! Chosen profiles (`docs/architecture/editor-integration.md` §6.4, A8):
//! what a choice of base and features is refused for, in Rust and across
//! the C ABI, and what the dialect reads with one feature off.
//!
//! `RENEW_FEATURE_OFF=1` writes the dumps of
//! `specs/profiles/feature-off.txt` as the parser reads them now.

use markdown_core::ast::{Kind, Node, Note, Referent};
use markdown_core::dump::dump;
use markdown_core::ffi;
use markdown_core::session::{
    Base, DialectProfile, Feature, FeatureSet, ProfileChoice, ProfileError, Session,
};
use std::{env, fs, path::Path};

const FENCE: &str = "````````````````````````````````";

/// What a choice is to come to: its features, or its refusal.
type Outcome = Result<Vec<Feature>, ProfileError>;

/// One row of the table: the codes a host sends, and the outcome.
struct Row {
    base: u8,
    enable: Vec<u16>,
    disable: Vec<u16>,
    outcome: Outcome,
}

/// The outcome of `base` with `enable` added and `disable` removed, from
/// the rule alone: a feature on both lists is contradicted, and a feature
/// left on without one it requires is refused.
fn outcome(base: Base, enable: &[Feature], disable: &[Feature]) -> Outcome {
    if let Some(feature) = Feature::ALL
        .into_iter()
        .find(|one| enable.contains(one) && disable.contains(one))
    {
        return Err(ProfileError::ContradictedFeature(feature));
    }
    let left: Vec<Feature> = Feature::ALL
        .into_iter()
        .filter(|one| (base == Base::Core || enable.contains(one)) && !disable.contains(one))
        .collect();
    for feature in &left {
        for absent in feature.requires() {
            if !left.contains(absent) {
                return Err(ProfileError::AbsentFeature {
                    feature: *feature,
                    absent: *absent,
                });
            }
        }
    }
    Ok(left)
}

fn row(base: Base, enable: &[Feature], disable: &[Feature]) -> Row {
    let codes = |list: &[Feature]| list.iter().map(|one| one.code()).collect();
    Row {
        base: base.code(),
        enable: codes(enable),
        disable: codes(disable),
        outcome: outcome(base, enable, disable),
    }
}

/// The table of A8.3: each feature turned on alone and off alone on each
/// base, each feature on both lists, each feature beside and without the
/// one it requires, and codes that name no feature and no base.
fn table() -> Vec<Row> {
    let mut rows = vec![];
    for base in [Base::Core, Base::CommonMark] {
        rows.push(row(base, &[], &[]));
        for feature in Feature::ALL {
            rows.push(row(base, &[feature], &[]));
            rows.push(row(base, &[], &[feature]));
            rows.push(row(base, &[feature], &[feature]));
            for required in feature.requires() {
                rows.push(row(base, &[feature], &[*required]));
                rows.push(row(base, &[feature, *required], &[]));
                rows.push(row(base, &[], &[feature, *required]));
                rows.push(row(base, &[*required], &[feature]));
            }
        }
    }
    let last = u16::try_from(Feature::ALL.len()).expect("expected a small count");
    for code in [0, last + 1, u16::MAX] {
        for (enable, disable) in [(vec![code], vec![]), (vec![], vec![code])] {
            rows.push(Row {
                base: 0,
                enable,
                disable,
                outcome: Err(ProfileError::UnknownFeature(code)),
            });
        }
    }
    for base in [2, u8::MAX] {
        rows.push(Row {
            base,
            enable: vec![],
            disable: vec![],
            outcome: Err(ProfileError::UnknownBase(base)),
        });
    }
    rows
}

/// The refusal a failure message names, as `wire-format.md` lists it.
fn refusal(sent: &[u8]) -> ProfileError {
    assert_eq!(&sent[..4], b"MCB4");
    assert_eq!(sent[8], 1, "expected a failure");
    assert_eq!(
        u32::from_le_bytes([sent[9], sent[10], sent[11], sent[12]]),
        7
    );
    let first = u16::from_le_bytes([sent[14], sent[15]]);
    let second = u16::from_le_bytes([sent[16], sent[17]]);
    assert_eq!(sent.len(), 18);
    let feature = |code| Feature::from_code(code).expect("expected a feature");
    match sent[13] {
        1 => ProfileError::AbsentFeature {
            feature: feature(first),
            absent: feature(second),
        },
        2 => ProfileError::ContradictedFeature(feature(first)),
        3 => ProfileError::UnknownFeature(first),
        4 => ProfileError::UnknownBase(u8::try_from(first).expect("expected a base code")),
        other => panic!("refusal {other} names none"),
    }
}

/// The message at `sent`, copied, and freed.
fn taken(sent: *mut u8) -> Vec<u8> {
    assert!(!sent.is_null());
    // SAFETY: a message starts with its mark and its size, and is that long.
    let copied = unsafe {
        let size = core::slice::from_raw_parts(sent.add(4), 4);
        let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
        core::slice::from_raw_parts(sent, size).to_vec()
    };
    // SAFETY: the message came from the parser and is freed once.
    unsafe { ffi::markdown_core_wire_free(sent) };
    copied
}

/// A8.3: each row of the table comes to its outcome in Rust, on opening a
/// session across the C ABI, and on switching a session's profile there,
/// with the same refusal and the same feature codes.
#[test]
fn choices_come_to_one_outcome() {
    let source = "a *b*\n";
    let rows = table();
    assert!(rows.len() > 4 * Feature::ALL.len());
    for each in &rows {
        let name = format!(
            "base {} + {:?} - {:?}",
            each.base, each.enable, each.disable
        );
        let chosen = ProfileChoice::from_codes(each.base, &each.enable, &each.disable)
            .and_then(|choice| DialectProfile::from_choice(&choice));
        let read = chosen
            .as_ref()
            .map(|profile| profile.features().iter().collect::<Vec<_>>())
            .map_err(Clone::clone);
        assert_eq!(read, each.outcome, "{name}");

        let mut session = core::ptr::null_mut();
        // SAFETY: each pointer is to that much, and the session is closed below.
        let sent = unsafe {
            ffi::markdown_core_session_open_with_profile(
                source.as_ptr(),
                source.len(),
                0,
                each.base,
                each.enable.as_ptr(),
                each.enable.len(),
                each.disable.as_ptr(),
                each.disable.len(),
                &mut session,
            )
        };
        match &each.outcome {
            Ok(_) => {
                assert!(sent.is_null(), "{name}");
                assert!(!session.is_null(), "{name}");
                // SAFETY: the session is open.
                let held = unsafe { session.as_ref() }.expect("expected a session");
                assert_eq!(
                    held.snapshot().profile().id(),
                    chosen.as_ref().expect("expected a profile").id(),
                    "{name}"
                );
            }
            Err(expected) => {
                assert!(session.is_null(), "{name}");
                assert_eq!(&refusal(&taken(sent)), expected, "{name}");
            }
        }
        // SAFETY: the session is open or null.
        unsafe { ffi::markdown_core_session_close(session) };

        // SAFETY: the source is that long.
        let other = unsafe { ffi::markdown_core_session_open(source.as_ptr(), source.len(), 0) };
        // SAFETY: the session is open, and each pointer is to that much.
        let sent = taken(unsafe {
            ffi::markdown_core_session_set_profile(
                other,
                1,
                each.base,
                each.enable.as_ptr(),
                each.enable.len(),
                each.disable.as_ptr(),
                each.disable.len(),
            )
        });
        match &each.outcome {
            Ok(_) => {
                assert_eq!(sent[8], 2, "{name}");
                // SAFETY: the session is open.
                let held = unsafe { other.as_ref() }.expect("expected a session");
                assert_eq!(
                    held.snapshot().profile().id(),
                    chosen.as_ref().expect("expected a profile").id(),
                    "{name}"
                );
            }
            Err(expected) => assert_eq!(&refusal(&sent), expected, "{name}"),
        }
        // SAFETY: the session is open.
        unsafe { ffi::markdown_core_session_close(other) };
    }
}

/// The base profiles are the predefined ones.
#[test]
fn bases_are_the_predefined_profiles() {
    let of = |base| DialectProfile::from_choice(&ProfileChoice::of(base)).expect("expected a base");
    assert_eq!(of(Base::Core).id(), DialectProfile::core().id());
    assert_eq!(of(Base::CommonMark).id(), DialectProfile::commonmark().id());
    assert!(of(Base::Core).has(Feature::LooseFlanks));
    assert_eq!(FeatureSet::of(Base::CommonMark).iter().count(), 0);
    for (index, feature) in Feature::ALL.into_iter().enumerate() {
        assert_eq!(usize::from(feature.code()), index + 1);
        assert_eq!(Feature::from_code(feature.code()), Some(feature));
    }
}

/// The core profile without `feature`, and without each feature that
/// requires it.
fn without(feature: Feature) -> DialectProfile {
    let mut choice = ProfileChoice::of(Base::Core);
    for one in Feature::ALL {
        if one == feature || one.requires().contains(&feature) {
            choice.disable.insert(one);
        }
    }
    DialectProfile::from_choice(&choice).expect("expected a profile")
}

/// Whether `node` is one that only `feature` makes. A feature that makes
/// no node of its own (`AutolinkLiteral` makes a `Link`, `BlockIdentifiers`
/// an anchor, `LooseFlanks` a pairing) is none here; its section of
/// `feature-off.txt` states what it reads without it.
fn made_of(feature: Feature, node: &Node) -> bool {
    match (feature, &node.kind) {
        (Feature::Tables, Kind::Table { .. } | Kind::TableRow { .. } | Kind::TableCell { .. })
        | (Feature::Strikethrough, Kind::Strikethrough { .. })
        | (Feature::CrossLinks, Kind::CrossLink { .. } | Kind::CrossEmbed { .. })
        | (Feature::Comments, Kind::Comment { .. })
        | (Feature::Marks, Kind::Mark { .. })
        | (Feature::Insertions, Kind::Insertion { .. })
        | (Feature::Superscripts, Kind::Superscript { .. })
        | (Feature::Subscripts, Kind::Subscript { .. })
        | (Feature::Spans, Kind::Span { .. })
        | (Feature::Properties, Kind::Metadata { .. })
        | (Feature::Formulas, Kind::Formula { .. } | Kind::FormulaBlock { .. })
        | (
            Feature::Directives,
            Kind::Directive { .. } | Kind::DirectiveBlock { .. } | Kind::DirectiveLabel { .. },
        )
        | (Feature::DefinitionLists, Kind::DefinitionList { .. } | Kind::Definition { .. })
        | (Feature::Topics, Kind::Topic { .. }) => true,
        // A block quote is a callout of no variant.
        (Feature::Callouts, Kind::Callout { variant, .. }) => variant.is_some(),
        (Feature::TaskList, Kind::ListItem { status, .. }) => status.is_some(),
        (Feature::Footnotes, Kind::Footnote { label, .. }) => label.is_some(),
        (Feature::InlineNotes, Kind::Footnote { label, .. }) => label.is_none(),
        (Feature::Footnotes, Kind::Citation { referent, .. }) => {
            matches!(referent, Referent::Footnote(Note::Label(_)))
        }
        (Feature::InlineNotes, Kind::Citation { referent, .. }) => {
            matches!(referent, Referent::Footnote(Note::Inline(_)))
        }
        (Feature::Citations, Kind::Citation { referent, .. }) => {
            matches!(referent, Referent::Bib { .. })
        }
        (Feature::Attributes, _) => {
            !node.attributes.classes.is_empty() || !node.attributes.records.is_empty()
        }
        _ => false,
    }
}

struct Example {
    line: usize,
    markdown: String,
    expected: String,
}

/// The examples of a fixture file, each with the `## ` section it is in.
fn load(text: &str) -> Vec<(String, Example)> {
    let mut examples = vec![];
    let mut section = String::new();
    let mut state = 0;
    let mut start = 0;
    let mut markdown = String::new();
    let mut expected = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if state == 0 && line.starts_with("## ") {
            section = line[3..].to_string();
        } else if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example")
        {
            state = 1;
            start = index + 1;
        } else if line == FENCE && state != 0 {
            examples.push((
                section.clone(),
                Example {
                    line: start,
                    markdown: markdown.replace('\u{2192}', "\t"),
                    expected: expected.replace('\u{2192}', "\t"),
                },
            ));
            markdown.clear();
            expected.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(raw);
            markdown.push('\n');
        } else if state == 2 {
            expected.push_str(raw);
            expected.push('\n');
        }
    }
    examples
}

fn read(markdown: &str, profile: &DialectProfile) -> Node {
    Session::open(markdown, profile.clone())
        .expect("expected a session")
        .snapshot()
        .materialize_ast()
}

/// A8.2: with one feature off, no fixture reads a node that feature makes.
#[test]
fn a_feature_off_makes_none_of_its_nodes() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/fixtures");
    let mut inputs = vec![];
    for item in fs::read_dir(&directory).expect("expected the fixtures") {
        let path = item.expect("expected a file").path();
        if path.extension().is_some_and(|ext| ext == "txt") {
            let text = fs::read_to_string(&path).expect("expected a fixture file");
            let name = path
                .file_name()
                .expect("expected a name")
                .to_string_lossy()
                .into_owned();
            for (_, example) in load(&text) {
                inputs.push((name.clone(), example));
            }
        }
    }
    assert!(inputs.len() >= 4199, "loaded {}", inputs.len());
    let features: Vec<Feature> = Feature::ALL.into_iter().collect();
    let parts = std::thread::available_parallelism().map_or(4, usize::from);
    let inputs = &inputs;
    let failed: Vec<String> = std::thread::scope(|scope| {
        let list: Vec<_> = features
            .chunks(features.len().div_ceil(parts))
            .map(|part| {
                scope.spawn(move || {
                    let mut failed = vec![];
                    for feature in part {
                        let profile = without(*feature);
                        let mut count = 0;
                        for (name, example) in inputs {
                            let document = read(&example.markdown, &profile);
                            let mut left = vec![&document];
                            let mut made = false;
                            while let Some(node) = left.pop() {
                                made |= made_of(*feature, node);
                                left.extend(node.owned());
                            }
                            if made {
                                count += 1;
                                if count == 1 {
                                    failed.push(format!(
                                        "{name}:{} reads a node of {feature:?} without it: {:?}",
                                        example.line, example.markdown
                                    ));
                                }
                            }
                        }
                        if count > 1 {
                            failed.push(format!("and {} more of {feature:?}", count - 1));
                        }
                    }
                    failed
                })
            })
            .collect();
        list.into_iter()
            .flat_map(|one| one.join().expect("expected a result"))
            .collect()
    });
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A8.2: each feature's section of `specs/profiles/feature-off.txt` reads,
/// with the core profile less that feature, as the section states: as
/// `CommonMark` and the features left.
#[test]
fn feature_off_sections() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/profiles/feature-off.txt");
    let text = fs::read_to_string(&path).expect("expected the sections");
    let examples = load(&text);
    let renew = env::var("RENEW_FEATURE_OFF").is_ok();
    let mut renewed = text.clone();
    let mut failed = vec![];
    for feature in Feature::ALL {
        let name = format!("{feature:?}");
        let profile = without(feature);
        let mut count = 0;
        for (_, example) in examples.iter().filter(|(section, _)| *section == name) {
            count += 1;
            let document = read(&example.markdown, &profile);
            let found = dump(&document, &example.markdown);
            // Each example shows the feature: the core profile reads it
            // otherwise.
            let whole = read(&example.markdown, &DialectProfile::core());
            assert_ne!(
                dump(&whole, &example.markdown),
                found,
                "{name}, line {}: the feature does nothing here",
                example.line
            );
            if found != example.expected {
                if renew {
                    let old = format!("{}.\n{}{FENCE}", example.markdown, example.expected);
                    let new = format!("{}.\n{found}{FENCE}", example.markdown);
                    assert!(renewed.contains(&old), "{name}, line {}", example.line);
                    renewed = renewed.replacen(&old, &new, 1);
                } else {
                    failed.push(format!(
                        "{name}, line {}:\n{found}\nexpected:\n{}",
                        example.line, example.expected
                    ));
                }
            }
        }
        assert!(count > 0, "no section for {name}");
    }
    assert_eq!(
        examples
            .iter()
            .filter(|(section, _)| Feature::ALL
                .into_iter()
                .all(|feature| format!("{feature:?}") != *section))
            .count(),
        0,
        "an example in no feature's section"
    );
    if renew && renewed != text {
        fs::write(&path, renewed).expect("expected to write the sections");
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
