//! End-to-end release benchmark across all 6 required document shapes (Spec §7.2.F).
//!
//! Compares `markdown_core_oracle::baseline_parse` (isolated pre-rewrite batch parser),
//! `markdown_core::parse` (unified new full parse), and `Session::submit_edits`
//! (incremental edit transaction) over 120 edits per shape, reporting p50/p95 latencies,
//! average work counters, RSS memory, and enforcing the 10k-short-paragraph hard gate
//! (`incremental p95 <= 20%` of `new_full p95`).

use markdown_core::session::{DialectProfile, Edit, Session};
use markdown_core_oracle::baseline_parse;
use std::fs;
use std::hint::black_box;
use std::time::Instant;

const EDIT_STEPS: usize = 120;

struct BenchStats {
    label: &'static str,
    doc_bytes: usize,
    prior_p50_us: f64,
    prior_p95_us: f64,
    full_p50_us: f64,
    full_p95_us: f64,
    inc_p50_us: f64,
    inc_p95_us: f64,
    inc_mat_p50_us: f64,
    inc_mat_p95_us: f64,
    mean_scanned_bytes: usize,
    mean_block_lines: usize,
    mean_inline_hosts: usize,
    mean_reused_blocks: usize,
    mean_remote_hosts: usize,
    rss_kb: usize,
}

fn percentile_us(samples_ns: &mut [u128], pct: usize) -> f64 {
    samples_ns.sort_unstable();
    if samples_ns.is_empty() {
        return 0.0;
    }
    let idx = ((samples_ns.len() - 1) * pct) / 100;
    (samples_ns[idx] as f64) / 1_000.0
}

fn current_rss_kb() -> usize {
    let Ok(raw) = fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let mut parts = raw.split_whitespace();
    let _total = parts.next();
    let resident_pages: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    resident_pages * 4
}

fn measure_full_runs(docs: &[String], full_sample_limit: usize) -> (f64, f64, f64, f64) {
    let stride = (docs.len() / full_sample_limit.max(1)).max(1);
    let mut prior_ns = Vec::new();
    let mut new_full_ns = Vec::new();

    for (idx, doc) in docs.iter().enumerate() {
        if idx % stride != 0 {
            continue;
        }
        let t0 = Instant::now();
        drop(black_box(baseline_parse(black_box(doc))));
        prior_ns.push(t0.elapsed().as_nanos());

        let t1 = Instant::now();
        drop(black_box(markdown_core::parse(black_box(doc))));
        new_full_ns.push(t1.elapsed().as_nanos());
    }

    (
        percentile_us(&mut prior_ns, 50),
        percentile_us(&mut prior_ns, 95),
        percentile_us(&mut new_full_ns, 50),
        percentile_us(&mut new_full_ns, 95),
    )
}

