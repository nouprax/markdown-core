//! Stage 3 verification gate: associative seam-monoid laws, exhaustive 2-cut &
//! 3-cut UTF-8 char-boundary sweeps across adversarial block/inline seams,
//! `O(log P)` `step_kept_bra_subtree` & `step_kept_delim_subtree` skips, wide
//! `65,536`-marker runs, `3,000`-byte URLs, and seeded `1..=32` B piece cuts
//! across all `4,343` shared fixtures and `1,328` upstream `CommonMark`/GFM examples.

use markdown_core::ast::Bounds;
use markdown_core::contract::{ElemState, RuleId};
use markdown_core::element::{commonmark_phase_table, core_phase_table};
use markdown_core::kernel::inline::build_host_slice_ahead;
use markdown_core::kernel::probe::{
    BraSpan, BraState, CiteScan, DefLookup, DelimState, EmailStats, SpanOps,
};
use markdown_core::kernel::seam::{
    AutolinkClose, BraTransfer, DelimTransfer, EscCloseStats, PeerTail, RawDestStats,
    RawUnescapedClose, TickRunStats, UrlStats,
};
use markdown_core::kernel::walk::{parse_pieces_with_kernel, parse_with_kernel, WalkOutput};
use markdown_core::session::{Class, DialectProfile, MarkRole, MarkState, Session, Snapshot};
use markdown_core::sum::TreeStats;
use markdown_core::text::{CloserStats, TextStore};
use std::{fs, path::Path};

const FENCE: &str = "````````````````````````````````";

struct Case {
    number: usize,
    line: usize,
    markdown: String,
    expected: String,
}

fn ended(markdown: &str) -> &str {
    markdown.strip_suffix("\u{2403}\n").unwrap_or(markdown)
}

fn load_fixtures(text: &str) -> Vec<Case> {
    let mut list = Vec::new();
    let mut state = 0;
    let mut disabled = false;
    let mut number = 0;
    let mut start = 0;
    let mut markdown = String::new();
    let mut expected = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
            state = 1;
            start = index + 1;
            disabled = line[40..].split(' ').any(|word| word == "disabled");
        } else if line == FENCE && state != 0 {
            number += 1;
            if !disabled {
                list.push(Case {
                    number,
                    line: start,
                    markdown: ended(&markdown)
                        .replace('\u{2192}', "\t")
                        .replace('\u{2400}', "\0")
                        .replace('\u{240D}', "\r"),
                    expected: expected.replace('\u{2192}', "\t"),
                });
            }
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
    list
}

fn load_upstream(text: &str) -> Vec<Case> {
    let mut list = Vec::new();
    let mut state = 0;
    let mut start = 0;
    let mut markdown = String::new();
    let mut html = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if line
            .strip_prefix(FENCE)
            .and_then(|r| r.strip_prefix(" example"))
            .is_some()
        {
            state = 1;
            start = index + 1;
        } else if line == FENCE && state != 0 {
            list.push(Case {
                number: list.len() + 1,
                line: start,
                markdown: markdown.replace('\u{2192}', "\t"),
                expected: html.replace('\u{2192}', "\t"),
            });
            markdown.clear();
            html.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(line);
            markdown.push('\n');
        } else if state == 2 {
            html.push_str(line);
            html.push('\n');
        }
    }
    list
}

fn char_cuts_of(markdown: &str) -> Vec<usize> {
    let mut cuts = Vec::with_capacity(markdown.len() + 1);
    for pos in 0..=markdown.len() {
        if markdown.is_char_boundary(pos) {
            cuts.push(pos);
        }
    }
    cuts
}

fn seeded_short_cuts(markdown: &str, mut seed: u64) -> Vec<usize> {
    let len = markdown.len();
    let mut cuts = vec![0usize];
    let mut pos = 0usize;
    while pos < len {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let step = (((seed >> 32) as usize) % 32) + 1;
        let mut next = (pos + step).min(len);
        while next < len && !markdown.is_char_boundary(next) {
            next += 1;
        }
        cuts.push(next);
        pos = next;
    }
    if cuts.len() < 2 {
        cuts.push(len);
    }
    cuts
}

fn assert_monoid_laws<M: TreeStats + Eq>(vacant: &M, samples: &[M], label: &str) {
    for a in samples {
        assert_eq!(&vacant.combine(a), a, "{label}: left vacant law failed");
        assert_eq!(&a.combine(vacant), a, "{label}: right vacant law failed");
    }
    for a in samples {
        for b in samples {
            let ab = a.combine(b);
            for c in samples {
                let ab_c = ab.combine(c);
                let a_bc = a.combine(&b.combine(c));
                assert_eq!(ab_c, a_bc, "{label}: combine law failed");
            }
        }
    }
}

fn assert_cuts_match(
    markdown: &str,
    cuts: &[usize],
    table: &markdown_core::kernel::table::PhaseTable,
    unsplit_dump: &str,
    unsplit: &WalkOutput,
    context: &str,
) {
    let store = TextStore::from_pieces(markdown, cuts);
    let pieced = parse_pieces_with_kernel(&store, cuts, table, None);
    let actual_dump = markdown_core::dump::dump(&pieced.root, markdown);
    assert_eq!(
        actual_dump, unsplit_dump,
        "{context}: AST dump mismatch at cuts {cuts:?}\nmarkdown: {markdown:?}"
    );
    let pieced_defs: Vec<_> = pieced
        .defs
        .iter()
        .map(|(k, v)| (k, &v.destination, &v.title, v.bounds))
        .collect();
    let unsplit_defs: Vec<_> = unsplit
        .defs
        .iter()
        .map(|(k, v)| (k, &v.destination, &v.title, v.bounds))
        .collect();
    assert_eq!(
        pieced_defs, unsplit_defs,
        "{context}: DefRecord mismatch at cuts {cuts:?}\nmarkdown: {markdown:?}"
    );
    assert_eq!(
        pieced.tokens, unsplit.tokens,
        "{context}: WalkToken / MarkState mismatch at cuts {cuts:?}\nmarkdown: {markdown:?}"
    );
}

