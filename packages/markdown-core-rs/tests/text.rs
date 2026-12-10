//! The text layer: the height-generic rope, unit conversions and line lookup
//! (`docs/architecture/editor-integration.md` A6.2, A7.1).

use markdown_core::ast::Bounds;
use markdown_core::session::{
    DialectProfile, Edit, Feature, Revision, Scope, Session, SessionError, Unit,
};
use markdown_core::text::{CloserMask, CloserStats, Line, Position, TextStore};

/// Deterministic generator (SplitMix64).
struct Mix(u64);

impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next() % (limit.max(1) as u64)).expect("fits")
    }
}

/// Pieces that exercise every width, both surrogate halves, combining marks and every line ending.
const PIECES: &[&str] = &[
    "a",
    "word ",
    "é",
    "中文",
    "😀",
    "🧑‍🚀",
    "e\u{301}",
    "\n",
    "\r\n",
    "\r",
    "\n\n",
    "\r\r\n",
    "\t",
    "𝒳",
];

fn random_text(mix: &mut Mix, pieces: usize) -> String {
    let mut out = String::new();
    for _ in 0..pieces {
        out.push_str(PIECES[mix.below(PIECES.len())]);
    }
    out
}

/// Line starts of `text`, by an independent scan: `\n`, `\r\n` and lone `\r` each end a line.
fn line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut starts = vec![0usize];
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] == b'\r' {
            at += if bytes.get(at + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            starts.push(at);
        } else if bytes[at] == b'\n' {
            at += 1;
            starts.push(at);
        } else {
            at += 1;
        }
    }
    starts
}

/// Check every conversion of `store` against independent counts on `text`.
fn check_store(store: &TextStore, text: &str) {
    assert_eq!(store.full_text(), text);
    assert_eq!(store.len(Unit::Utf8), text.len());
    assert_eq!(store.len(Unit::Utf16), text.encode_utf16().count());
    let starts = line_starts(text);
    assert_eq!(store.line_count(), starts.len());
    for (line, &start) in starts.iter().enumerate() {
        assert_eq!(store.line_start(line), Ok(start), "line {line}");
    }
    assert!(matches!(
        store.line_start(starts.len()),
        Err(SessionError::OutOfBounds { .. })
    ));

    let mut units = 0usize;
    let mut line = 0usize;
    for (byte, scalar) in text.char_indices().chain([(text.len(), ' ')]) {
        // A7.1: round trip at every scalar border.
        assert_eq!(store.to_unit(byte, Unit::Utf16), Ok(units), "byte {byte}");
        assert_eq!(store.to_byte(units, Unit::Utf16), Ok(byte), "unit {units}");
        assert_eq!(store.to_unit(byte, Unit::Utf8), Ok(byte));
        assert_eq!(store.to_byte(byte, Unit::Utf8), Ok(byte));
        while line + 1 < starts.len() && starts[line + 1] <= byte {
            line += 1;
        }
        // Between the `\r` and `\n` of one ending, the offset is still on the line it ends.
        let inside_crlf = byte > 0
            && byte < text.len()
            && text.as_bytes()[byte - 1] == b'\r'
            && text.as_bytes()[byte] == b'\n';
        // `starts` never points between them, so `line` is already that line.
        assert!(!inside_crlf || starts[line] < byte);
        assert_eq!(store.line_at(byte), Ok(line), "byte {byte}");
        if byte == text.len() {
            break;
        }
        // A7.1: offsets inside a scalar or a surrogate pair are rejected.
        for inner in 1..scalar.len_utf8() {
            assert_eq!(
                store.to_unit(byte + inner, Unit::Utf16),
                Err(SessionError::NotCharBorder {
                    offset: byte + inner
                })
            );
            assert!(store.line_at(byte + inner).is_err());
            assert!(store.to_byte(byte + inner, Unit::Utf8).is_err());
        }
        if scalar.len_utf16() == 2 {
            assert_eq!(
                store.to_byte(units + 1, Unit::Utf16),
                Err(SessionError::NotCharBorder { offset: units + 1 })
            );
        }
        units += scalar.len_utf16();
    }
    assert!(matches!(
        store.to_unit(text.len() + 1, Unit::Utf8),
        Err(SessionError::OutOfBounds { .. })
    ));
    assert!(matches!(
        store.to_byte(units + 1, Unit::Utf16),
        Err(SessionError::OutOfBounds { .. })
    ));
}