fn run_shape<F>(
    label: &'static str,
    initial: &str,
    full_samples: usize,
    mut make_edit: F,
) -> BenchStats
where
    F: FnMut(usize, &Session) -> Edit,
{
    let mut session = Session::open(initial, DialectProfile::core()).expect("open bench session");
    let mut inc_ns = Vec::with_capacity(EDIT_STEPS);
    let mut inc_mat_ns = Vec::with_capacity(EDIT_STEPS);
    let mut docs = Vec::with_capacity(EDIT_STEPS);

    let mut sum_scanned = 0usize;
    let mut sum_lines = 0usize;
    let mut sum_hosts = 0usize;
    let mut sum_reused = 0usize;
    let mut sum_remote = 0usize;

    // Warmup 5 edits with distinct step numbers
    for w in 0..5 {
        let ed = make_edit(w + 9_000, &session);
        let rev = session.snapshot().revision();
        session.submit_edits(rev, &[ed]).expect("warmup edit");
    }

    for step in 0..EDIT_STEPS {
        let ed = make_edit(step, &session);
        let rev = session.snapshot().revision();

        let t0 = Instant::now();
        let (snap, diff) = session
            .submit_edits(rev, black_box(std::slice::from_ref(&ed)))
            .expect("bench edit");
        let dt_inc = t0.elapsed().as_nanos();
        black_box(&diff);

        let t1 = Instant::now();
        let ast = snap.materialize_ast();
        let dt_mat = t1.elapsed().as_nanos();
        drop(black_box(ast));

        inc_ns.push(dt_inc);
        inc_mat_ns.push(dt_inc + dt_mat);

        let c = snap.counters();
        sum_scanned += c.scanned_bytes;
        sum_lines += c.block_lines;
        sum_hosts += c.inline_hosts;
        sum_reused += c.reused_blocks;
        sum_remote += c.remote_hosts;

        docs.push(snap.text());
    }

    let rss_kb = current_rss_kb();
    let doc_bytes = session.snapshot().len_bytes();
    let (prior_p50_us, prior_p95_us, full_p50_us, full_p95_us) =
        measure_full_runs(&docs, full_samples);

    BenchStats {
        label,
        doc_bytes,
        prior_p50_us,
        prior_p95_us,
        full_p50_us,
        full_p95_us,
        inc_p50_us: percentile_us(&mut inc_ns, 50),
        inc_p95_us: percentile_us(&mut inc_ns, 95),
        inc_mat_p50_us: percentile_us(&mut inc_mat_ns, 50),
        inc_mat_p95_us: percentile_us(&mut inc_mat_ns, 95),
        mean_scanned_bytes: (sum_scanned + EDIT_STEPS / 2) / EDIT_STEPS,
        mean_block_lines: (sum_lines + EDIT_STEPS / 2) / EDIT_STEPS,
        mean_inline_hosts: (sum_hosts + EDIT_STEPS / 2) / EDIT_STEPS,
        mean_reused_blocks: (sum_reused + EDIT_STEPS / 2) / EDIT_STEPS,
        mean_remote_hosts: (sum_remote + EDIT_STEPS / 2) / EDIT_STEPS,
        rss_kb,
    }
}