#[test]
fn monoid_combine_and_vacant_laws_hold() {
    let slices: &[&str] = &[
        "",
        "`",
        "``",
        "```",
        "`a`",
        "--",
        "->",
        ">",
        "?",
        "]]",
        "]>",
        "%",
        "%%",
        "\\",
        "\\\\",
        "\\\\\\",
        "$",
        "$$",
        ")",
        "]",
        "}",
        "(",
        "\"",
        "'",
        "\n",
        "<",
        " ",
        "#",
        "://",
        "www.a.com/(x",
        "a_b",
        ".c",
        "user",
        "@example.com",
        "&#64;b.c",
        "<!--",
        "-->",
        "</scr",
        "ipt>",
        "| a | b |",
        "\\|",
        ":---:",
    ];

    // 1. TickRunStats
    let mut tick_samples: Vec<TickRunStats> = slices
        .iter()
        .map(|s| TickRunStats::from_slice(s.as_bytes()).0)
        .collect();
    let wide_tick_a = "`".repeat(40);
    let wide_tick_b = "`".repeat(30);
    tick_samples.push(TickRunStats::from_slice(wide_tick_a.as_bytes()).0);
    tick_samples.push(TickRunStats::from_slice(wide_tick_b.as_bytes()).0);
    assert_monoid_laws(&TickRunStats::VACANT, &tick_samples, "TickRunStats");
    for s1 in &["`", "``", "a`", "`b", &wide_tick_a] {
        for s2 in &["`", "``", "`c", "d`", &wide_tick_b] {
            let mut cat = String::from(*s1);
            cat.push_str(s2);
            let direct = TickRunStats::from_slice(cat.as_bytes()).0;
            let combined = TickRunStats::from_slice(s1.as_bytes())
                .0
                .combine(&TickRunStats::from_slice(s2.as_bytes()).0);
            assert_eq!(
                direct, combined,
                "TickRunStats homomorphism failed on {s1:?} + {s2:?}"
            );
        }
    }

    // 2. RawUnescapedClose
    let raw_samples: Vec<RawUnescapedClose> = slices
        .iter()
        .map(|s| RawUnescapedClose::from_slice(s.as_bytes()))
        .collect();
    assert_monoid_laws(
        &RawUnescapedClose::default(),
        &raw_samples,
        "RawUnescapedClose",
    );
    for (s1, s2) in [
        ("--", ">"),
        ("-", "->"),
        ("?", ">"),
        ("]]", ">"),
        ("]", "]>"),
        ("%", "%"),
    ] {
        let mut cat = String::from(s1);
        cat.push_str(s2);
        assert_eq!(
            RawUnescapedClose::from_slice(cat.as_bytes()),
            RawUnescapedClose::from_slice(s1.as_bytes())
                .combine(&RawUnescapedClose::from_slice(s2.as_bytes())),
            "RawUnescapedClose seam fusion failed on {s1:?} + {s2:?}"
        );
    }

    // 3. AutolinkClose
    let auto_samples: Vec<AutolinkClose> = slices
        .iter()
        .map(|s| AutolinkClose::from_slice(s.as_bytes()))
        .collect();
    assert_monoid_laws(&AutolinkClose::default(), &auto_samples, "AutolinkClose");

    // 4. EscCloseStats
    let esc_samples: Vec<EscCloseStats> = slices
        .iter()
        .map(|s| EscCloseStats::from_slice(s.as_bytes()))
        .collect();
    assert_monoid_laws(&EscCloseStats::default(), &esc_samples, "EscCloseStats");
    for s1 in &["\\", "\\\\", "\\\\\\", "$", "a\\", "x"] {
        for s2 in &["$", ")", "]", "}", "\"", "'", "\\", "\n"] {
            let mut cat = String::from(*s1);
            cat.push_str(s2);
            assert_eq!(
                EscCloseStats::from_slice(cat.as_bytes()),
                EscCloseStats::from_slice(s1.as_bytes())
                    .combine(&EscCloseStats::from_slice(s2.as_bytes())),
                "EscCloseStats homomorphism failed on {s1:?} + {s2:?}"
            );
        }
    }

    // 5. RawDestStats
    let mut dest_samples: Vec<RawDestStats> = slices
        .iter()
        .map(|s| RawDestStats::from_slice(s.as_bytes()))
        .collect();
    let deep_parens_32 = "(".repeat(32);
    let deep_parens_33 = "(".repeat(33);
    dest_samples.push(RawDestStats::from_slice(deep_parens_32.as_bytes()));
    dest_samples.push(RawDestStats::from_slice(deep_parens_33.as_bytes()));
    assert_monoid_laws(&RawDestStats::default(), &dest_samples, "RawDestStats");

    // 6. UrlStats
    let url_samples: Vec<UrlStats> = slices.iter().map(|s| UrlStats::from_text(s)).collect();
    assert_monoid_laws(&UrlStats::default(), &url_samples, "UrlStats");
    for s1 in &[
        "www.a",
        "a_b",
        "www.a.com/(x",
        "\\",
        "\\\\",
        "http://a.b/c?",
    ] {
        for s2 in &[".com", "_c.d", ")", "]", ".e)", " x"] {
            let mut cat = String::from(*s1);
            cat.push_str(s2);
            assert_eq!(
                UrlStats::from_text(&cat),
                UrlStats::from_text(s1).combine(&UrlStats::from_text(s2)),
                "UrlStats homomorphism failed on {s1:?} + {s2:?}"
            );
        }
    }

    // 7. EmailStats
    let email_samples: Vec<EmailStats> = slices
        .iter()
        .map(|s| EmailStats::from_decoded(s.as_bytes()))
        .collect();
    assert_monoid_laws(&EmailStats::default(), &email_samples, "EmailStats");

    // 8. CiteScan & BraSpan (all 5^3 and 7^3 triples)
    let cite_samples = [
        CiteScan::VACANT,
        CiteScan::KEY_TOKEN,
        CiteScan::SEMI_TOKEN,
        CiteScan::INK_TOKEN,
        CiteScan::BLANK_TOKEN,
    ];
    assert_monoid_laws(&CiteScan::VACANT, &cite_samples, "CiteScan");
    let bra_span_samples = [
        BraSpan::VACANT,
        BraSpan::SPACE_TAB,
        BraSpan::LINE_BREAK,
        BraSpan::INK,
        BraSpan::SEMI,
        BraSpan::KEY,
        BraSpan::LINK_BARRIER,
    ];
    assert_monoid_laws(&BraSpan::VACANT, &bra_span_samples, "BraSpan");

    // 9. PeerTail
    let peer_samples = [
        PeerTail::default(),
        PeerTail::of(ElemState {
            rule: RuleId::PARAGRAPH,
            ..ElemState::default()
        }),
        PeerTail::of(ElemState {
            rule: RuleId::HEADING_SETEXT,
            flag: 1,
            ..ElemState::default()
        }),
        PeerTail::of(ElemState {
            rule: RuleId::TABLE,
            word_a: 3,
            ..ElemState::default()
        }),
    ];
    assert_monoid_laws(&PeerTail::default(), &peer_samples, "PeerTail");

    // 10. CloserStats & RowScan
    let closer_samples: Vec<CloserStats> = slices
        .iter()
        .map(|s| CloserStats::from_bytes(s.as_bytes()))
        .collect();
    for a in &closer_samples {
        assert_eq!(CloserStats::default().combine(*a), *a);
        assert_eq!(a.combine(CloserStats::default()), *a);
        for b in &closer_samples {
            let ab = a.combine(*b);
            for c in &closer_samples {
                assert_eq!(
                    ab.combine(*c),
                    a.combine(b.combine(*c)),
                    "CloserStats combine law"
                );
            }
        }
    }
    for row_md in [
        "| a | b |",
        "a | b",
        "| \\| | c |",
        "| \\\\| d |",
        "| :---: | --- |",
        "   ",
    ] {
        let store = TextStore::from_text(row_md);
        let full = store.row(Bounds::new(0, row_md.len()));
        for cut in 1..row_md.len() {
            let left = store.row(Bounds::new(0, cut));
            let right = store.row(Bounds::new(cut, row_md.len()));
            assert_eq!(
                left.then(right),
                full,
                "RowScan seam then on {row_md:?}@{cut}"
            );
            for cut2 in (cut + 1)..row_md.len() {
                let a = store.row(Bounds::new(0, cut));
                let b = store.row(Bounds::new(cut, cut2));
                let c = store.row(Bounds::new(cut2, row_md.len()));
                assert_eq!(a.then(b).then(c), a.then(b.then(c)), "RowScan 3-cut law");
            }
        }
    }

    // 11. BraTransfer & DelimTransfer on real multi-piece hosts
    let table = core_phase_table();
    for (part_a, part_b, part_c) in [
        ("[", "](u)", "https://a.com"),
        ("[[a", "](u)", " https://a.com"),
        ("Z [x", "](u)", "](v)"),
        ("![a", " [b](c)", "](d)"),
        ("^[a ", "[b](c)", "]"),
        ("[^[", "http://a.b", "]]"),
        ("[", "^[a", "] http://c.d]"),
        ("^[[a", "](u)", " https://a.com"),
        ("*a ", "*b* ", "c*"),
        ("_a ", "_b_ ", "c_"),
        ("**x ", "*a** ", "b*"),
        ("~a ", "~b~", " c~"),
        ("see ", "https://a.com/*x*", " end"),
    ] {
        let mut full_s = String::from(part_a);
        let cut1 = full_s.len();
        full_s.push_str(part_b);
        let cut2 = full_s.len();
        full_s.push_str(part_c);
        let store = TextStore::from_text(&full_s);
        let (sa, _) = build_host_slice_ahead(
            &store,
            &table,
            &[0, cut1, cut2, full_s.len()],
            DefLookup::none(),
        );
        let p0 = sa.tree().item(0).expect("p0");
        let p1 = sa.tree().item(1).expect("p1");
        let p2 = sa.tree().item(2).expect("p2");

        assert_eq!(BraTransfer::default().combine(&p0.bra), p0.bra);
        assert_eq!(p0.bra.combine(&BraTransfer::default()), p0.bra);
        assert_eq!(
            p0.bra.combine(&p1.bra).combine(&p2.bra),
            p0.bra.combine(&p1.bra.combine(&p2.bra)),
            "BraTransfer combine law on ({part_a:?}, {part_b:?}, {part_c:?})"
        );

        assert_eq!(DelimTransfer::default().combine(&p0.delim), p0.delim);
        assert_eq!(p0.delim.combine(&DelimTransfer::default()), p0.delim);
        assert_eq!(
            p0.delim.combine(&p1.delim).combine(&p2.delim),
            p0.delim.combine(&p1.delim.combine(&p2.delim)),
            "DelimTransfer combine law on ({part_a:?}, {part_b:?}, {part_c:?})"
        );
    }
}