#[test]
fn conversions_round_trip_at_scalar_borders() {
    check_store(&TextStore::from_text(""), "");
    check_store(&TextStore::from_text("\r"), "\r");
    check_store(&TextStore::from_text("\r\n"), "\r\n");
    check_store(&TextStore::from_text("a\n\nb"), "a\n\nb");
    let mut mix = Mix(7);
    for round in 0..40 {
        let text = random_text(&mut mix, 1 + round * 37);
        check_store(&TextStore::from_text(&text), &text);
    }
}

#[test]
fn edited_ropes_match_plain_text() {
    let mut mix = Mix(11);
    for round in 0..12 {
        let mut text = random_text(&mut mix, 400 + round * 211);
        let mut store = TextStore::from_text(&text);
        for _ in 0..60 {
            let borders: Vec<usize> = text
                .char_indices()
                .map(|(at, _)| at)
                .chain([text.len()])
                .collect();
            let count = 1 + mix.below(4);
            let mut cuts: Vec<usize> = (0..count * 2)
                .map(|_| borders[mix.below(borders.len())])
                .collect();
            cuts.sort_unstable();
            cuts.dedup();
            let mut edits = Vec::new();
            for pair in cuts.chunks(2) {
                if pair.len() == 2 {
                    let size = mix.below(6) * mix.below(40);
                    let insert = random_text(&mut mix, size);
                    edits.push(Edit::replace(pair[0], pair[1], insert));
                }
            }
            let Ok(Some((next, map))) = store.commit_batch(Revision(1), &edits) else {
                continue;
            };
            let mut fresh = String::new();
            let mut at = 0usize;
            for edit in &edits {
                fresh.push_str(&text[at..edit.range.start]);
                fresh.push_str(&edit.text);
                at = edit.range.end;
            }
            fresh.push_str(&text[at..]);
            assert!(!map.edits.is_empty());
            text = fresh;
            store = next;
            assert_eq!(store.full_text(), text);
        }
        check_store(&store, &text);
    }
}

#[test]
fn chunks_borrow_exact_spans() {
    let mut mix = Mix(23);
    let text = random_text(&mut mix, 9_000);
    let store = TextStore::from_text(&text);
    let borders: Vec<usize> = text
        .char_indices()
        .map(|(at, _)| at)
        .chain([text.len()])
        .collect();
    for _ in 0..200 {
        let a = borders[mix.below(borders.len())];
        let b = borders[mix.below(borders.len())];
        let bounds = Bounds::new(a.min(b), a.max(b));
        let whole: String = store.chunks(bounds).expect("valid range").collect();
        assert_eq!(whole, &text[bounds.start..bounds.end]);
        assert!(store.slice_eq(bounds, &text.as_bytes()[bounds.start..bounds.end]));
        assert_eq!(
            store.next_line_end(bounds.start),
            line_starts(&text)
                .into_iter()
                .find(|&start| start > bounds.start)
                .unwrap_or(text.len())
        );
    }
    assert!(store.chunks(Bounds::new(0, text.len() + 1)).is_err());
}

#[test]
fn rope_adds_tiers_with_size_and_remains_shallow() {
    let line = "0123456789 abcdefghij 0123456789 abcdefghij 0123456789 abcdef\n";
    let small = TextStore::from_text(&line.repeat(64));
    let wide = TextStore::from_text(&line.repeat(1 << 18));
    assert!(small.tier_count() <= 1);
    // 16 MiB over 1 KiB leaves and 4..=8-way branches: five tiers of
    // branches when each is full, eight when each is half full.
    assert!(
        (5..=8).contains(&wide.tier_count()),
        "{}",
        wide.tier_count()
    );

    // Many small edits keep the rope shallow and its text exact.
    let mut store = wide;
    let mut mix = Mix(5);
    for _ in 0..2_000 {
        let at = mix.below(store.len_bytes() / line.len()) * line.len();
        let (next, _) = store
            .commit_batch(Revision(1), &[Edit::insert(at, "x")])
            .expect("valid edit")
            .expect("a change");
        store = next;
    }
    assert!(store.tier_count() <= 8, "{}", store.tier_count());
    assert_eq!(store.line_count(), (1 << 18) + 1);
}