fn main() {
    // Shape 1: 10,000 independent short paragraphs (<80 bytes each)
    let mut short_10k = String::with_capacity(10_000 * 52);
    for i in 0..10_000usize {
        if i > 0 {
            short_10k.push_str("\n\n");
        }
        short_10k.push_str(&format!(
            "Paragraph {i:05} holds plain deterministic words."
        ));
    }
    let s1 = run_shape("10k-short-paragraphs", &short_10k, 30, |step, sess| {
        let snap = sess.snapshot();
        let idx = match step % 3 {
            0 => 5,
            1 => 5_000 + (step % 50),
            _ => 9_990 - (step % 10),
        };
        let b = snap.block_bounds_at(idx).expect("para bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("Paragraph {idx:05} updated at step {step:03}."),
        )
    });

    // Shape 2: Realistic mixed long note (~1,500 blocks)
    let mut mixed_doc = String::from("---\ntitle: Architecture Note\n---\n\n");
    for i in 0..300usize {
        mixed_doc.push_str(&format!(
            "## Section {i:03} {{#sec-{i}}}\n\n> [!note] Tip {i}\n> Cross-link [[Topic-{i}]] with $x_{i} + 1$ and [doc-ref].\n\n- [x] Done {i}\n- [ ] Open {i} with ==highlight==\n\n| Key | Val |\n| --- | --- |\n| `k{i}` | {i} |\n\n"
        ));
    }
    mixed_doc.push_str("[doc-ref]: /specs/overview\n");
    let s2 = run_shape("mixed-notes", &mixed_doc, 40, |step, sess| {
        let snap = sess.snapshot();
        let idx = 10 + ((step * 7) % 900);
        let b = snap.block_bounds_at(idx).expect("mixed bounds");
        Edit::insert(b.end, " *ok*")
    });

    // Shape 3: Single wide paragraph (~25 KB, expected inline-host worst case)
    let wide_para = "alpha beta *em* `code` ".repeat(1_100);
    let s3 = run_shape("wide-paragraph", &wide_para, 60, |step, sess| {
        let len = sess.snapshot().len_bytes();
        let pos = (len / 2).min(len.saturating_sub(4));
        if step % 2 == 0 {
            Edit::insert(pos, "x")
        } else {
            Edit::delete(pos, pos + 1)
        }
    });

    // Shape 4: Unclosed/toggled fence over 1,500 lines (expected block-tail worst case)
    let fenced_doc = format!(
        "```rust\n{}```\n\nTrailing paragraph.\n",
        "let v = 1;\n".repeat(1_500)
    );
    let s4 = run_shape("toggled-fence", &fenced_doc, 40, |step, sess| {
        let txt = sess.snapshot().text();
        if step % 2 == 0 {
            let close_pos = txt.rfind("```").expect("closing fence");
            Edit::delete(close_pos, close_pos + 3)
        } else {
            let tail_pos = txt.rfind("\n\nTrailing").expect("trailing pos");
            Edit::insert(tail_pos, "```")
        }
    });

    // Shape 5: Remote definition URL update in a 2,000-paragraph document (1 consumer)
    let mut remote_doc = String::from("Lead paragraph uses [target-id].\n\n");
    for i in 0..2_000usize {
        remote_doc.push_str(&format!("Filler paragraph {i:04} without links.\n\n"));
    }
    remote_doc.push_str("[target-id]: /v000\n");
    let s5 = run_shape("remote-definition", &remote_doc, 40, |step, sess| {
        let snap = sess.snapshot();
        let b = snap.block_bounds_at(2_001).expect("def bounds");
        Edit::replace(b.start, b.end, format!("[target-id]: /v{step:03}"))
    });

    // Shape 6: High-fanout reference presence toggle (200 consumers in 2,000 blocks)
    let mut fanout_doc = String::new();
    for i in 0..2_000usize {
        if i % 10 == 0 {
            fanout_doc.push_str(&format!("Consumer {i:04} links [fan-id].\n\n"));
        } else {
            fanout_doc.push_str(&format!("Plain block {i:04} text.\n\n"));
        }
    }
    fanout_doc.push_str("[fan-id]: /shared\n");
    let s6 = run_shape("fanout-reference-200", &fanout_doc, 40, |step, sess| {
        let snap = sess.snapshot();
        let b = snap.block_bounds_at(2_000).expect("fanout def bounds");
        if step % 2 == 0 {
            Edit::replace(b.start, b.end, "[other-id]: /shared")
        } else {
            Edit::replace(b.start, b.end, "[fan-id]: /shared")
        }
    });

    // Shape 7: 10,000-item tight list (container-interior localized edits)
    let mut tight_list_10k = String::with_capacity(10_000 * 36);
    for i in 0..10_000usize {
        tight_list_10k.push_str(&format!("- List item {i:05} holds crisp text.\n"));
    }
    let s7 = run_shape("10k-tight-list", &tight_list_10k, 30, |step, sess| {
        let snap = sess.snapshot();
        let idx = match step % 3 {
            0 => 5,
            1 => 5_000 + (step % 50),
            _ => 9_990 - (step % 10),
        };
        let b = snap.tile_bounds_at(idx).expect("list tile bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("- List item {idx:05} updated at step {step:03}.\n"),
        )
    });

    // Shape 8: 5,000-paragraph Callout container
    let mut callout_5k = String::from("> [!NOTE] Architecture Callout\n>\n");
    for i in 0..5_000usize {
        if i > 0 {
            callout_5k.push_str(">\n");
        }
        callout_5k.push_str(&format!("> Callout paragraph {i:05} inside container.\n"));
    }
    let s8 = run_shape("5k-callout-blocks", &callout_5k, 30, |step, sess| {
        let snap = sess.snapshot();
        let idx = 10 + ((step * 37) % 4_950);
        let b = snap.tile_bounds_at(idx).expect("callout tile bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("> Callout paragraph {idx:05} step {step:03}.\n>\n"),
        )
    });

    // Shape 9: 5,000-paragraph Directive container
    let mut directive_5k = String::from(":::note\n");
    for i in 0..5_000usize {
        if i > 0 {
            directive_5k.push('\n');
        }
        directive_5k.push_str(&format!("Directive paragraph {i:05} inside fence.\n"));
    }
    directive_5k.push_str(":::\n");
    let s9 = run_shape("5k-directive-blocks", &directive_5k, 30, |step, sess| {
        let snap = sess.snapshot();
        let idx = 10 + ((step * 41) % 4_950);
        let b = snap.tile_bounds_at(idx).expect("directive tile bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("Directive paragraph {idx:05} step {step:03}.\n\n"),
        )
    });

    // Shape 10: 5,000-item nested list (15,000 tiles with sublists)
    let mut nested_list_5k = String::with_capacity(5_000 * 76);
    for i in 0..5_000usize {
        nested_list_5k.push_str(&format!(
            "- Outer item {i:05}\n  - Sub a {i:05}\n  - Sub b {i:05}\n"
        ));
    }
    let s10 = run_shape("5k-nested-list", &nested_list_5k, 25, |step, sess| {
        let snap = sess.snapshot();
        let idx = (15 + ((step * 53) % 4_900)) * 3;
        let b = snap.tile_bounds_at(idx).expect("nested list tile bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("- Outer item {idx:05} step {step:03}\n"),
        )
    });

    // Shape 11: 5,000-row GFM pipe table
    let mut table_5k = String::with_capacity(5_000 * 32 + 48);
    table_5k.push_str("| Key | Value | Note |\n| :- | -: | :-: |\n");
    for i in 0..5_000usize {
        table_5k.push_str(&format!("| k{i:05} | {i:05} | plain |\n"));
    }
    let s11 = run_shape("5k-table-rows", &table_5k, 25, |step, sess| {
        let snap = sess.snapshot();
        let idx = 5 + ((step * 43) % 4_950);
        let b = snap.tile_bounds_at(idx).expect("table row bounds");
        Edit::replace(
            b.start,
            b.end,
            format!("| k{idx:05} | {step:05} | plain |\n"),
        )
    });

    // Shape 12: 5,000-line fenced code block
    let mut code_5k = String::with_capacity(5_000 * 28 + 32);
    code_5k.push_str("```rust\n");
    for i in 0..5_000usize {
        code_5k.push_str(&format!("let slot_{i:05} = {i};\n"));
    }
    code_5k.push_str("```\n");
    let s12 = run_shape("5k-fenced-code", &code_5k, 25, |step, sess| {
        let snap = sess.snapshot();
        let idx = 5 + ((step * 47) % 4_950);
        let b = snap.tile_bounds_at(idx).expect("code line bounds");
        Edit::replace(b.start, b.end, format!("let slot_{idx:05} = {step};\n"))
    });

    println!(
        "{:<22} {:>9} {:>14} {:>14} {:>14} {:>14} {:>8} {:>6} {:>5} {:>7} {:>6} {:>8}",
        "shape",
        "bytes",
        "prior_50/95us",
        "full_50/95us",
        "inc_50/95us",
        "inc+mat_50/95",
        "scan_B",
        "lines",
        "hosts",
        "reused",
        "rem_h",
        "rss_kB"
    );
    for st in [
        &s1, &s2, &s3, &s4, &s5, &s6, &s7, &s8, &s9, &s10, &s11, &s12,
    ] {
        println!(
            "{:<22} {:>9} {:>6.0}/{:<7.0} {:>6.0}/{:<7.0} {:>6.1}/{:<7.1} {:>6.0}/{:<7.0} {:>8} {:>6} {:>5} {:>7} {:>6} {:>8}",
            st.label,
            st.doc_bytes,
            st.prior_p50_us,
            st.prior_p95_us,
            st.full_p50_us,
            st.full_p95_us,
            st.inc_p50_us,
            st.inc_p95_us,
            st.inc_mat_p50_us,
            st.inc_mat_p95_us,
            st.mean_scanned_bytes,
            st.mean_block_lines,
            st.mean_inline_hosts,
            st.mean_reused_blocks,
            st.mean_remote_hosts,
            st.rss_kb
        );
    }

    let ratio = s1.inc_p95_us / s1.full_p95_us;
    let mat_ratio = s1.inc_mat_p95_us / s1.full_p95_us;
    println!(
        "\n10k-short-paragraphs p95 ratio: incremental/new_full = {:.4} ({:.2}%), (inc+materialize)/new_full = {:.4} ({:.2}%)",
        ratio,
        ratio * 100.0,
        mat_ratio,
        mat_ratio * 100.0
    );
    for st in [&s1, &s2, &s3, &s5, &s7, &s8, &s9, &s10, &s11, &s12] {
        assert!(
            st.inc_p95_us <= st.full_p95_us * 0.20,
            "Hard performance target missed on {}: incremental p95 ({:.1} us) > 20% of new_full p95 ({:.1} us)",
            st.label,
            st.inc_p95_us,
            st.full_p95_us
        );
    }
}