#[test]
fn exhaustive_two_and_three_cut_adversarial_seams_match() {
    let table = core_phase_table();
    let cases: &[&str] = &[
        "*ab*",
        "**a *b* c**",
        "`a b`",
        "``a ` b``",
        "[a](u)",
        "[a](u \"title\")",
        "<https://a.b>",
        "<https://example.com/a\\>",
        "$a+b$",
        "$$a+b$$",
        "\\(a+b\\)",
        "\\[a+b\\]",
        "<!--a-->",
        "<?a?>",
        "<![CDATA[a]]>",
        "%%a%%",
        "[[a]]",
        "[[doc#head^id|label]]",
        "[@a; @b]",
        "~[@a; @b]~",
        "~[see @a]~",
        "![x](a@b.cd)",
        ":name[a]{.c}",
        "#a#b",
        "#https://example.com",
        "#https:/",
        "#https://x",
        "#a/",
        "#1\u{00b7}2",
        "^a\\ b^",
        "==a== ++b++ ~c~ ~~d~~",
        "[![a [b](c)](d)](e)",
        "[outer [[b](c)]{.cls}](e)",
        "[x ^[a [b](c)]](e)",
        "a&#64;b.c",
        "a&#x40;b.c",
        "a\\@b.c",
        "\\ _@b.c",
        "\\_@b.c",
        "user@example.com",
        "see https://a.com x",
        "[see https://a.com x",
        "see https://a.com/*x* end",
        "see https://a.com/_x_ end",
        "www.a.com/*b* c",
        "www.a.com/(x)",
        "^[https://a.com]",
        "_a [*b_ c*",
        "_a [*b_ c*]",
        "_a [*b_ c*](/url)",
        "*x [a*b* c]",
        "*x [a*b* c](/url)",
        "**x [*a**b* c*",
        "xa**b** c",
        "**xa**b** c",
        "Z [x](u)](v)",
        "[Z [x](u)](v)",
        "[a [b](c)] [d](e)",
        "[outer [a [b](c)]](u)",
        "*a [b* c]",
        "*a [b* c](/url)",
        "[x](/a`b) *c* d`",
        "[a `]` b](/url)",
        "foo\nbar",
        "foo  \nbar",
        "> foo\n> bar",
        "> foo\nbar\n",
        "> foo\n---\n",
        "> foo\n===\n",
        "Heading {.cls}\n===\n",
        "Paragraph\n#sec-id#\n",
        "[id]:\n  /url \"t\"\n\n[id]\n",
        "| h |\n|-|\n| b |\n| c |\n",
        "```rust {.cls}\nx\nz\n```\n",
        "---\na: 1\n---\nbody\n",
        "    code1\n\n    code2\n",
        "- item1\n\n- item2\n",
        "Term\n:   Body\n",
        "* *\n  ",
        "- :::;\n\n-",
        "- - :::;\n\n-",
        "- > :::;\n\n-",
        "<a\n]",
        "[](<x\\>\n",
        "[](i\n(\\)",
        ":x[a  \n]",
        ":x[a\\\n]",
        "::x[a  \n]",
        ":::x[a  \n]\n:::",
        "[a  \n](u)",
        "![a  \n](u)",
        "^[a  \n]",
        "[@k][\n\n[@k]: /u",
        "[@k][  ]\n\n[@k]: /u",
        "[@k][undef]\n\n[@k]: /u",
        "![@k][\n\n[@k]: /u",
        "![@k][undef]\n\n[@k]: /u",
        "@a [@k][\n\n[@k]: /u",
        "[^k][]\n\n[^k]: note\n[^k]: /u\n",
        "[^k][\n\n[^k]: /u\n",
        "> `a\n> b` [c\n> d](u)",
        "> - `a\n>   b` *c\n>   d*",
        "[a]: u \"t\n\n\"",
        "[a]: u \"t\\\"\n\n\"",
        "[a]: u {k=\"v\n\n\"}",
        "> [a]: u \"t\n> \n> \"",
        "[@a  \nb]",
        "[see @a  \nb]",
        "[  \nsee @a  \n]",
        "[@a\\\nb]",
        "[\\\nsee @a\\\n]",
        "[@a\\  \n]",
        "[\\  \n@a]",
        "[@a foo\\  \n]",
    ];

    for &md in cases {
        let unsplit = parse_with_kernel(md, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, md);
        let prod_root = markdown_core::parse(md);
        let prod_dump = markdown_core::dump::dump(&prod_root, md);
        assert_eq!(
            unsplit_dump, prod_dump,
            "baseline mismatch vs prod on {md:?}"
        );

        let char_cuts = char_cuts_of(md);
        let n = char_cuts.len();
        let inner_cuts = &char_cuts[1..n.saturating_sub(1)];
        // Exhaustive 2-cut sweep (1 interior seam at every UTF-8 char boundary).
        for &c1 in inner_cuts {
            let cuts = [0, c1, md.len()];
            assert_cuts_match(md, &cuts, &table, &unsplit_dump, &unsplit, "2-cut");
        }
        // Exhaustive 3-cut sweep (2 interior seams at every pair of UTF-8 char boundaries).
        for (idx, &c1) in inner_cuts.iter().enumerate() {
            for &c2 in &inner_cuts[(idx + 1)..] {
                let cuts = [0, c1, c2, md.len()];
                assert_cuts_match(md, &cuts, &table, &unsplit_dump, &unsplit, "3-cut");
            }
        }
    }
}

#[test]
fn wide_runs_urls_and_subtree_skips_hold() {
    let table = core_phase_table();

    // 1. 65,536-asterisk run across 128+ pieces without u16 truncation or saturation.
    let stars = "*".repeat(65_536);
    let wide_stars_md = format!("{stars}x{stars}");
    let unsplit_stars = parse_with_kernel(&wide_stars_md, &table);
    let unsplit_stars_dump = markdown_core::dump::dump(&unsplit_stars.root, &wide_stars_md);
    let prod_stars_dump =
        markdown_core::dump::dump(&markdown_core::parse(&wide_stars_md), &wide_stars_md);
    assert_eq!(unsplit_stars_dump, prod_stars_dump);
    let mut star_cuts = vec![0usize];
    let mut pos = 1024usize;
    while pos < wide_stars_md.len() {
        star_cuts.push(pos);
        pos += 1024;
    }
    star_cuts.push(wide_stars_md.len());
    assert_cuts_match(
        &wide_stars_md,
        &star_cuts,
        &table,
        &unsplit_stars_dump,
        &unsplit_stars,
        "65536-asterisk",
    );

    // 2. 3,000-byte unbroken URL split across 120 pieces of 25 bytes.
    let url_tail = "a".repeat(2975);
    let wide_url_md = format!("see https://example.com/{url_tail}/(x) end");
    let unsplit_url = parse_with_kernel(&wide_url_md, &table);
    let unsplit_url_dump = markdown_core::dump::dump(&unsplit_url.root, &wide_url_md);
    let prod_url_dump =
        markdown_core::dump::dump(&markdown_core::parse(&wide_url_md), &wide_url_md);
    assert_eq!(unsplit_url_dump, prod_url_dump);
    let mut url_cuts = vec![0usize];
    let mut u_pos = 25usize;
    while u_pos < wide_url_md.len() {
        url_cuts.push(u_pos);
        u_pos += 25;
    }
    url_cuts.push(wide_url_md.len());
    assert_cuts_match(
        &wide_url_md,
        &url_cuts,
        &table,
        &unsplit_url_dump,
        &unsplit_url,
        "3000-byte-url",
    );

    // 3. O(log P) step_kept_bra_subtree & step_kept_delim_subtree on 512-piece loose-end-paragraph.
    let mut plain_md = String::new();
    let mut plain_cuts = vec![0usize];
    for _ in 0..512 {
        plain_md.push_str("plain words here ");
        plain_cuts.push(plain_md.len());
    }
    let plain_store = TextStore::from_text(&plain_md);
    let (plain_sa, _) =
        build_host_slice_ahead(&plain_store, &table, &plain_cuts, DefLookup::none());
    let mut bra_state = BraState::default();
    assert_eq!(
        plain_sa.step_kept_bra_subtree(0, plain_md.len(), &mut bra_state),
        Some(plain_md.len()),
        "vacant-stack step_kept_bra_subtree must skip all 512 plain pieces"
    );
    let mut delim_state = DelimState::default();
    assert_eq!(
        plain_sa.step_kept_delim_subtree(0, plain_md.len(), &mut delim_state),
        Some(plain_md.len()),
        "vacant-stack step_kept_delim_subtree must skip all 512 plain pieces"
    );

    // 4. Context-sensitive URL invalidation & sound non-over-invalidation across cross-piece `](u)`:
    //    - `[a` || `](u) https://a.com` (1 -> 0 open brackets: URL forms a Link!)
    //      Inserting `[` at BOF -> `[[a` (2 -> 1 open brackets: URL is suppressed!) MUST wake piece 1.
    //    - `[[a` || `](u) https://a.com` (2 -> 1 open brackets: URL is suppressed!)
    //      Deleting `[` at BOF -> `[a` (1 -> 0 open brackets: URL forms a Link!) MUST wake piece 1,
    //      whereas inserting `[` at BOF -> `[[[a` (3 -> 2 open brackets: URL stays suppressed!)
    //      soundly skips piece 1!
    let one_bra_url = "[a](u) https://a.com";
    let one_store = TextStore::from_text(one_bra_url);
    let (one_sa, _) = build_host_slice_ahead(
        &one_store,
        &table,
        &[0, 2, one_bra_url.len()],
        DefLookup::none(),
    );

    let nested_url = "[[a](u) https://a.com";
    let nested_store = TextStore::from_text(nested_url);
    let (nested_sa, _) = build_host_slice_ahead(
        &nested_store,
        &table,
        &[0, 3, nested_url.len()],
        DefLookup::none(),
    );

    let three_bra_url = "[[[a](u) https://a.com";
    let three_store = TextStore::from_text(three_bra_url);
    let (three_sa, _) = build_host_slice_ahead(
        &three_store,
        &table,
        &[0, 4, three_bra_url.len()],
        DefLookup::none(),
    );

    let (_, mut entry_one) = one_sa.load_bra_state(Bounds::new(2, one_bra_url.len()));
    let (_, mut entry_two) = nested_sa.load_bra_state(Bounds::new(3, nested_url.len()));
    let (_, mut entry_three) = three_sa.load_bra_state(Bounds::new(4, three_bra_url.len()));

    assert_eq!(
        one_sa.step_kept_bra_subtree(2, one_bra_url.len(), &mut entry_one.clone()),
        Some(one_bra_url.len()),
        "matching entry bra_count == 1 must skip piece 1"
    );
    assert_eq!(
        one_sa.step_kept_bra_subtree(2, one_bra_url.len(), &mut entry_two.clone()),
        None,
        "BOF `[` insert (1 -> 2 open brackets) must wake piece 1 when URL transitions Link -> suppressed"
    );
    assert_eq!(
        nested_sa.step_kept_bra_subtree(3, nested_url.len(), &mut entry_two),
        Some(nested_url.len()),
        "matching entry bra_count == 2 must skip piece 1"
    );
    assert_eq!(
        nested_sa.step_kept_bra_subtree(3, nested_url.len(), &mut entry_one),
        None,
        "BOF `[` delete (2 -> 1 open brackets) must wake piece 1 when URL transitions suppressed -> Link"
    );
    assert_eq!(
        nested_sa.step_kept_bra_subtree(3, nested_url.len(), &mut entry_three),
        Some(nested_url.len()),
        "BOF `[` insert (2 -> 3 open brackets) keeps URL inside open label and soundly skips piece 1"
    );

    let note_plus_link_url = "^[[a](u) https://a.com";
    let note_plus_link_store = TextStore::from_text(note_plus_link_url);
    let (note_plus_link_sa, _) = build_host_slice_ahead(
        &note_plus_link_store,
        &table,
        &[0, 4, note_plus_link_url.len()],
        DefLookup::none(),
    );
    let (_, mut entry_note_link) =
        note_plus_link_sa.load_bra_state(Bounds::new(4, note_plus_link_url.len()));
    assert_eq!(
        nested_sa.step_kept_bra_subtree(3, nested_url.len(), &mut entry_note_link),
        None,
        "replacing outer `[` with `^[` at depth 1 (even with bra_count == 2) must wake piece 1 when URL transitions suppressed -> Link"
    );

    // 5. Adversarial locality shapes under BOF `*` / `[` flips across multi-piece cuts:
    //    - deferred-closers-single: `*a [` + `b* ` * 128 (with and without trailing `]`)
    //    - deferred-closers-nested: `*a ` * 64 + `[ ` + `b* ` * 64
    //    - nested-cross-pairs: `**a\n` * 32 + `b**\n` * 32 and `[a\n` * 32 + `b]\n` * 32
    let mut def_one = String::from("*a [");
    let mut def_one_cuts = vec![0usize, def_one.len()];
    for _ in 0..128 {
        def_one.push_str("b* ");
        def_one_cuts.push(def_one.len());
    }
    let mut def_one_closed = def_one.clone();
    def_one_closed.push(']');
    let mut def_one_closed_cuts = def_one_cuts.clone();
    def_one_closed_cuts.push(def_one_closed.len());

    let mut def_nested = String::new();
    let mut def_nested_cuts = vec![0usize];
    for _ in 0..64 {
        def_nested.push_str("*a ");
        def_nested_cuts.push(def_nested.len());
    }
    def_nested.push_str("[ ");
    def_nested_cuts.push(def_nested.len());
    for _ in 0..64 {
        def_nested.push_str("b* ");
        def_nested_cuts.push(def_nested.len());
    }

    let mut cross_stars = String::new();
    let mut cross_stars_cuts = vec![0usize];
    for _ in 0..32 {
        cross_stars.push_str("**a\n");
        cross_stars_cuts.push(cross_stars.len());
    }
    for _ in 0..32 {
        cross_stars.push_str("b**\n");
        cross_stars_cuts.push(cross_stars.len());
    }

    let mut cross_bras = String::new();
    let mut cross_bras_cuts = vec![0usize];
    for _ in 0..32 {
        cross_bras.push_str("[a\n");
        cross_bras_cuts.push(cross_bras.len());
    }
    for _ in 0..32 {
        cross_bras.push_str("b](/u)\n");
        cross_bras_cuts.push(cross_bras.len());
    }

    for (shape_name, base_md, base_cuts) in [
        ("deferred-one-open", &def_one, &def_one_cuts),
        ("deferred-one-closed", &def_one_closed, &def_one_closed_cuts),
        ("deferred-nested", &def_nested, &def_nested_cuts),
        ("nested-cross-stars", &cross_stars, &cross_stars_cuts),
        ("nested-cross-bras", &cross_bras, &cross_bras_cuts),
    ] {
        let u = parse_with_kernel(base_md, &table);
        let u_dump = markdown_core::dump::dump(&u.root, base_md);
        assert_eq!(
            u_dump,
            markdown_core::dump::dump(&markdown_core::parse(base_md), base_md),
            "{shape_name} baseline vs prod"
        );
        assert_cuts_match(base_md, base_cuts, &table, &u_dump, &u, shape_name);

        for prefix in ["* ", "[ "] {
            let flipped = format!("{prefix}{base_md}");
            let mut flipped_cuts = Vec::with_capacity(base_cuts.len() + 1);
            flipped_cuts.push(0);
            for &c in base_cuts {
                if c > 0 {
                    flipped_cuts.push(c + prefix.len());
                }
            }
            let fu = parse_with_kernel(&flipped, &table);
            let fu_dump = markdown_core::dump::dump(&fu.root, &flipped);
            assert_eq!(
                fu_dump,
                markdown_core::dump::dump(&markdown_core::parse(&flipped), &flipped),
                "{shape_name} with BOF {prefix:?} vs prod"
            );
            assert_cuts_match(&flipped, &flipped_cuts, &table, &fu_dump, &fu, shape_name);
        }
    }
}