/// A6.2: an edit in the middle of a 4 MiB document shares more than 99% of
/// the text leaves and of the block records with the snapshot before it.
#[test]
fn middle_edit_shares_leaves_and_block_records() {
    let mut source = String::new();
    let mut index = 0usize;
    while source.len() < 4 << 20 {
        source.push_str(&format!(
            "Paragraph {index:07} holds plain deterministic text for sharing.\n\n"
        ));
        index += 1;
    }
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let middle = source[..source.len() / 2]
        .rfind("Paragraph")
        .expect("a paragraph");
    let (after, _) = session
        .submit_edits(before.revision(), &[Edit::insert(middle + 3, "X")])
        .expect("valid edit");

    let (leaves, shared) = after.shared_text_leaves(&before);
    assert!(leaves > 2_000);
    assert!(shared * 100 > leaves * 99, "{shared} of {leaves} leaves");

    let tiles = after.tile_count();
    assert_eq!(tiles, before.tile_count());
    let mut same = 0usize;
    for tile in 0..tiles {
        if after.shared_tile_addr(tile) == before.shared_tile_addr(tile) {
            same += 1;
        }
    }
    assert!(same * 100 > tiles * 99, "{same} of {tiles} block records");
}

#[test]
fn source_text_reports_distinct_errors() {
    let session = Session::open("a😀\r\nb", DialectProfile::core()).expect("open");
    let snapshot = session.snapshot();
    let text = snapshot.source_text();
    assert_eq!(text.len(Unit::Utf8), 8);
    assert_eq!(text.len(Unit::Utf16), 6);
    assert_eq!(text.line_count(), 2);
    assert_eq!(text.line_at(8), Ok(1));
    assert_eq!(text.line_at(6), Ok(0));
    assert_eq!(text.line_start(1), Ok(7));
    assert_eq!(text.slice(Bounds::new(1, 5)).as_deref(), Ok("😀"));
    assert_eq!(text.to_unit(5, Unit::Utf16), Ok(3));
    assert_eq!(text.to_byte(3, Unit::Utf16), Ok(5));
    assert_eq!(
        text.slice(Bounds::new(2, 5)),
        Err(SessionError::NotCharBorder { offset: 2 })
    );
    assert_eq!(
        text.to_byte(2, Unit::Utf16),
        Err(SessionError::NotCharBorder { offset: 2 })
    );
    assert!(matches!(
        text.line_at(9),
        Err(SessionError::OutOfBounds { .. })
    ));
    assert!(matches!(
        text.line_start(2),
        Err(SessionError::OutOfBounds { .. })
    ));
    assert!(matches!(
        text.chunks(Bounds { start: 5, end: 1 }),
        Err(SessionError::OutOfBounds { .. })
    ));
    assert_eq!(
        text.bounds_in(Bounds::new(1, 5), Unit::Utf16),
        Ok(Bounds::new(1, 3))
    );
    assert!(matches!(
        text.bounds_in(Bounds { start: 5, end: 1 }, Unit::Utf16),
        Err(SessionError::OutOfBounds { .. })
    ));
    // A span past the text is refused before room is made for it.
    assert!(matches!(
        text.slice(Bounds {
            start: 0,
            end: usize::MAX
        }),
        Err(SessionError::OutOfBounds { .. })
    ));
}

/// A text of more than one leaf has no leaf under half of what a leaf aims
/// at, wherever a scalar of four bytes sits at the cuts.
#[test]
fn leaves_of_a_new_text_are_filled() {
    for size in (1020..1040)
        .chain(1530..1545)
        .chain(2040..2060)
        .chain([3000, 5000])
    {
        for wide in [508usize, 509, 510, 511, 1020, 1021, 1022, 1023] {
            let mut text = "a".repeat(wide);
            text.push('🦀');
            while text.len() < size {
                text.push('b');
            }
            let store = TextStore::from_text(&text);
            let leaves: Vec<usize> = store
                .chunks(Bounds::new(0, text.len()))
                .expect("valid range")
                .map(str::len)
                .collect();
            assert_eq!(leaves.iter().sum::<usize>(), text.len());
            assert!(
                leaves.len() == 1 || leaves.iter().all(|leaf| (512..=2048).contains(leaf)),
                "{leaves:?} of {} bytes with a scalar at {wide}",
                text.len()
            );
        }
    }
}

