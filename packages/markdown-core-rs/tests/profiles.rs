//! Chosen profiles (`docs/architecture/editor-integration.md` §6.4, A8):
//! what a choice of base and features is refused for, in Rust and across
//! the C ABI, and what the dialect reads with one feature off.
//!
//! `RENEW_PROFILES=1` writes the dumps of `specs/profiles/*.txt` as the
//! parser reads them now.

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
/// an anchor, `LooseFlanks` a pairing) is none here; its file of
/// `specs/profiles` states what it reads without it.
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
}

/// The inputs of a fixture file.
fn load(text: &str) -> Vec<Example> {
    let mut examples = vec![];
    let mut state = 0;
    let mut start = 0;
    let mut markdown = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
            state = 1;
            start = index + 1;
        } else if line == FENCE && state != 0 {
            examples.push(Example {
                line: start,
                markdown: markdown.replace('\u{2192}', "\t"),
            });
            markdown.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(raw);
            markdown.push('\n');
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
            for example in load(&text) {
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

/// One example of a file of `specs/profiles`: the words after `example` on
/// its fence, which choose its profile, and the lines its dump is on.
struct Chosen {
    line: usize,
    words: String,
    markdown: String,
    expected: String,
    from: usize,
    to: usize,
}

/// The examples of a file of `specs/profiles`.
fn load_chosen(text: &str) -> Vec<Chosen> {
    let mut examples = vec![];
    let mut state = 0;
    let mut start = 0;
    let mut from = 0;
    let mut words = String::new();
    let mut markdown = String::new();
    let mut expected = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if state == 0
            && line.len() >= 40
            && line.starts_with(FENCE)
            && line[32..].starts_with(" example")
        {
            state = 1;
            start = index + 1;
            words = line[40..].trim().to_string();
        } else if line == FENCE && state != 0 {
            examples.push(Chosen {
                line: start,
                words: core::mem::take(&mut words),
                markdown: markdown.replace('\u{2192}', "\t"),
                expected: expected.replace('\u{2192}', "\t"),
                from,
                to: index,
            });
            markdown.clear();
            expected.clear();
            state = 0;
        } else if state == 1 && line == "." {
            state = 2;
            from = index + 1;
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

/// The profile that the words of an example choose: a base (`core` or
/// `commonmark`), then each feature turned on (`+Name`) or off (`-Name`).
fn chosen(words: &str) -> Option<DialectProfile> {
    let mut parts = words.split(' ');
    let mut choice = ProfileChoice::of(match parts.next()? {
        "core" => Base::Core,
        "commonmark" => Base::CommonMark,
        _ => return None,
    });
    for part in parts {
        let name = part.get(1..)?;
        let feature = Feature::ALL
            .into_iter()
            .find(|feature| format!("{feature:?}") == name)?;
        match part.as_bytes()[0] {
            b'+' => choice.enable.insert(feature),
            b'-' => choice.disable.insert(feature),
            _ => return None,
        };
    }
    DialectProfile::from_choice(&choice).ok()
}

/// `TaskList` as `task-list`.
fn kebab(name: &str) -> String {
    let mut out = String::new();
    for (index, letter) in name.chars().enumerate() {
        if letter.is_ascii_uppercase() && index > 0 {
            out.push('-');
        }
        out.push(letter.to_ascii_lowercase());
    }
    out
}

/// The words of the four profiles that each input of the file of `feature`
/// is read with: the core profile, and that less the feature and each
/// feature that requires it; `CommonMark` with the feature and each feature
/// it requires, and `CommonMark` alone.
fn readers(feature: Feature) -> [String; 4] {
    let mut less = String::from("core");
    let mut with = String::from("commonmark");
    for one in Feature::ALL {
        if one == feature || one.requires().contains(&feature) {
            less.push_str(&format!(" -{one:?}"));
        }
        if one == feature || feature.requires().contains(&one) {
            with.push_str(&format!(" +{one:?}"));
        }
    }
    [String::from("core"), less, with, String::from("commonmark")]
}

/// A8.2: each feature has a file of `specs/profiles`, and each input of it
/// is read four times: with the feature on and off in the core profile, and
/// on and off over `CommonMark`. Each reads as the file states, and the
/// feature shows in the inputs: on and off read otherwise.
#[test]
fn features_on_and_off() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/profiles");
    let renew = env::var("RENEW_PROFILES").is_ok();
    let mut failed = vec![];
    let mut names = vec![];
    for feature in Feature::ALL {
        let name = format!("{}.txt", kebab(&format!("{feature:?}")));
        let path = directory.join(&name);
        let text = fs::read_to_string(&path).unwrap_or_else(|_| panic!("no file {name}"));
        let examples = load_chosen(&text);
        let readers = readers(feature);
        assert_eq!(examples.len() % 4, 0, "{name}: an input is read four times");
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let mut shows = 0;
        for input in examples.chunks(4).rev() {
            let mut found = vec![];
            for (example, words) in input.iter().zip(&readers).rev() {
                assert_eq!(
                    (&example.words, &example.markdown),
                    (words, &input[0].markdown),
                    "{name}, line {}: the input of line {} is read with {readers:?}, in turn",
                    example.line,
                    input[0].line
                );
                let profile = chosen(words).unwrap_or_else(|| panic!("no profile {words}"));
                let document = read(&example.markdown, &profile);
                let dumped = dump(&document, &example.markdown);
                if dumped != example.expected {
                    if renew {
                        let fresh = dumped.replace('\t', "\u{2192}");
                        lines.splice(example.from..example.to, fresh.lines().map(str::to_string));
                    } else {
                        failed.push(format!(
                            "{name}, line {} ({words}):\n{dumped}\nexpected:\n{}",
                            example.line, example.expected
                        ));
                    }
                }
                found.push(dumped);
            }
            // `found` is in the turn of `readers`, backwards.
            if found[3] != found[2] || found[1] != found[0] {
                shows += 1;
            }
        }
        if shows < 3 {
            failed.push(format!(
                "{name}: {shows} inputs read otherwise with {feature:?} on and off"
            ));
        }
        if renew {
            let renewed = lines.join("\n");
            if renewed != text {
                fs::write(&path, renewed).expect("expected to write the file");
            }
        }
        names.push(name);
    }
    // No file is left unread.
    for item in fs::read_dir(&directory).expect("expected the files") {
        let name = item
            .expect("expected a file")
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(
            !name.ends_with(".txt") || names.contains(&name),
            "{name} is the file of no feature"
        );
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// An area of the C ABI holds whatever an entry point reads through a
/// pointer (a feature code, a session), and a session is written nowhere
/// when there is nowhere to write it.
#[test]
fn areas_hold_codes_and_sessions() {
    for size in [0, 1, 2, 3, 4, 7, 8, 1025] {
        let area = ffi::markdown_core_alloc(size);
        assert!(!area.is_null());
        assert_eq!(area as usize % 8, 0, "an area of {size} bytes");
        // SAFETY: the area is of `size.max(1)` zeroed bytes.
        let first = unsafe { area.as_ref() };
        assert_eq!(first, Some(&0));
        // SAFETY: the area is as it was given.
        unsafe { ffi::markdown_core_release(area, size) };
    }
    // SAFETY: nothing is released for null.
    unsafe { ffi::markdown_core_release(core::ptr::null_mut(), 4) };

    let source = "a\n";
    // SAFETY: the source is that long, there is no code, and no session is written.
    let sent = unsafe {
        ffi::markdown_core_session_open_with_profile(
            source.as_ptr(),
            source.len(),
            0,
            0,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            core::ptr::null_mut(),
        )
    };
    assert!(!sent.is_null());
    // SAFETY: the message is whole.
    let code = unsafe { core::slice::from_raw_parts(sent.add(9), 4) };
    assert_eq!(code, markdown_core::wire::BOUNDS.to_le_bytes());
    // SAFETY: the message is freed once.
    unsafe { ffi::markdown_core_wire_free(sent) };
}