#[test]
fn all_fixtures_and_upstream_match_under_short_piece_cuts() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixtures_dir = manifest_dir.join("../../specs/fixtures");
    let table = core_phase_table();

    let mut names: Vec<String> = fs::read_dir(&fixtures_dir)
        .expect("expected fixtures directory")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.ends_with(".txt").then_some(name)
        })
        .collect();
    names.sort();

    let mut fixture_count = 0usize;
    for (file_idx, name) in names.iter().enumerate() {
        let text = fs::read_to_string(fixtures_dir.join(name)).expect("expected fixture file");
        for case in load_fixtures(&text) {
            fixture_count += 1;
            let unsplit = parse_with_kernel(&case.markdown, &table);
            let unsplit_dump = markdown_core::dump::dump(&unsplit.root, &case.markdown);
            assert_eq!(
                unsplit_dump, case.expected,
                "{name} example {} (line {}) unsplit mismatch",
                case.number, case.line
            );
            let seed = ((file_idx as u64) << 32) ^ (case.number as u64).wrapping_mul(0x9E37_79B9);
            let cuts = seeded_short_cuts(&case.markdown, seed);
            let label = format!("{name}#{}", case.number);
            assert_cuts_match(
                &case.markdown,
                &cuts,
                &table,
                &unsplit_dump,
                &unsplit,
                &label,
            );
        }
    }
    assert!(
        fixture_count >= 4199,
        "expected >= 4199 fixtures, ran {fixture_count}"
    );

    // Upstream CommonMark & GFM suites under core_phase_table + CommonMark profile mode.
    let mut upstream_count = 0usize;
    for (idx, rel) in [
        "../../specs/upstream/commonmark/spec.txt",
        "../../specs/upstream/gfm/spec.txt",
    ]
    .iter()
    .enumerate()
    {
        let text = fs::read_to_string(manifest_dir.join(rel)).expect("expected upstream spec");
        for case in load_upstream(&text) {
            upstream_count += 1;
            let unsplit = parse_with_kernel(&case.markdown, &table);
            let unsplit_dump = markdown_core::dump::dump(&unsplit.root, &case.markdown);
            let seed =
                (((idx + 100) as u64) << 32) ^ (case.number as u64).wrapping_mul(0x517C_C1B7);
            let cuts = seeded_short_cuts(&case.markdown, seed);
            let label = format!("{rel}#{}", case.number);
            assert_cuts_match(
                &case.markdown,
                &cuts,
                &table,
                &unsplit_dump,
                &unsplit,
                &label,
            );
        }
    }
    assert!(
        upstream_count >= 676,
        "expected >= 676 upstream cases, ran {upstream_count}"
    );

    let cm_table = commonmark_phase_table();
    let cm_text = fs::read_to_string(manifest_dir.join("../../specs/upstream/commonmark/spec.txt"))
        .expect("expected commonmark spec");
    let cm_profile = DialectProfile::commonmark();
    for case in load_upstream(&cm_text) {
        let base_cm = Session::open(&case.markdown, cm_profile.clone())
            .expect("cm session")
            .snapshot()
            .materialize_ast();
        let expected_dump = markdown_core::dump::dump(&base_cm, &case.markdown);
        let unsplit = parse_with_kernel(&case.markdown, &cm_table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, &case.markdown);
        assert_eq!(
            unsplit_dump, expected_dump,
            "CommonMark unsplit #{}",
            case.number
        );
        let cuts = seeded_short_cuts(
            &case.markdown,
            (case.number as u64).wrapping_mul(0x94D0_49BB),
        );
        let label = format!("commonmark-profile#{}", case.number);
        assert_cuts_match(
            &case.markdown,
            &cuts,
            &cm_table,
            &unsplit_dump,
            &unsplit,
            &label,
        );
    }
}