/// Whether the bytes of a line are those of `line`.
fn plain_line(bytes: &[u8], line: Line) -> bool {
    match line {
        Line::Rule => bytes == b"---",
        Line::Fence => {
            // A tab is as wide as four spaces are, where a line starts.
            let lead = bytes.iter().take_while(|byte| **byte == b' ').count();
            lead < 4
                && bytes[lead..].starts_with(b"%%")
                && bytes[lead + 2..]
                    .iter()
                    .all(|byte| matches!(byte, b' ' | b'\t'))
        }
        Line::TailFence => {
            let lead = bytes
                .iter()
                .take_while(|byte| matches!(byte, b'>' | b' ' | b'\t'))
                .count();
            bytes[lead..].starts_with(b"%%")
                && bytes[lead + 2..]
                    .iter()
                    .all(|byte| matches!(byte, b' ' | b'\t'))
        }
    }
}

/// The lines of `text` that are `line`, from the line start `from` on,
/// read from the text.
fn plain_lines(text: &str, from: usize, line: Line) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut found = vec![];
    let mut start = from;
    for at in from..=bytes.len() {
        if at == bytes.len() || bytes[at] == b'\n' || bytes[at] == b'\r' {
            if start < bytes.len() && plain_line(&bytes[start..at], line) {
                found.push(start);
            }
            start = at + 1;
        }
    }
    found
}

/// The `---` lines, the `%%` lines and the lines that end as a `%%` line
/// in containers does are found from each line
/// start, and what a part of a line is to them is summed up, in a new
/// text and in an edited one, whatever the leaves cut.
#[test]
fn lines_of_the_text_are_found() {
    let parts = [
        "---", "--", "-", "----", "\n", "\r\n", "\r", "a", "猫", "--- ", " ---", "\n---\n", "%%",
        "%", " %%", "   %% \t", "    %%", "\t%%", "%%%", "\n%%\n", "%% a", ">", "> ", "> > %%",
        ">%", "a %%", "> %% >",
    ];
    let mut mix = Mix(29);
    for round in 0..40 {
        // Long runs with no rule, so that whole subtrees are passed.
        let mut text = String::new();
        for _ in 0..(round * 97) {
            text.push_str(if mix.below(50) == 0 {
                parts[mix.below(parts.len())]
            } else {
                "words of a line\n"
            });
        }
        let mut store = TextStore::from_text(&text);
        for step in 0..12 {
            let mut starts = vec![0];
            starts.extend(
                text.bytes()
                    .enumerate()
                    .filter(|(_, byte)| *byte == b'\n' || *byte == b'\r')
                    .map(|(at, _)| at + 1),
            );
            for line in [Line::Rule, Line::Fence, Line::TailFence] {
                for _ in 0..20 {
                    let from = starts[mix.below(starts.len())];
                    assert_eq!(
                        store.line_from(from, line),
                        plain_lines(&text, from, line).first().copied(),
                        "{line:?} from {from} at step {step} of round {round}"
                    );
                }
                assert_eq!(store.line_from(text.len() + 1, line), None);
                // What a part of a line is to those lines is summed up
                // as it is read: from where it starts in the line to
                // where the line ends.
                for _ in 0..20 {
                    let from = starts[mix.below(starts.len())];
                    let line_end = text.as_bytes()[from..]
                        .iter()
                        .position(|byte| matches!(byte, b'\n' | b'\r'))
                        .map_or(text.len(), |more| from + more);
                    let start = from + mix.below(line_end - from + 1);
                    assert_eq!(
                        store.scan(Bounds::new(start, line_end)).is(line),
                        plain_line(&text.as_bytes()[start..line_end], line),
                        "{line:?} of {start}..{line_end} at step {step} of round {round}"
                    );
                }
            }
            let borders: Vec<usize> = text
                .char_indices()
                .map(|(at, _)| at)
                .chain([text.len()])
                .collect();
            let first = mix.below(borders.len());
            let start = borders[first];
            let end = borders[(first + mix.below(40)).min(borders.len() - 1)];
            let insert = parts[mix.below(parts.len())];
            let Ok(Some((next, _))) =
                store.commit_batch(Revision(1), &[Edit::replace(start, end, insert)])
            else {
                continue;
            };
            text.replace_range(start..end, insert);
            assert_eq!(next.full_text(), text);
            store = next;
        }
    }
}