#[test]
fn unpaired_openers_and_dense_inline_shapes_hold() {
    let table = core_phase_table();
    let cases = [
        "[{*em*}",
        "![{*em*}",
        "[^x{*em*}",
        "^[x{*em*}",
        "^[{*em*}]",
        "^[www.example.com]",
        "[{\nhello\n}",
        "[{.cls}",
        "![{.cls}",
        "[a](b){.c}",
        "![a](b){.c}",
        "`a`{.c} [{*em*}",
        "<https://a.com>{.c} [{*em*}",
        "[[a]]{.c} [{*em*}",
        "  ```\n  ",
        "  ```\na\n  ",
        "> ```\n>",
        "> ```\n> a\n>",
        "- ```\n  ",
        "> <pre>\n>",
        "[ref]: /u\n\n[outer [@a [ref]]](v) [@a [ref]] [@a [p. 4]] [@a; [@b]]",
        "\\``x`",
        "\\``*x*`",
        "\\\\``*x*`",
        "```\\``x`",
        "- term\n\n  : x\n",
        "- term\n  : x\n\n  para\n",
        "- * a\n\n  + b\n",
        "-     code\n\n  para\n",
        "- [^1]: note\n\n  para\n",
        "$a\n\n$x$",
        "$`a\n\n$`x`$",
        "<!A\n\n<!B>",
        "[a]\n\n[a]: u)",
        "[a]\n\n[a]: u(v))",
        "[a]\n\n[a]: u(v)",
        "@{`a} `}",
        "@{`a}`}",
        "@{\\``a}`}",
        "@{<!--a} -->}",
        "@{<?a} ?>}",
        "@{<![CDATA[a} ]]>}",
        "@{<!A} >}",
        "[^[http://a.b]]",
        "![^[http://a.b]]",
        "[^^[http://a.b]]",
        "[^[http://a.b] http://c.d]",
        "[^[[http://a.b](u) http://c.d] http://e.f]",
        "[^[[http://a.b]]]",
        "a $$$$$$$$",
        "a $$$$$$$$x$",
        "$$$x$",
        "\\$$x$",
        "$$a\\$$$x$",
        "@{<1}@b>}",
        "@{<+a}@b-1.c>}",
        "@{<a@b}>}",
        "@{<https://a.b/c}d>}",
        "@{<b x=\"}\">}",
        "@{`a`{k=\"}\"}}",
        "@{<https://a.b>{k=\"}\"}}",
        "[a](!x)",
        "![a](!x)",
        "[!id]: /u\n\n[x][!id] ![y][!id]",
        "![@a]",
        "![a]{.c}",
        "[outer ![@a]](!u)",
        "[outer ![a]{.c}](!u)",
        "![^[x]](u)",
        "[r]: /u\n\n![^[x]][r]",
        "![^[x]]{.c}",
        "![^[http://a.b]](u)",
        "![^[[a](v)]](u)",
        "[^[[a](v)]](u)",
        "^[![a](u)]",
        "![x](/u \"a@b.cd\")",
        "[a@b.cd]: /u\n\n![x][a@b.cd]",
        "![a@b.cd](u@v.wx \"p@q.rs\")",
        "![![a@b.cd](d@e.fg) h@i.jk](l@m.no)",
        "~[@a ;@b]~",
        "~[@a]~",
        "~[@a;@b]~",
        "a^[@a; @b]^",
        "a^[@a;@b]^",
    ];

    for (idx, md) in cases.iter().enumerate() {
        let unsplit = parse_with_kernel(md, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, md);
        let ref_dump = markdown_core::dump::dump(&markdown_core::parse(md), md);
        assert_eq!(unsplit_dump, ref_dump, "unpaired/attr case #{idx}: {md:?}");

        let borders: Vec<usize> = md
            .char_indices()
            .map(|(i, _)| i)
            .filter(|&i| i > 0 && i < md.len())
            .collect();
        for &cut in &borders {
            let cuts = [0usize, cut, md.len()];
            assert_cuts_match(md, &cuts, &table, &unsplit_dump, &unsplit, md);
        }
    }

    for md in ["- * a\n\n  * b\n", "- * a\n\n  * b\n- c\n"] {
        let unsplit = parse_with_kernel(md, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, md);
        let borders: Vec<usize> = md
            .char_indices()
            .map(|(i, _)| i)
            .filter(|&i| i > 0 && i < md.len())
            .collect();
        for &cut in &borders {
            let cuts = [0usize, cut, md.len()];
            assert_cuts_match(md, &cuts, &table, &unsplit_dump, &unsplit, md);
        }
    }

    let dense_shapes: [(&str, String); 21] = [
        ("dense-inline-links", "[x](u) ".repeat(1_600)),
        ("dense-inline-directives", ":dir[x]{.c} ".repeat(1_600)),
        ("dense-code-attrs", "`x`{.c} ".repeat(1_600)),
        ("unclosed-html-decl", "<!A ".repeat(1_600)),
        (
            "nested-links",
            format!("{}a{}\n", "[".repeat(1_000), "](u)".repeat(1_000)),
        ),
        (
            "nested-brackets",
            format!("{}a{}\n", "[".repeat(2_000), "]".repeat(2_000)),
        ),
        (
            "nested-images",
            format!("{}a{}\n", "![".repeat(1_000), "](u)".repeat(1_000)),
        ),
        (
            "nested-keys",
            format!("{}@a{}\n", "[".repeat(2_000), "]".repeat(2_000)),
        ),
        (
            "nested-tails",
            format!("{}b{}\n", "@a [".repeat(1_000), "]".repeat(1_000)),
        ),
        (
            "nested-notes",
            format!("{}a{}\n", "^[".repeat(1_000), "]".repeat(1_000)),
        ),
        (
            "nested-spans",
            format!("{}a{}\n", "[".repeat(1_000), "]{.c}".repeat(1_000)),
        ),
        ("unclosed-dollars", "$a ".repeat(2_000)),
        (
            "contiguous-dollar-formulas",
            format!("a {}", "$".repeat(8_000)),
        ),
        ("unclosed-round-formulas", "\\\\(a ".repeat(2_000)),
        ("unclosed-square-formulas", "\\\\[a ".repeat(2_000)),
        ("unclosed-ticked-dollars", "$`a ".repeat(2_000)),
        (
            "shortcut-refs",
            format!("[a]: /u\n\n{}", "[a] ".repeat(1_600)),
        ),
        ("dense-cite-groups", "[@a] ".repeat(3_200)),
        ("dense-cite-tails", "@a [p. 1] ".repeat(2_000)),
        ("dense-cite-inner-tails", "[@a [p. 1]] ".repeat(2_000)),
        (
            "nested-cite-groups",
            format!("{}@b{}\n", "[@a; ".repeat(1_000), "]".repeat(1_000)),
        ),
    ];

    for (shape_name, doc) in &dense_shapes {
        let out = parse_with_kernel(doc, &table);
        let out_dump = markdown_core::dump::dump(&out.root, doc);
        let ref_dump = markdown_core::dump::dump(&markdown_core::parse(doc), doc);
        assert_eq!(out_dump, ref_dump, "dense shape {shape_name}");
    }
}

fn session_delims(snapshot: &Snapshot) -> Vec<(Bounds, MarkRole, MarkState)> {
    let mut out = Vec::new();
    for tile in 0..snapshot.tile_count() {
        for tok in snapshot.tile_tokens(tile).expect("expected tile tokens") {
            if let Class::Delimiter(mark) = tok.class {
                out.push((tok.bounds, mark.role, mark.state));
            }
        }
    }
    out
}

fn kernel_delims(out: &WalkOutput) -> Vec<(Bounds, MarkRole, MarkState)> {
    out.tokens
        .iter()
        .map(|tok| (tok.bounds, tok.role, tok.state))
        .collect()
}

fn step_cuts_of(markdown: &str, step: usize) -> Vec<usize> {
    let len = markdown.len();
    let mut cuts = vec![0usize];
    let mut pos = 0usize;
    while pos < len {
        let mut next = (pos + step).min(len);
        while next < len && !markdown.is_char_boundary(next) {
            next += 1;
        }
        cuts.push(next);
        pos = next;
    }
    if cuts.len() < 2 {
        cuts.push(len);
    }
    cuts
}

#[test]
fn wide_intra_line_block_and_inline_seams_match() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();

    // 1. `wide-table-body-pipe`: 240-column GFM table (~6 KB lines) split mid-row across 512 B & 127 B seams.
    let mut wide_table = String::new();
    for row in ["h", "-", "c", "d"] {
        for idx in 0..240 {
            if row == "-" {
                wide_table.push_str("| :-: ");
            } else {
                wide_table.push_str(&format!("| {row}{idx:05} *em* \\| "));
            }
        }
        wide_table.push_str("|\n");
    }

    // 2. `long-dest-line`: 400-segment inline link destination + reference definition destination/title.
    let mut wide_dest = String::from("lead\n\n[label](/path/");
    for idx in 0..400 {
        wide_dest.push_str(&format!("part_{idx:05}/"));
    }
    wide_dest.push_str("end \"title \\\"escaped\\\" &amp;\")\n\nafter\n");

    let mut wide_ref = String::from("use [wide-id] here\n\n[wide-id]: /path/");
    for idx in 0..500 {
        wide_ref.push_str(&format!("part_{idx:05}/"));
    }
    wide_ref.push_str("tail \"ref title &amp;\" {.ref_cls #ref_anc}\n");

    // 3. `long-attr-line`: 400-class attribute block on inline Span, ATX Heading, fenced CodeBlock, and DirectiveBlock.
    let mut attr_inner = String::new();
    for idx in 0..400 {
        attr_inner.push_str(&format!(".cls_{idx:05} "));
    }
    attr_inner.push_str("k=\"val &amp;\" #end");

    let wide_span_attr = format!("lead\n\n[span]{{{attr_inner}}}\n\nafter\n");
    let wide_atx_attr = format!("# Heading title {{{attr_inner}}}\n\nafter\n");
    let wide_fence_attr = format!("```rust {{{attr_inner}}}\nlet x = 1;\n```\n");
    let wide_box_attr = format!(":::note[Label]{{{attr_inner}}}\nbody\n:::\n");

    let cases: [(&str, &str); 7] = [
        ("wide-table-body-pipe", &wide_table),
        ("long-dest-line", &wide_dest),
        ("long-ref-def-line", &wide_ref),
        ("long-attr-line-span", &wide_span_attr),
        ("long-attr-line-atx", &wide_atx_attr),
        ("long-attr-line-fence", &wide_fence_attr),
        ("long-attr-line-directive", &wide_box_attr),
    ];

    for (shape_name, doc) in cases {
        let session = Session::open(doc, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), doc);

        let unsplit = parse_with_kernel(doc, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, doc);
        assert_eq!(
            unsplit_dump, session_dump,
            "{shape_name}: unsplit AST vs Session::open"
        );
        assert_eq!(
            kernel_delims(&unsplit),
            session_delims(&snap),
            "{shape_name}: unsplit delimiter tokens vs Session::open"
        );

        for step in [512usize, 127usize] {
            let cuts = step_cuts_of(doc, step);
            assert!(
                cuts.len() >= 10,
                "{shape_name}: expected >= 10 pieces at step {step}"
            );
            assert_cuts_match(doc, &cuts, &table, &unsplit_dump, &unsplit, shape_name);
        }
    }
}

#[test]
fn cross_piece_settled_prose_hosts_visit_local_pieces_alone() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();

    // Adversarial O(P * S) shapes with piece cuts at every char boundary:
    // 1. 8,000 cross-piece paragraphs across 24,000 single-char pieces.
    // 2. 2,000 cross-piece leaf directive labels containing trailing-space hard breaks.
    // 3. A short paragraph settled after a 4,096-piece blank line (`end_idx` far past `exit_at`).
    let doc_para = "a\n\n".repeat(8_000);
    let doc_mid = "::d[a  \n]\n\n".repeat(2_000);
    let doc_wide_blank = format!("a\n{}\nb\n", " ".repeat(4_096));

    for (case_name, doc) in [
        ("cross-piece-prose-8k", doc_para.as_str()),
        ("cross-piece-mid-host-2k", doc_mid.as_str()),
        ("distant-settlement-blank-4k", doc_wide_blank.as_str()),
    ] {
        let session = Session::open(doc, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), doc);

        let unsplit = parse_with_kernel(doc, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, doc);
        assert_eq!(
            unsplit_dump, session_dump,
            "{case_name}: unsplit AST vs Session::open"
        );
        assert_eq!(
            kernel_delims(&unsplit),
            session_delims(&snap),
            "{case_name}: unsplit delimiter tokens vs Session::open"
        );

        let cuts = char_cuts_of(doc);
        assert_cuts_match(doc, &cuts, &table, &unsplit_dump, &unsplit, case_name);
    }
}

#[test]
fn quoted_multiline_inline_hosts_scale_with_prefix_holes() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();

    // Adversarial container-prefix hole shapes (`O(H)` lines in a single `Paragraph` host):
    // 1. 4,000 quoted lines with inline code spans, links, and emphasis (`4,000` holes, `12,000` inline nodes).
    // 2. 1,000 nested quote+list lines where code spans straddle 2-container continuation holes.
    let doc_quoted = "> `x` [a](u) *e*\n".repeat(4_000);
    let doc_nested = "> - `x\n>   z` [k\n>   m](u)\n".repeat(1_000);

    for (case_name, doc, step) in [
        ("quoted-multiline-4k", doc_quoted.as_str(), 127usize),
        ("nested-hole-straddle-1k", doc_nested.as_str(), 97usize),
    ] {
        let session = Session::open(doc, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), doc);

        let unsplit = parse_with_kernel(doc, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, doc);
        assert_eq!(
            unsplit_dump, session_dump,
            "{case_name}: unsplit AST vs Session::open"
        );
        assert_eq!(
            kernel_delims(&unsplit),
            session_delims(&snap),
            "{case_name}: unsplit delimiter tokens vs Session::open"
        );

        let cuts = step_cuts_of(doc, step);
        assert_cuts_match(doc, &cuts, &table, &unsplit_dump, &unsplit, case_name);
    }
}

#[test]
fn consecutive_reference_defs_with_titles_and_attrs_scale() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();

    // Adversarial consecutive `Phase::ContentDef` runs followed by trailing prose:
    // 1. 3,000 top-level definitions with titles and attributes (`[k]: u "t" {.c}`).
    // 2. 3,000 container-quoted definitions with titles, attributes, and 3,000 prefix holes.
    let mut doc_defs = String::new();
    let mut doc_quoted_defs = String::new();
    for idx in 0..3_000usize {
        doc_defs.push_str(&format!("[k{idx}]: /u{idx} \"t{idx}\" {{.c{idx}}}\n"));
        doc_quoted_defs.push_str(&format!("> [k{idx}]: /u{idx} \"t{idx}\" {{.c{idx}}}\n"));
    }
    doc_defs.push_str("tail [k0] [k2999]\n");
    doc_quoted_defs.push_str("> tail [k0] [k2999]\n");

    for (case_name, doc, step) in [
        ("consecutive-ref-defs-3k", doc_defs.as_str(), 197usize),
        (
            "quoted-consecutive-ref-defs-3k",
            doc_quoted_defs.as_str(),
            197usize,
        ),
    ] {
        let session = Session::open(doc, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), doc);

        let unsplit = parse_with_kernel(doc, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, doc);
        assert_eq!(
            unsplit_dump, session_dump,
            "{case_name}: unsplit AST vs Session::open"
        );
        assert_eq!(
            kernel_delims(&unsplit),
            session_delims(&snap),
            "{case_name}: unsplit delimiter tokens vs Session::open"
        );

        let cuts = step_cuts_of(doc, step);
        assert_cuts_match(doc, &cuts, &table, &unsplit_dump, &unsplit, case_name);
    }
}

#[test]
fn citation_transparent_delim_brackets_hold_across_seams() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();
    let cases = [
        "[see [*]* @doe]",
        "[@a [*]*; @b]",
        "[see ![*]* @doe]",
        "[@a ![*]*; @b]",
        "[see ^[*]* @doe]",
        "[see *[* ] @doe]",
        "[see *[* @x] @doe]",
        "[see **[~~]~~** @doe]",
        "[see [*`]`* b] @doe]",
        "[see [*`]`* @x] @doe]",
        "[see [*\\]* @x] @doe]",
        "[see [*&#93;* @x] @doe]",
        "[see [*<a x=\"]\">* @x] @doe]",
    ];

    for md in cases {
        let session = Session::open(md, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), md);

        let unsplit = parse_with_kernel(md, &table);
        let unsplit_dump = markdown_core::dump::dump(&unsplit.root, md);
        assert_eq!(
            unsplit_dump, session_dump,
            "citation transparent bracket AST vs Session::open: {md:?}"
        );
        assert_eq!(
            kernel_delims(&unsplit),
            session_delims(&snap),
            "citation transparent bracket delims vs Session::open: {md:?}"
        );

        let borders: Vec<usize> = md
            .char_indices()
            .map(|(i, _)| i)
            .filter(|&i| i > 0 && i < md.len())
            .collect();
        for (i, &c1) in borders.iter().enumerate() {
            assert_cuts_match(md, &[0, c1, md.len()], &table, &unsplit_dump, &unsplit, md);
            for &c2 in &borders[i + 1..] {
                assert_cuts_match(
                    md,
                    &[0, c1, c2, md.len()],
                    &table,
                    &unsplit_dump,
                    &unsplit,
                    md,
                );
            }
        }
    }
}

#[test]
fn citations_with_nested_links_scale() {
    let table = core_phase_table();
    let core_profile = DialectProfile::core();

    let doc_16k = "[@a [x](u)] ".repeat(16_000);
    let session = Session::open(&doc_16k, core_profile.clone()).expect("core session");
    let snap = session.snapshot();
    let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), &doc_16k);

    let unsplit = parse_with_kernel(&doc_16k, &table);
    let unsplit_dump = markdown_core::dump::dump(&unsplit.root, &doc_16k);
    assert_eq!(
        unsplit_dump, session_dump,
        "citations-with-links-16k: unsplit AST vs Session::open"
    );
    assert_eq!(
        kernel_delims(&unsplit),
        session_delims(&snap),
        "citations-with-links-16k: unsplit delimiter tokens vs Session::open"
    );

    let doc_2k = "[@a [x](u)] ".repeat(2_000);
    let session_2k = Session::open(&doc_2k, core_profile).expect("core session");
    let snap_2k = session_2k.snapshot();
    let session_2k_dump = markdown_core::dump::dump(&snap_2k.materialize_ast(), &doc_2k);
    let unsplit_2k = parse_with_kernel(&doc_2k, &table);
    let unsplit_2k_dump = markdown_core::dump::dump(&unsplit_2k.root, &doc_2k);
    assert_eq!(unsplit_2k_dump, session_2k_dump);
    let cuts = step_cuts_of(&doc_2k, 197);
    assert_cuts_match(
        &doc_2k,
        &cuts,
        &table,
        &unsplit_2k_dump,
        &unsplit_2k,
        "citations-with-links-2k",
    );
}