#[test]
fn utf32_line_end_closer_mask_and_rope_cursor() {
    for feature in Feature::ALL {
        let name = feature.name();
        assert_eq!(Feature::from_name(name), Some(feature));
        assert_eq!(
            Feature::from_name(&name.to_ascii_lowercase()),
            Some(feature)
        );
    }
    assert_eq!(Feature::from_name("unknown_feature"), None);

    let sample = "a😀b\r\nc猫d\re\n\nend";
    let session = Session::open(sample, DialectProfile::core()).expect("open");
    let snapshot = session.snapshot();
    let source = snapshot.source_text();
    assert_eq!(source.len(Unit::Utf32), sample.chars().count());
    assert_eq!(source.line_count(), 5);
    assert_eq!(source.line_end(0), Ok(6));
    assert_eq!(source.line_end(1), Ok(13));
    assert_eq!(source.line_end(2), Ok(15));
    assert_eq!(source.line_end(3), Ok(16));
    assert_eq!(source.line_end(4), Ok(sample.len()));
    assert!(matches!(
        source.line_end(5),
        Err(SessionError::OutOfBounds { .. })
    ));

    for (u32_pos, (byte, _)) in sample
        .char_indices()
        .chain([(sample.len(), ' ')])
        .enumerate()
    {
        assert_eq!(source.to_unit(byte, Unit::Utf32), Ok(u32_pos));
        assert_eq!(source.to_byte(u32_pos, Unit::Utf32), Ok(byte));
    }
    let store = TextStore::from_text(sample);
    assert_eq!(
        store.scope_of(Bounds::new(1, 5), Unit::Utf32),
        Ok(Scope {
            start: Position { line: 1, column: 2 },
            end: Position { line: 1, column: 2 },
        })
    );
    let (edited, _) = store
        .commit_batch_in_unit(Revision(1), Unit::Utf32, &[Edit::replace(1, 2, "🦀")])
        .expect("utf32 commit")
        .expect("modified");
    assert_eq!(edited.full_text(), "a🦀b\r\nc猫d\re\n\nend");

    // Exhaustive 2-cut associativity and identity over seam-straddling closer tokens and CRLF breaks.
    let closer_inputs: &[&[u8]] = &[
        b"x</TeXtArEa>z",
        b"a</SCRIPT>b</pre>c</Style>d",
        b"<!-- mid --> <?pi?> <![CDATA[end]]>",
        b"```\n~~~\n:::\n$$\n\\]\n---\n...\n%%\n",
        b"foo\r\nbar",
        b"foo\n\rbar",
        b"foo\r\r\nbar",
        b"   \t  ",
    ];
    for &raw in closer_inputs {
        let whole = CloserStats::from_bytes(raw);
        assert_eq!(CloserStats::default().combine(whole), whole);
        assert_eq!(whole.combine(CloserStats::default()), whole);
        for cut_a in 0..=raw.len() {
            for cut_b in cut_a..=raw.len() {
                let left = CloserStats::from_bytes(&raw[..cut_a]);
                let mid = CloserStats::from_bytes(&raw[cut_a..cut_b]);
                let right = CloserStats::from_bytes(&raw[cut_b..]);
                let ab_c = left.combine(mid).combine(right);
                let a_bc = left.combine(mid.combine(right));
                assert_eq!(ab_c, a_bc);
                assert_eq!(ab_c, whole);
            }
        }
    }

    // Multi-leaf CloserMask across > 4 KiB rope seam + RopeCursor zero-copy traversal.
    let mut wide = "a".repeat(1020);
    wide.push_str("</textarea>\n");
    wide.push_str(&"猫🦀x".repeat(400));
    wide.push_str("\n\n$$\n");
    let wide_store = TextStore::from_text(&wide);
    let first_mask = wide_store.closer_mask(Bounds::new(0, 10));
    assert!(first_mask.has_bit(CloserMask::HTML_RAW_TAG_END));
    assert!(!first_mask.has_bit(CloserMask::BLANK_LINE));
    let all_mask = wide_store.closer_mask(Bounds::new(0, wide.len()));
    assert!(all_mask.has_bit(CloserMask::BLANK_LINE));
    assert!(all_mask.has_bit(CloserMask::FORMULA_CLOSE));

    let mut cursor = wide_store.cursor_in(Bounds::new(0, wide.len()));
    let mut seen = String::with_capacity(wide.len());
    let mut last_ch = None;
    while !cursor.at_end() {
        let pos = cursor.pos();
        assert_eq!(cursor.prev_char_at(0, pos), last_ch);
        let ch = cursor.peek_char().expect("char");
        assert_eq!(cursor.peek(), Some(wide.as_bytes()[pos]));
        seen.push(ch);
        last_ch = Some(ch);
        cursor.step(ch.len_utf8());
    }
    assert_eq!(seen, wide);
}