fn catalan_peer_folds(
    items: &[markdown_core::session::scope::Peers],
) -> Vec<markdown_core::session::scope::Peers> {
    use markdown_core::sum::View;
    if items.len() == 1 {
        return vec![items[0]];
    }
    let mut out = Vec::new();
    for cut in 1..items.len() {
        let left_part = catalan_peer_folds(&items[..cut]);
        let right_part = catalan_peer_folds(&items[cut..]);
        for l_val in &left_part {
            for r_val in &right_part {
                out.push(<markdown_core::session::scope::Peers as View<
                    markdown_core::session::scope::TileStats,
                >>::then(l_val, r_val));
            }
        }
    }
    out
}

#[test]
fn peers_and_blocks_catalan_and_split_blank_laws_hold() {
    use markdown_core::session::scope::{
        Balance, Blocks, BodyRun, DefRun, LeftBorder, Peers, RightBorder, ScopeStats,
        TileSpanStats, TileStats,
    };
    use markdown_core::session::Edit;
    use markdown_core::sum::View;

    // 1. Balance and TileSpanStats monoid laws.
    let balances = [
        Balance::default(),
        Balance {
            closes: 0,
            opens: 1,
        },
        Balance {
            closes: 1,
            opens: 0,
        },
        Balance {
            closes: 1,
            opens: 1,
        },
        Balance {
            closes: 0,
            opens: 2,
        },
        Balance {
            closes: 2,
            opens: 0,
        },
        Balance {
            closes: 2,
            opens: 1,
        },
        Balance {
            closes: 1,
            opens: 2,
        },
    ];
    for a in &balances {
        assert_eq!(Balance::default().combine(*a), *a);
        assert_eq!(a.combine(Balance::default()), *a);
        for b in &balances {
            for c in &balances {
                assert_eq!(a.combine(*b).combine(*c), a.combine(b.combine(*c)));
            }
        }
    }

    let tile_spans = [
        TileSpanStats::default(),
        TileSpanStats::of_piece(0, true),
        TileSpanStats::of_piece(0, false),
        TileSpanStats::of_piece(1, false),
        TileSpanStats::of_piece(1, true),
        TileSpanStats::of_piece(-1, true),
        TileSpanStats::of_piece(-1, false),
        TileSpanStats::of_piece(2, false),
        TileSpanStats::of_piece(-2, true),
    ];
    for a in &tile_spans {
        assert_eq!(TileSpanStats::default().combine(*a), *a);
        assert_eq!(a.combine(TileSpanStats::default()), *a);
        for b in &tile_spans {
            for c in &tile_spans {
                assert_eq!(a.combine(*b).combine(*c), a.combine(b.combine(*c)));
            }
        }
    }

    let bodies = [
        BodyRun::default(),
        BodyRun::blank(),
        BodyRun::block(
            LeftBorder::Plain,
            RightBorder::Plain {
                accepts_anchor: true,
            },
        ),
        BodyRun::block(
            LeftBorder::List { marker: b'-' },
            RightBorder::List { marker: b'-' },
        ),
        BodyRun::block(LeftBorder::DefTerm, RightBorder::Defs),
        BodyRun::block(LeftBorder::DefBody, RightBorder::Defs),
        BodyRun::block(
            LeftBorder::Plain,
            RightBorder::Plain {
                accepts_anchor: true,
            },
        )
        .then(BodyRun::blank()),
    ];
    for a in &bodies {
        assert_eq!(BodyRun::default().then(*a), *a);
        assert_eq!(a.then(BodyRun::default()), *a);
        for b in &bodies {
            for c in &bodies {
                assert_eq!(a.then(*b).then(*c), a.then(b.then(*c)));
            }
        }
    }

    // 2. Representative single-piece Peers across list items, lazy lines, split vs absorbed
    //    blanks, nested containers, explicit `:::` fence barriers, quote barriers, and `#id#`.
    let p_list_open = Peers {
        live: true,
        has_pieces: true,
        bytes: 4,
        balance: Balance {
            closes: 0,
            opens: 1,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::List { marker: b'-' },
            last: RightBorder::List { marker: b'-' },
            first_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            open_least_end: Some(4),
            clear_to_least: true,
            clear_to_inner: true,
            tail_body: BodyRun::block(
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            ),
            outer_body: BodyRun::block(
                LeftBorder::List { marker: b'-' },
                RightBorder::List { marker: b'-' },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_cont_line = Peers {
        live: true,
        has_pieces: true,
        bytes: 4,
        balance: Balance {
            closes: 0,
            opens: 0,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::LeafLines,
            last: RightBorder::Plain {
                accepts_anchor: true,
            },
            first_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            clear_to_least: true,
            clear_to_inner: true,
            outer_body: BodyRun::block(
                LeftBorder::LeafLines,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_cont_with_blank = Peers {
        live: true,
        has_pieces: true,
        bytes: 5,
        balance: Balance {
            closes: 0,
            opens: 0,
        },
        last_tail_quotes: Some(0),
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::LeafLines,
            last: RightBorder::Plain {
                accepts_anchor: true,
            },
            first_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            blank_no_eol: Some(4),
            tail_blank: true,
            clear_to_least: true,
            clear_to_inner: true,
            outer_body: BodyRun::block(
                LeftBorder::LeafLines,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            )
            .then(BodyRun::blank()),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_lone_blank = Peers {
        live: true,
        has_pieces: true,
        bytes: 1,
        balance: Balance {
            closes: 0,
            opens: 0,
        },
        last_tail_quotes: Some(0),
        first_anchor_end: None,
        scope: ScopeStats {
            blank_no_eol: Some(0),
            tail_blank: true,
            lead_blank: true,
            clear_to_least: true,
            clear_to_inner: true,
            all_blank: true,
            outer_body: BodyRun::blank(),
            ..ScopeStats::default()
        },
    };

    let p_next_item = Peers {
        live: true,
        has_pieces: true,
        bytes: 4,
        balance: Balance {
            closes: 1,
            opens: 1,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::List { marker: b'-' },
            last: RightBorder::List { marker: b'-' },
            first_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            open_least_end: Some(4),
            clear_to_least: true,
            clear_to_inner: true,
            tail_body: BodyRun::block(
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            ),
            outer_body: BodyRun::block(
                LeftBorder::List { marker: b'-' },
                RightBorder::List { marker: b'-' },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_anchor_after_item = Peers {
        live: true,
        has_pieces: true,
        bytes: 5,
        balance: Balance {
            closes: 1,
            opens: 0,
        },
        last_tail_quotes: None,
        first_anchor_end: Some(4),
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::Anchor {
                quotes: 0,
                blank: None,
            },
            last: RightBorder::Plain {
                accepts_anchor: false,
            },
            first_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            clear_to_least: true,
            clear_to_inner: true,
            outer_body: BodyRun::block(
                LeftBorder::Anchor {
                    quotes: 0,
                    blank: None,
                },
                RightBorder::Plain {
                    accepts_anchor: false,
                },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_nested_open = Peers {
        live: true,
        has_pieces: true,
        bytes: 6,
        balance: Balance {
            closes: 0,
            opens: 2,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::List { marker: b'-' },
            last: RightBorder::List { marker: b'-' },
            first_end: Some(6),
            end: Some(6),
            content_end: Some(6),
            open_least_end: Some(6),
            clear_to_least: true,
            clear_to_inner: true,
            tail_body: BodyRun::block(
                LeftBorder::List { marker: b'*' },
                RightBorder::List { marker: b'*' },
            ),
            outer_body: BodyRun::block(
                LeftBorder::List { marker: b'-' },
                RightBorder::List { marker: b'-' },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_dedent_one = Peers {
        live: true,
        has_pieces: true,
        bytes: 7,
        balance: Balance {
            closes: 1,
            opens: 0,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::Plain,
            last: RightBorder::Plain {
                accepts_anchor: true,
            },
            first_end: Some(6),
            end: Some(6),
            content_end: Some(6),
            clear_to_least: true,
            clear_to_inner: true,
            outer_body: BodyRun::block(
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    let p_fence_close = Peers {
        live: true,
        has_pieces: true,
        bytes: 4,
        balance: Balance {
            closes: 1,
            opens: 0,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            first_end: Some(4),
            lead_close_end: Some(4),
            end: Some(4),
            content_end: Some(4),
            end_leads: true,
            clear_to_least: false,
            clear_to_inner: true,
            sealed: true,
            ..ScopeStats::default()
        },
    };

    let p_dedent_two = Peers {
        live: true,
        has_pieces: true,
        bytes: 6,
        balance: Balance {
            closes: 2,
            opens: 0,
        },
        last_tail_quotes: None,
        first_anchor_end: None,
        scope: ScopeStats {
            blocks: 1,
            first: LeftBorder::Plain,
            last: RightBorder::Plain {
                accepts_anchor: true,
            },
            first_end: Some(5),
            end: Some(5),
            content_end: Some(5),
            clear_to_least: true,
            clear_to_inner: true,
            outer_body: BodyRun::block(
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: true,
                },
            ),
            defs: DefRun {
                terms: 0,
                bodies: 0,
                others: 1,
            },
            ..ScopeStats::default()
        },
    };

    // Split-piece homomorphism: `p_cont_with_blank` == `p_cont_line · p_lone_blank`,
    // and across an entire list `[p_list_open, p_cont_line, p_lone_blank, p_next_item, p_anchor_after_item]`
    // all 14 Catalan B-tree groupings agree AND match the fused-blank sequence!
    let split_pair = <Peers as View<TileStats>>::then(&p_cont_line, &p_lone_blank);
    assert_eq!(split_pair, p_cont_with_blank);

    let seq_split = [
        p_list_open,
        p_cont_line,
        p_lone_blank,
        p_next_item,
        p_anchor_after_item,
    ];
    let folds_split = catalan_peer_folds(&seq_split);
    assert_eq!(folds_split.len(), 14);
    for alt_res in &folds_split[1..] {
        assert_eq!(alt_res, &folds_split[0]);
    }
    assert!(folds_split[0].scope.loose);
    // No blank line between `p_next_item` and `p_anchor_after_item`, so `#id#` does not attach.
    assert!(!folds_split[0].scope.anchored);

    let seq_fused = [
        p_list_open,
        p_cont_with_blank,
        p_next_item,
        p_anchor_after_item,
    ];
    let folds_fused = catalan_peer_folds(&seq_fused);
    assert_eq!(folds_fused.len(), 5);
    for alt_res in &folds_fused {
        assert_eq!(alt_res, &folds_split[0]);
    }

    // With a blank line after `p_next_item`, `#id#` attaches across all 14 Catalan 5-piece trees.
    let seq_loose_anchored = [
        p_list_open,
        p_cont_with_blank,
        p_next_item,
        p_lone_blank,
        p_anchor_after_item,
    ];
    let folds_loose_anchored = catalan_peer_folds(&seq_loose_anchored);
    assert_eq!(folds_loose_anchored.len(), 14);
    for alt_res in &folds_loose_anchored {
        assert_eq!(alt_res, &folds_loose_anchored[0]);
        assert!(alt_res.scope.loose);
        assert!(alt_res.scope.anchored);
    }

    // Tight list with trailing `#id#` anchor across a blank line stays `!loose` (`tight == true`)
    // across all 5 Catalan 4-piece B-tree groupings!
    let seq_tight_anchored = [p_list_open, p_cont_line, p_lone_blank, p_anchor_after_item];
    let folds_tight_anchored = catalan_peer_folds(&seq_tight_anchored);
    assert_eq!(folds_tight_anchored.len(), 5);
    for alt_res in &folds_tight_anchored {
        assert_eq!(alt_res, &folds_tight_anchored[0]);
        assert!(!alt_res.scope.loose);
        assert!(alt_res.scope.anchored);
    }

    // Nested list blank propagation vs explicit fence barrier across all 14 Catalan 5-piece trees.
    let seq_nested_loose = [
        p_nested_open,
        p_cont_line,
        p_lone_blank,
        p_dedent_one,
        p_dedent_one,
    ];
    let folds_nested_loose = catalan_peer_folds(&seq_nested_loose);
    assert_eq!(folds_nested_loose.len(), 14);
    for alt_res in &folds_nested_loose {
        assert_eq!(alt_res, &folds_nested_loose[0]);
        assert!(alt_res.scope.loose);
    }

    let seq_fenced_tight = [
        p_nested_open,
        p_lone_blank,
        p_fence_close,
        p_dedent_one,
        p_dedent_one,
    ];
    let folds_fenced_tight = catalan_peer_folds(&seq_fenced_tight);
    assert_eq!(folds_fenced_tight.len(), 14);
    for alt_res in &folds_fenced_tight {
        assert_eq!(alt_res, &folds_fenced_tight[0]);
        assert!(!alt_res.scope.loose);
    }

    let seq_double_drop = [
        p_nested_open,
        p_cont_line,
        p_lone_blank,
        p_dedent_two,
        p_next_item,
    ];
    let folds_double_drop = catalan_peer_folds(&seq_double_drop);
    assert_eq!(folds_double_drop.len(), 14);
    for alt_res in &folds_double_drop {
        assert_eq!(alt_res, &folds_double_drop[0]);
        assert!(alt_res.scope.loose);
    }

    // Blocks monoid associativity across all sample triples.
    let block_samples = [
        Blocks::default(),
        Blocks {
            live: true,
            has_pieces: true,
            balance: Balance {
                closes: 0,
                opens: 1,
            },
            last_tail_quotes: None,
            nodes: 1,
            first: LeftBorder::List { marker: b'-' },
            last: RightBorder::List { marker: b'-' },
        },
        Blocks {
            live: true,
            has_pieces: true,
            balance: Balance {
                closes: 0,
                opens: 0,
            },
            last_tail_quotes: Some(0),
            nodes: 0,
            first: LeftBorder::Vacant,
            last: RightBorder::Vacant,
        },
        Blocks {
            live: true,
            has_pieces: true,
            balance: Balance {
                closes: 1,
                opens: 1,
            },
            last_tail_quotes: None,
            nodes: 1,
            first: LeftBorder::List { marker: b'-' },
            last: RightBorder::List { marker: b'-' },
        },
        Blocks {
            live: true,
            has_pieces: true,
            balance: Balance {
                closes: 1,
                opens: 0,
            },
            last_tail_quotes: None,
            nodes: 1,
            first: LeftBorder::Anchor {
                quotes: 0,
                blank: None,
            },
            last: RightBorder::Plain {
                accepts_anchor: false,
            },
        },
    ];
    for a in &block_samples {
        assert_eq!(<Blocks as View<TileStats>>::then(&Blocks::default(), a), *a);
        assert_eq!(<Blocks as View<TileStats>>::then(a, &Blocks::default()), *a);
        for b in &block_samples {
            let ab = <Blocks as View<TileStats>>::then(a, b);
            for c in &block_samples {
                let ab_c = <Blocks as View<TileStats>>::then(&ab, c);
                let bc = <Blocks as View<TileStats>>::then(b, c);
                let a_bc = <Blocks as View<TileStats>>::then(a, &bc);
                assert_eq!(ab_c, a_bc);
            }
        }
    }

    // End-to-end Session incremental edit producing split blank pieces inside/around lists & anchors.
    let mut session =
        Session::open("- a\nc[*\n- b\n\n#list#\n", DialectProfile::core()).expect("core session");
    let (snap1, _) = session
        .submit_edits(session.revision(), &[Edit::insert(8, "\n")])
        .expect("insert blank line");
    let fresh1 = Session::open(&snap1.text(), DialectProfile::core())
        .expect("fresh session")
        .snapshot();
    assert_eq!(snap1.materialize_ast(), fresh1.materialize_ast());
    for tile in 0..snap1.tile_count() {
        assert_eq!(snap1.tile_nodes(tile), fresh1.tile_nodes(tile));
        assert_eq!(snap1.tile_tokens(tile), fresh1.tile_tokens(tile));
    }
    let (snap2, _) = session
        .submit_edits(session.revision(), &[Edit::delete(8, 9)])
        .expect("delete blank line");
    let fresh2 = Session::open(&snap2.text(), DialectProfile::core())
        .expect("fresh session")
        .snapshot();
    assert_eq!(snap2.materialize_ast(), fresh2.materialize_ast());
    for tile in 0..snap2.tile_count() {
        assert_eq!(snap2.tile_nodes(tile), fresh2.tile_nodes(tile));
        assert_eq!(snap2.tile_tokens(tile), fresh2.tile_tokens(tile));
    }
}

#[test]
fn short_piece_citation_nested_brackets_settle_across_edits() {
    use markdown_core::session::driver::FaultSwitch;
    use markdown_core::session::{parse_oneshot, Edit, Unit};

    let switches = FaultSwitch {
        row_tile: Some((2, 16)),
        prose_span: Some(4),
        window: Some(24),
        ..FaultSwitch::default()
    };

    for src in [
        "@a[x] [@a[x]] [@a[x]][r]\n\n[x]: /x\n[r]: /r\n",
        "[[[[ [@a [x]] @b [x]\n\n[x]: /x\n",
        "[@a [x]] @b       [p. 4]\n\n[x]: /x\n",
    ] {
        let split = src.len() / 2;
        let mut session = Session::open_with_switches(
            &src[..split],
            DialectProfile::core(),
            Unit::Utf8,
            switches,
        )
        .expect("open");
        let rev0 = session.snapshot().revision();
        let (snap1, _) = session
            .submit_edits(rev0, &[Edit::insert(split, &src[split..])])
            .expect("append second half");
        assert_eq!(snap1.materialize_ast(), parse_oneshot(src));

        let (snap2, _) = session
            .submit_edits(snap1.revision(), &[Edit::insert(split, "\n\nprobe\n\n")])
            .expect("insert perturbation");
        let mut_text = snap2.text();
        assert_eq!(snap2.materialize_ast(), parse_oneshot(&mut_text));

        let (snap3, _) = session
            .submit_edits(
                snap2.revision(),
                &[Edit::delete(split, split + "\n\nprobe\n\n".len())],
            )
            .expect("undo perturbation");
        assert_eq!(snap3.materialize_ast(), parse_oneshot(src));
    }

    // Fusable `@author` edit propagating across a pure-whitespace piece into `[p. 4]`.
    let doc = "@a          [p. 4]\n";
    let mut session =
        Session::open_with_switches(doc, DialectProfile::core(), Unit::Utf8, switches)
            .expect("open");
    let (after, _) = session
        .submit_edits(session.revision(), &[Edit::insert(2, "b")])
        .expect("rename author");
    let next_text = after.text();
    assert_eq!(after.materialize_ast(), parse_oneshot(&next_text));
}
