//! `L2` Callback Kernel: live 256-byte [`table::PhaseTable`], coordinate-free
//! [`pair`] monoids, two-stage [`inline`] cursor & pairing engine, and sole
//! line/piece scheduler [`run::Kernel`].

pub mod inline;
pub mod pair;
pub mod probe;
pub mod run;
pub mod seam;
pub mod table;
pub mod walk;

#[cfg(test)]
mod tests {
    use super::inline::run_lone_inline_events;
    use super::pair::{
        bra_stats, compose_bra_transfer, concat_bra, concat_delim, delim_stats, match_delim_closer,
        push_bra, push_delim, push_idempotent_link_barrier, push_idempotent_word_break,
        push_scope_floor, split_last_bra, split_last_scope_floor, DELIM_MAX_TWO, DELIM_MIN_TWO,
        DELIM_RULE_OF_THREE, DELIM_WORD_INNER, GROUP_ASTERISK, GROUP_SUBSCRIPT, PAIR_WALLS_LABEL,
    };
    use super::probe::{
        BlockHooks, BlockProbe, ByteMask, ContOutcome, ElemState, ElementSpec, EmailStats,
        FlowKind, InlineHooks, InlineOutcome, InlineProbe, LowerView, Miss, PairCheck, PairToken,
        PairVerdict, PostTextHit, PostTextMode, ProbeOutcome, SemanticHooks, SliceLimits,
        SliceResume, StackBra, StackDelim,
    };
    use super::run::{is_blank_rest, scan_indent, PieceEntryRef, PieceScanHooks, PieceScanner};
    use super::table::{all_features_mask, feature_bit, PhaseTable, RuleOrderOverride};
    use crate::ast::{Bounds, Destination, Kind, Node};
    use crate::contract::{
        Feature, MarkRole, MarkState, OwnerId, Phase, ProfileError, RecTag, RuleId, TapeAux,
        EXIT_FOLDED, NONE_LINK,
    };
    use crate::sum::{SumTree, TreeItem, TreeStats};
    use crate::text::TextStore;

    fn stub_lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
        Kind::Paragraph { content: children }
    }

    const STUB_BLOCK_SEMANTIC: SemanticHooks = SemanticHooks::block(stub_lower);
    const STUB_INLINE_SEMANTIC: SemanticHooks = SemanticHooks::inline(stub_lower);

    const fn transparent_post_text(_: ElemState) -> PostTextMode {
        PostTextMode::Transparent
    }

    const fn opaque_after_inner_post_text(_: ElemState) -> PostTextMode {
        PostTextMode::OpaqueAfterInner
    }

    const fn decoded_inline_post_text(_: ElemState) -> PostTextMode {
        PostTextMode::DecodedInline
    }

    fn stub_noop_scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        InlineOutcome::Miss(Miss::Refused {
            at: probe.cursor.pos(),
        })
    }

    fn stub_scan_post_text(_features: u64, bytes: &[u8], out: &mut Vec<PostTextHit>) {
        let mut idx = 0usize;
        while idx < bytes.len() {
            if bytes[idx] == b'@' {
                let mut left = idx;
                while left > 0 && bytes[left - 1].is_ascii_alphanumeric() {
                    left -= 1;
                }
                let mut right = idx + 1;
                let mut has_dot = false;
                while right < bytes.len()
                    && (bytes[right].is_ascii_alphanumeric() || bytes[right] == b'.')
                {
                    if bytes[right] == b'.' {
                        has_dot = true;
                    }
                    right += 1;
                }
                if left < idx && right > idx + 1 && has_dot {
                    out.push(PostTextHit {
                        decoded_bounds: Bounds::new(left, right),
                        flag: 0,
                        aux_text: None,
                    });
                    idx = right;
                    continue;
                }
            }
            idx += 1;
        }
    }

    fn decode_esc_post(
        store: &TextStore,
        _aux: &TapeAux,
        _state: ElemState,
        bounds: Bounds,
        out: &mut Vec<u8>,
    ) {
        if bounds.start + 1 < bounds.end {
            store.read_into(Bounds::new(bounds.start + 1, bounds.end), out);
        }
    }

    fn decode_aux_post(
        _store: &TextStore,
        aux: &TapeAux,
        state: ElemState,
        _bounds: Bounds,
        out: &mut Vec<u8>,
    ) {
        if let Some(val) = aux.texts.get(state.aux as usize) {
            out.extend_from_slice(val.as_bytes());
        }
    }

    fn open_quote(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        let mut cur = probe.cursor;
        let (_, non_blank) = scan_indent(cur, probe.start_col);
        if probe.indent_cols >= 4 {
            return ProbeOutcome::Miss(Miss::Refused { at: non_blank });
        }
        cur.advance_to(non_blank);
        if cur.peek() != Some(b'>') {
            return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() });
        }
        cur.step(1);
        if matches!(cur.peek(), Some(b' ' | b'\t')) {
            cur.step(1);
        }
        ProbeOutcome::Claim {
            next_pos: cur.pos(),
            read_to: cur.pos(),
            state: ElemState {
                rule: RuleId::BLOCK_QUOTE,
                ..ElemState::default()
            },
            flow: FlowKind::Container { indent_cols: 2 },
        }
    }

    fn cont_quote(probe: &mut BlockProbe<'_, '_>, state: ElemState) -> ContOutcome {
        match open_quote(probe) {
            ProbeOutcome::Claim { next_pos, .. } => ContOutcome::Continue { next_pos, state },
            _ => ContOutcome::End {
                read_to: probe.cursor.pos(),
            },
        }
    }

    fn open_directive_box(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        let mut cur = probe.cursor;
        if cur.left() >= 4
            && cur.peek() == Some(b':')
            && cur.peek_rel(1) == Some(b':')
            && cur.peek_rel(2) == Some(b':')
            && cur.peek_rel(3).is_some_and(|b| b.is_ascii_alphabetic())
        {
            cur.advance_to(probe.line_bounds.end);
            return ProbeOutcome::Claim {
                next_pos: probe.line_bounds.end,
                read_to: probe.line_bounds.end,
                state: ElemState {
                    rule: RuleId::DIRECTIVE_CONTAINER,
                    ..ElemState::default()
                },
                flow: FlowKind::Container { indent_cols: 0 },
            };
        }
        ProbeOutcome::Miss(Miss::Refused { at: cur.pos() })
    }

    fn cont_directive_box(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
        let cur = probe.cursor;
        if cur.left() >= 3
            && cur.peek() == Some(b':')
            && cur.peek_rel(1) == Some(b':')
            && cur.peek_rel(2) == Some(b':')
        {
            let mut rest = cur;
            rest.step(3);
            if is_blank_rest(rest) {
                state.flag = 1;
                return ContOutcome::Close {
                    next_pos: probe.line_bounds.end,
                    state,
                };
            }
        }
        ContOutcome::Continue {
            next_pos: cur.pos(),
            state,
        }
    }

    fn open_fence(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        let cur = probe.cursor;
        if cur.left() >= 3
            && cur.peek() == Some(b'`')
            && cur.peek_rel(1) == Some(b'`')
            && cur.peek_rel(2) == Some(b'`')
        {
            probe.emit_delimiter(
                Bounds::new(cur.pos(), cur.pos() + 3),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::RAW_FLOW,
            );
            return ProbeOutcome::Claim {
                next_pos: probe.line_bounds.end,
                read_to: probe.line_bounds.end,
                state: ElemState {
                    rule: RuleId::RAW_FLOW,
                    word_a: 3,
                    ..ElemState::default()
                },
                flow: FlowKind::RawLeaf {
                    concrete: true,
                    closer_mask: 1,
                },
            };
        }
        ProbeOutcome::Miss(Miss::Refused { at: cur.pos() })
    }

    fn cont_fence(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
        let cur = probe.cursor;
        if cur.left() >= 3
            && cur.peek() == Some(b'`')
            && cur.peek_rel(1) == Some(b'`')
            && cur.peek_rel(2) == Some(b'`')
        {
            let mut rest = cur;
            rest.step(3);
            if is_blank_rest(rest) {
                state.flag = 1;
                probe.emit_delimiter(
                    Bounds::new(cur.pos(), cur.pos() + 3),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::RAW_FLOW,
                );
                return ContOutcome::Close {
                    next_pos: probe.line_bounds.end,
                    state,
                };
            }
        }
        probe.emit_leaf(
            Bounds::new(cur.pos(), probe.line_bounds.end),
            RecTag::CONTENT,
            0,
            RuleId::RAW_FLOW.0,
        );
        ContOutcome::Continue {
            next_pos: probe.line_bounds.end,
            state,
        }
    }

    fn open_setext(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        let Some(prior) = probe.prior_peer else {
            return ProbeOutcome::Miss(Miss::Refused {
                at: probe.cursor.pos(),
            });
        };
        if !probe.prior_is_prose_fallback() || probe.indent_cols >= 4 {
            return ProbeOutcome::Miss(Miss::Refused {
                at: probe.cursor.pos(),
            });
        }
        let mut cur = probe.cursor;
        let (_, start) = scan_indent(cur, probe.start_col);
        cur.advance_to(start);
        let Some(mark @ (b'=' | b'-')) = cur.peek() else {
            return ProbeOutcome::Miss(Miss::Refused { at: start });
        };
        while cur.peek() == Some(mark) {
            cur.step(1);
        }
        if !is_blank_rest(cur) {
            return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() });
        }
        let level = if mark == b'=' { 1 } else { 2 };
        probe.emit_delimiter(
            Bounds::new(start, cur.pos()),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::HEADING_SETEXT,
        );
        ProbeOutcome::FoldPrior {
            next_pos: probe.line_bounds.end,
            read_to: probe.line_bounds.end,
            updated_prior: ElemState {
                rule: RuleId::HEADING_SETEXT,
                flag: level,
                ..prior
            },
            close_prior: true,
            prose_end: None,
        }
    }

    fn open_thematic(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        if probe.indent_cols >= 4 {
            return ProbeOutcome::Miss(Miss::Refused {
                at: probe.cursor.pos(),
            });
        }
        let mut cur = probe.cursor;
        let (_, start) = scan_indent(cur, probe.start_col);
        cur.advance_to(start);
        if cur.left() >= 3
            && cur.peek() == Some(b'-')
            && cur.peek_rel(1) == Some(b'-')
            && cur.peek_rel(2) == Some(b'-')
        {
            let mut rest = cur;
            while rest.peek() == Some(b'-') {
                rest.step(1);
            }
            if is_blank_rest(rest) {
                probe.emit_leaf(
                    Bounds::new(start, rest.pos()),
                    RecTag::LITERAL,
                    0,
                    RuleId::THEMATIC_BREAK.0,
                );
                return ProbeOutcome::Claim {
                    next_pos: probe.line_bounds.end,
                    read_to: probe.line_bounds.end,
                    state: ElemState {
                        rule: RuleId::THEMATIC_BREAK,
                        ..ElemState::default()
                    },
                    flow: FlowKind::OneLine,
                };
            }
        }
        ProbeOutcome::Miss(Miss::Refused { at: start })
    }

    fn open_paragraph(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
        ProbeOutcome::Claim {
            next_pos: probe.line_bounds.end,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::PARAGRAPH,
                ..ElemState::default()
            },
            flow: FlowKind::Prose,
        }
    }

    fn scan_custom_hash_a(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let pos = probe.cursor.pos();
        probe.emit_content(Bounds::new(pos, pos + 1), false);
        InlineOutcome::Atom {
            next_pos: pos + 1,
            read_to: pos + 1,
            state: ElemState {
                rule: RuleId(200),
                ..ElemState::default()
            },
        }
    }

    fn scan_custom_hash_b(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let pos = probe.cursor.pos();
        probe.emit_content(Bounds::new(pos, pos + 1), false);
        InlineOutcome::Atom {
            next_pos: pos + 1,
            read_to: pos + 1,
            state: ElemState {
                rule: RuleId(201),
                ..ElemState::default()
            },
        }
    }

    fn scan_esc(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let cur = probe.cursor;
        let pos = cur.pos();
        if cur.peek() == Some(b'\\') && cur.peek_rel(1).is_some_and(|b| b.is_ascii_punctuation()) {
            probe.emit_delimiter(
                Bounds::new(pos, pos + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::CHAR_ESCAPE,
            );
            probe.emit_content(Bounds::new(pos + 1, pos + 2), true);
            return InlineOutcome::Atom {
                next_pos: pos + 2,
                read_to: pos + 2,
                state: ElemState {
                    rule: RuleId::CHAR_ESCAPE,
                    ..ElemState::default()
                },
            };
        }
        InlineOutcome::Miss(Miss::Refused { at: pos + 1 })
    }

    fn scan_char_ref(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let mut cur = probe.cursor;
        let start = cur.pos();
        cur.step(1);
        while let Some(b) = cur.peek() {
            if b == b';' {
                cur.step(1);
                let end = cur.pos();
                let raw = cur.slice_str(Bounds::new(start, end));
                if let Some((val, len)) = crate::util::character_reference::decode_at(&raw, 0) {
                    if len == end - start {
                        let aux_slot = probe.push_text(val.clone());
                        probe.emit_decoded(Bounds::new(start, end), val, true);
                        return InlineOutcome::Atom {
                            next_pos: end,
                            read_to: end,
                            state: ElemState {
                                rule: RuleId::CHAR_REFERENCE,
                                aux: aux_slot,
                                ..ElemState::default()
                            },
                        };
                    }
                }
                break;
            }
            if !b.is_ascii_alphanumeric() && b != b'#' {
                break;
            }
            cur.step(1);
        }
        InlineOutcome::Miss(Miss::Refused { at: cur.pos() })
    }

    fn scan_note_start(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let cur = probe.cursor;
        let pos = cur.pos();
        if cur.peek() == Some(b'^') && cur.peek_rel(1) == Some(b'[') {
            return InlineOutcome::Candidate {
                next_pos: pos + 2,
                read_to: pos + 2,
                token: PairToken {
                    rule: RuleId::INLINE_NOTE_START,
                    group: 10,
                    can_open: true,
                    can_close: false,
                    run_len: 2,
                    flag: PAIR_WALLS_LABEL,
                },
            };
        }
        InlineOutcome::Miss(Miss::Refused { at: pos + 1 })
    }

    fn scan_image_start(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let cur = probe.cursor;
        let pos = cur.pos();
        if cur.peek() == Some(b'!') && cur.peek_rel(1) == Some(b'[') {
            return InlineOutcome::Candidate {
                next_pos: pos + 2,
                read_to: pos + 2,
                token: PairToken {
                    rule: RuleId::IMAGE_START,
                    group: 11,
                    can_open: true,
                    can_close: false,
                    run_len: 2,
                    flag: 0,
                },
            };
        }
        InlineOutcome::Miss(Miss::Refused { at: pos + 1 })
    }

    fn scan_link_start(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let pos = probe.cursor.pos();
        InlineOutcome::Candidate {
            next_pos: pos + 1,
            read_to: pos + 1,
            token: PairToken {
                rule: RuleId::LINK_START,
                group: 12,
                can_open: true,
                can_close: false,
                run_len: 1,
                flag: 0,
            },
        }
    }

    fn scan_ket(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let pos = probe.cursor.pos();
        InlineOutcome::Candidate {
            next_pos: pos + 1,
            read_to: pos + 1,
            token: PairToken {
                rule: RuleId::LABEL_END,
                group: 12,
                can_open: false,
                can_close: true,
                run_len: 1,
                flag: 0,
            },
        }
    }

    fn pair_ket(check: &mut PairCheck<'_, '_>, open: PairToken, _close: PairToken) -> PairVerdict {
        if open.rule == RuleId::INLINE_NOTE_START {
            return PairVerdict::Paired {
                state: ElemState {
                    rule: RuleId::INLINE_NOTE_START,
                    ..ElemState::default()
                },
                open_take: 2,
                close_take: 1,
                suffix_end: None,
                read_to: check.close_bounds.end,
                forms_link: false,
                lone_close: false,
            };
        }
        let mut cur = check.cursor;
        if cur.peek() == Some(b'(') {
            if open.rule == RuleId::LINK_START && check.has_inner_link {
                return PairVerdict::Pass;
            }
            let paren_open = cur.pos();
            cur.step(1);
            let Ok(stop) = check
                .ahead
                .find_raw_dest_stop(cur.pos(), false, cur.limit())
            else {
                return PairVerdict::Pass;
            };
            cur.advance_to(stop);
            if cur.peek() != Some(b')') {
                return PairVerdict::Pass;
            }
            cur.step(1);
            let paren_close = cur.pos();
            check.sink.events.push(super::probe::DraftEvent::Leaf {
                bounds: Bounds::new(paren_open, paren_close),
                tag: RecTag::LITERAL,
                flag: 0,
                rule_or_depth: open.rule.0,
                text_slot: NONE_LINK,
            });
            return PairVerdict::Paired {
                state: ElemState {
                    rule: open.rule,
                    ..ElemState::default()
                },
                open_take: open.run_len,
                close_take: 1,
                suffix_end: Some(paren_close),
                read_to: paren_close,
                forms_link: open.rule == RuleId::LINK_START,
                lone_close: false,
            };
        }
        if cur.peek() == Some(b'{') && check.has_feature(Feature::Attributes) {
            if let Some(close_brace) = check.ahead.find_esc_close(
                cur.pos() + 1,
                super::inline::ESC_MODE_ATTR_BRACE,
                false,
                cur.limit(),
            ) {
                check.sink.events.push(super::probe::DraftEvent::Leaf {
                    bounds: Bounds::new(cur.pos(), close_brace.end),
                    tag: RecTag::LITERAL,
                    flag: 0,
                    rule_or_depth: RuleId::SPAN_PAIR.0,
                    text_slot: NONE_LINK,
                });
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::SPAN_PAIR,
                        ..ElemState::default()
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: Some(close_brace.end),
                    read_to: close_brace.end,
                    forms_link: false,
                    lone_close: false,
                };
            }
        }
        let _ = Destination::Url(String::new());
        PairVerdict::Pass
    }

    fn scan_attention_mini(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
        let mut cur = probe.cursor;
        let start = cur.pos();
        let Some(mark @ (b'*' | b'_')) = cur.peek() else {
            return InlineOutcome::Miss(Miss::Refused { at: start });
        };
        while cur.peek() == Some(mark) {
            cur.step(1);
        }
        let end = cur.pos();
        let run_len = end - start;
        let next_ch = cur.peek_char();
        let read_to = end + next_ch.map_or(0, char::len_utf8);
        let before_space = probe.prev_scalar.is_none_or(char::is_whitespace);
        let after_space = next_ch.is_none_or(char::is_whitespace);
        let before_punct = probe.prev_scalar.is_some_and(|c| c.is_ascii_punctuation());
        let after_punct = next_ch.is_some_and(|c| c.is_ascii_punctuation());
        let left = !after_space && (!after_punct || before_space || before_punct);
        let right = !before_space && (!before_punct || after_space || after_punct);
        let (can_open, can_close) = if mark == b'_' {
            (
                left && (!right || before_punct),
                right && (!left || after_punct),
            )
        } else {
            (left, right)
        };
        let group = u8::from(mark != b'*');
        InlineOutcome::Candidate {
            next_pos: end,
            read_to,
            token: PairToken {
                rule: RuleId::ATTENTION,
                group,
                can_open,
                can_close,
                run_len,
                flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO,
            },
        }
    }

    #[test]
    fn phase_table_live_order_switch_and_conflict_validation() {
        const RULE_A: ElementSpec = ElementSpec {
            id: RuleId(200),
            name: "custom_a",
            phase: Phase::InlineLexical,
            feature: None,
            starts: ByteMask::of(b"#"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks::simple(scan_custom_hash_a, None)),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const RULE_B: ElementSpec = ElementSpec {
            id: RuleId(201),
            name: "custom_b",
            phase: Phase::InlineLexical,
            feature: Some(Feature::Topics),
            starts: ByteMask::of(b"#"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks::simple(scan_custom_hash_b, None)),
            semantic: STUB_INLINE_SEMANTIC,
        };

        // 1. Shared starter '#' without ordering edge -> UnorderedConflict!
        let err = PhaseTable::compile(&[RULE_A, RULE_B], all_features_mask(), &[]).unwrap_err();
        assert_eq!(
            err,
            ProfileError::UnorderedConflict {
                phase: Phase::InlineLexical,
                first: RuleId(200),
                second: RuleId(201),
                byte: b'#',
            }
        );

        // 2. Ordering `A before B` executes `RuleId(200)` on `#`!
        let table_ab = PhaseTable::compile_with_overrides(
            &[RULE_A, RULE_B],
            all_features_mask(),
            &[],
            &[RuleOrderOverride {
                schema_version: 1,
                id: RuleId(200),
                extra_before: vec![RuleId(201)],
                extra_after: Vec::new(),
                extra_requires: Vec::new(),
            }],
        )
        .expect("A before B must compile");

        let store = TextStore::from_text("#");
        let out_ab = run_lone_inline_events(&store, &table_ab, Bounds::new(0, 1));
        assert!(matches!(
            out_ab.first(),
            Some(super::probe::DraftEvent::Enter { state, .. }) if state.rule == RuleId(200)
        ));

        // 3. Reordering `B before A` immediately flips live execution to `RuleId(201)`!
        let table_ba = PhaseTable::compile_with_overrides(
            &[RULE_A, RULE_B],
            all_features_mask(),
            &[],
            &[RuleOrderOverride {
                schema_version: 1,
                id: RuleId(201),
                extra_before: vec![RuleId(200)],
                extra_after: Vec::new(),
                extra_requires: Vec::new(),
            }],
        )
        .expect("B before A must compile");
        assert_ne!(table_ab.id(), table_ba.id());

        let out_ba = run_lone_inline_events(&store, &table_ba, Bounds::new(0, 1));
        assert!(matches!(
            out_ba.first(),
            Some(super::probe::DraftEvent::Enter { state, .. }) if state.rule == RuleId(201)
        ));

        // 4. Disabling `Feature::Topics` (or `RuleId(201)`) immediately drops `B` so `A` wins!
        let mask_no_topics = all_features_mask() & !feature_bit(Feature::Topics);
        let table_no_topics =
            PhaseTable::compile(&[RULE_A, RULE_B], mask_no_topics, &[]).expect("B inactive");
        assert!(!table_no_topics.has_rule(RuleId(201)));
        let out_no_topics = run_lone_inline_events(&store, &table_no_topics, Bounds::new(0, 1));
        assert!(matches!(
            out_no_topics.first(),
            Some(super::probe::DraftEvent::Enter { state, .. }) if state.rule == RuleId(200)
        ));

        // 5. Cycle detection -> OrderLoop!
        let loop_err = PhaseTable::compile_with_overrides(
            &[RULE_A, RULE_B],
            all_features_mask(),
            &[],
            &[
                RuleOrderOverride {
                    schema_version: 1,
                    id: RuleId(200),
                    extra_before: vec![RuleId(201)],
                    extra_after: Vec::new(),
                    extra_requires: Vec::new(),
                },
                RuleOrderOverride {
                    schema_version: 1,
                    id: RuleId(201),
                    extra_before: vec![RuleId(200)],
                    extra_after: Vec::new(),
                    extra_requires: Vec::new(),
                },
            ],
        )
        .unwrap_err();
        assert_eq!(loop_err, ProfileError::OrderLoop(Phase::InlineLexical));
    }

    #[test]
    fn bra_and_delim_monoids_follow_laws_idempotence_and_wide_runs() {
        // 1. Idempotent `LinkBarrier * LinkBarrier = LinkBarrier` across pushes and concats.
        let mut bras: SumTree<super::probe::BraEntry> = SumTree::default();
        for _ in 0..100 {
            bras = push_idempotent_link_barrier(&bras);
        }
        assert_eq!(bras.count(), 1);
        assert!(bra_stats(&bras).has_link_barrier);

        let merged = concat_bra(&bras, &bras);
        assert_eq!(merged.count(), 1);

        // 2. `compose_bra_transfer` preserves leading/interleaved `LinkBarrier`s in O(log K).
        let tok = PairToken {
            rule: RuleId::LINK_START,
            group: 12,
            can_open: true,
            can_close: false,
            run_len: 1,
            flag: 0,
        };
        let mut base = SumTree::default();
        base = push_bra(
            &base,
            StackBra {
                piece_owner: OwnerId(1),
                local_ord: 0,
                rule: RuleId::LINK_START,
                token: tok,
            },
        );
        base = push_idempotent_link_barrier(&base);
        base = push_bra(
            &base,
            StackBra {
                piece_owner: OwnerId(1),
                local_ord: 1,
                rule: RuleId::LINK_START,
                token: tok,
            },
        );
        let pushed = push_idempotent_link_barrier(&SumTree::default());
        let composed = compose_bra_transfer(&base, 1, &pushed).expect("pop 1 of 2");
        assert_eq!(bra_stats(&composed).bra_count, 1);
        assert!(bra_stats(&composed).has_link_barrier);
        assert_eq!(composed.count(), 2); // `[Bra(0), LinkBarrier]`!
        let (_, popped_outer, after_outer) = split_last_bra(&composed).expect("outer bra");
        assert_eq!(popped_outer.local_ord, 0);
        assert!(bra_stats(&after_outer).has_link_barrier);

        // 3. `DelimStats` associativity, identity, `WordBreak` idempotence, and `>= 65,536` runs.
        let wide_len = 65_537usize;
        let star_tok = PairToken {
            rule: RuleId::ATTENTION,
            group: GROUP_ASTERISK,
            can_open: true,
            can_close: true,
            run_len: wide_len,
            flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO,
        };
        let sub_tok = PairToken {
            rule: RuleId::ATTENTION,
            group: GROUP_SUBSCRIPT,
            can_open: true,
            can_close: true,
            run_len: 1,
            flag: DELIM_WORD_INNER,
        };

        let mut delims = SumTree::default();
        delims = push_delim(
            &delims,
            StackDelim {
                piece_owner: OwnerId(1),
                local_ord: 0,
                rem_len: wide_len,
                token: star_tok,
                prev_owner: None,
            },
        );
        delims = push_delim(
            &delims,
            StackDelim {
                piece_owner: OwnerId(1),
                local_ord: 1,
                rem_len: 1,
                token: sub_tok,
                prev_owner: None,
            },
        );
        delims = push_idempotent_word_break(&delims);
        delims = push_idempotent_word_break(&delims);
        let delims2 = concat_delim(&delims, &push_idempotent_word_break(&SumTree::default()));
        // `WordBreak` blocked `sub_tok` (`DELIM_WORD_INNER`), while `star_tok` remains open!
        assert_eq!(delim_stats(&delims2).top_word_open_mask, 0);
        assert_ne!(delim_stats(&delims2).top_open_mask, 0);
        assert!(match_delim_closer(&delims2, sub_tok, 1).is_none());

        // Rule of 3: `65,537 % 3 == 2`; closer of length `1` (`(2 + 1) % 3 == 0`, both-flanking) MUST NOT pair!
        let star_close_one = PairToken {
            run_len: 1,
            ..star_tok
        };
        assert!(match_delim_closer(&delims2, star_close_one, 1).is_none());

        // Closer of length `65,537` (`(2 + 2) % 3 == 1`) pairs cleanly taking `2` markers without truncation!
        let hit = match_delim_closer(&delims2, star_tok, wide_len).expect("65,537-asterisk match");
        assert_eq!(hit.take, 2);
        assert_eq!(hit.open.rem_len, wide_len);

        // `ScopeFloor` isolates outer openers completely and `split_last_scope_floor` restores them.
        let floored = push_scope_floor(&delims2, OwnerId(2), 9);
        assert_eq!(delim_stats(&floored).top_open_mask, 0);
        assert!(match_delim_closer(&floored, star_tok, wide_len).is_none());
        let (restored, floor_owner, floor_ord, _) =
            split_last_scope_floor(&floored).expect("scope floor");
        assert_eq!((floor_owner, floor_ord), (OwnerId(2), 9));
        assert!(match_delim_closer(&restored, star_tok, wide_len).is_some());

        // Associativity & identity check across `DelimStats` and `EmailStats`.
        let id = super::pair::DelimStats::default();
        let sa = delim_stats(&delims);
        let sb = delim_stats(&floored);
        let sc = super::probe::DelimEntry::Delim(StackDelim {
            piece_owner: OwnerId(3),
            local_ord: 2,
            rem_len: 2,
            token: PairToken {
                flag: DELIM_MIN_TWO | DELIM_MAX_TWO,
                group: 2,
                ..star_tok
            },
            prev_owner: None,
        })
        .stats();
        assert_eq!(id.combine(&sa), sa);
        assert_eq!(sa.combine(&id), sa);
        assert_eq!(sa.combine(&sb).combine(&sc), sa.combine(&sb.combine(&sc)));

        for (a, b, c) in [
            (&b"hello user"[..], &b"@example"[..], &b".com world"[..]),
            (&b"abc"[..], &b"def"[..], &b"@x.org"[..]),
            (&b""[..], &b"proto:a"[..], &b"@b.co"[..]),
        ] {
            let ea = EmailStats::from_decoded(a);
            let eb = EmailStats::from_decoded(b);
            let ec = EmailStats::from_decoded(c);
            assert_eq!(ea.combine(eb).combine(ec), ea.combine(eb.combine(ec)));
        }
    }

    #[test]
    fn kernel_step_line_protocol_link_barriers_and_hole_free_tape_partition() {
        const QUOTE: ElementSpec = ElementSpec {
            id: RuleId::BLOCK_QUOTE,
            name: "quote",
            phase: Phase::Container,
            feature: None,
            starts: ByteMask::of(b" \t>"),
            before: &[RuleId::DIRECTIVE_CONTAINER],
            after: &[],
            requires: &[],
            block: Some(BlockHooks::simple(open_quote, Some(cont_quote))),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const DIR_BOX: ElementSpec = ElementSpec {
            id: RuleId::DIRECTIVE_CONTAINER,
            name: "dir_box",
            phase: Phase::Container,
            feature: Some(Feature::Directives),
            starts: ByteMask::of(b":"),
            before: &[],
            after: &[RuleId::BLOCK_QUOTE],
            requires: &[],
            block: Some(BlockHooks::simple(
                open_directive_box,
                Some(cont_directive_box),
            )),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const FENCE: ElementSpec = ElementSpec {
            id: RuleId::RAW_FLOW,
            name: "fence",
            phase: Phase::FlowLeaf,
            feature: None,
            starts: ByteMask::of(b"`"),
            before: &[
                RuleId::HEADING_SETEXT,
                RuleId::THEMATIC_BREAK,
                RuleId::PARAGRAPH,
            ],
            after: &[],
            requires: &[],
            block: Some(BlockHooks::simple(open_fence, Some(cont_fence))),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const SETEXT: ElementSpec = ElementSpec {
            id: RuleId::HEADING_SETEXT,
            name: "setext",
            phase: Phase::FlowLeaf,
            feature: None,
            starts: ByteMask::of(b" \t=-"),
            before: &[RuleId::THEMATIC_BREAK, RuleId::PARAGRAPH],
            after: &[RuleId::RAW_FLOW],
            requires: &[],
            block: Some(BlockHooks::simple(open_setext, None)),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const THEMATIC: ElementSpec = ElementSpec {
            id: RuleId::THEMATIC_BREAK,
            name: "thematic",
            phase: Phase::FlowLeaf,
            feature: None,
            starts: ByteMask::of(b" \t-"),
            before: &[RuleId::PARAGRAPH],
            after: &[RuleId::HEADING_SETEXT],
            requires: &[],
            block: Some(BlockHooks {
                preempts_container: true,
                ..BlockHooks::simple(open_thematic, None)
            }),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const PARA: ElementSpec = ElementSpec {
            id: RuleId::PARAGRAPH,
            name: "para",
            phase: Phase::FlowLeaf,
            feature: None,
            starts: ByteMask::ALL,
            before: &[],
            after: &[
                RuleId::RAW_FLOW,
                RuleId::HEADING_SETEXT,
                RuleId::THEMATIC_BREAK,
            ],
            requires: &[],
            block: Some(BlockHooks {
                is_prose_fallback: true,
                ..BlockHooks::simple(open_paragraph, None)
            }),
            inline: None,
            semantic: STUB_BLOCK_SEMANTIC,
        };
        const ESC: ElementSpec = ElementSpec {
            id: RuleId::CHAR_ESCAPE,
            name: "esc",
            phase: Phase::InlineLexical,
            feature: None,
            starts: ByteMask::of(b"\\"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                is_escape_prefix: true,
                post_text_mode: decoded_inline_post_text,
                decode_for_post_text: Some(decode_esc_post),
                ..InlineHooks::simple(scan_esc, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const CREF: ElementSpec = ElementSpec {
            id: RuleId::CHAR_REFERENCE,
            name: "cref",
            phase: Phase::InlineLexical,
            feature: None,
            starts: ByteMask::of(b"&"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                post_text_mode: decoded_inline_post_text,
                decode_for_post_text: Some(decode_aux_post),
                ..InlineHooks::simple(scan_char_ref, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const NOTE_OPEN: ElementSpec = ElementSpec {
            id: RuleId::INLINE_NOTE_START,
            name: "note_open",
            phase: Phase::Bracket,
            feature: Some(Feature::InlineNotes),
            starts: ByteMask::of(b"^"),
            before: &[RuleId::IMAGE_START, RuleId::LINK_START, RuleId::LABEL_END],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                unpaired_prefix_len: 1,
                post_text_mode: transparent_post_text,
                ..InlineHooks::simple(scan_note_start, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const IMAGE_OPEN: ElementSpec = ElementSpec {
            id: RuleId::IMAGE_START,
            name: "image_open",
            phase: Phase::Bracket,
            feature: None,
            starts: ByteMask::of(b"!"),
            before: &[RuleId::LINK_START, RuleId::LABEL_END],
            after: &[RuleId::INLINE_NOTE_START],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                post_text_mode: opaque_after_inner_post_text,
                ..InlineHooks::simple(scan_image_start, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const LINK_OPEN: ElementSpec = ElementSpec {
            id: RuleId::LINK_START,
            name: "link_open",
            phase: Phase::Bracket,
            feature: None,
            starts: ByteMask::of(b"["),
            before: &[RuleId::LABEL_END],
            after: &[RuleId::IMAGE_START],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                forms_link: true,
                ..InlineHooks::simple(scan_link_start, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const KET: ElementSpec = ElementSpec {
            id: RuleId::LABEL_END,
            name: "ket",
            phase: Phase::Bracket,
            feature: None,
            starts: ByteMask::of(b"]"),
            before: &[],
            after: &[RuleId::LINK_START],
            requires: &[],
            block: None,
            inline: Some(InlineHooks::simple(scan_ket, Some(pair_ket))),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const ATTN: ElementSpec = ElementSpec {
            id: RuleId::ATTENTION,
            name: "attn",
            phase: Phase::Delimiter,
            feature: None,
            starts: ByteMask::of(b"*_"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                post_text_mode: transparent_post_text,
                ..InlineHooks::simple(scan_attention_mini, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };
        const POST: ElementSpec = ElementSpec {
            id: RuleId::EMAIL_AUTOLINK,
            name: "post",
            phase: Phase::PostText,
            feature: Some(Feature::AutolinkLiteral),
            starts: ByteMask::of(b"@"),
            before: &[],
            after: &[],
            requires: &[],
            block: None,
            inline: Some(InlineHooks {
                is_cross_seam_post_text: true,
                scan_post_text: Some(stub_scan_post_text),
                ..InlineHooks::simple(stub_noop_scan, None)
            }),
            semantic: STUB_INLINE_SEMANTIC,
        };

        let table = PhaseTable::compile(
            &[
                QUOTE, DIR_BOX, FENCE, SETEXT, THEMATIC, PARA, ESC, CREF, NOTE_OPEN, IMAGE_OPEN,
                LINK_OPEN, KET, ATTN, POST,
            ],
            all_features_mask(),
            &[],
        )
        .expect("mini dialect compiles");

        let samples = [
            // CommonMark Example 93: lazy `---` interrupts `BlockQuote` instead of folding Setext!
            "> foo\n---\n",
            // CommonMark Example 63: lazy `===` does NOT fold Setext; stays one multi-line paragraph!
            "> foo\n===\n",
            // Non-lazy Setext inside `BlockQuote` DOES promote `Paragraph` to `HeadingSetext`!
            "> foo\n> ---\n",
            // Raw fenced code retains interior blank lines without closing!
            "```\nline 1\n\nline 2\n```\n",
            // Intermediate `:::` closes inner `BlockQuote` before closing `DirectiveContainer`!
            ":::note\n> quoted\n:::\nafter\n",
            // `LinkBarrier` propagates past `Image` & `Span` (`[![a [b](c)](d)](e)`) while stopping at `InlineNote` (`[x ^[a [b](c)]](e)`),
            // plus online `_a [*b_ c*` vs `_a [*b_ c*](/url)`, plus decoded `a&#64;b.c` & `a\\@b.c`!
            "[![a [b](c)](d)](e) and [x ^[a [b](c)]](e) and _a [*b_ c* and _a [*b_ c*](/url) and a&#64;b.c and a\\@b.c\n",
        ];

        for doc in samples {
            let _ = run_mini_dialect_rules(doc, &table);
        }

        // Verify exact semantic invariants on the 6 key cases:
        // 1. `> foo\n---\n` -> `BLOCK_QUOTE(PARAGRAPH)` followed by top-level `THEMATIC_BREAK` (zero `HEADING_SETEXT`)!
        let o1 = run_mini_dialect_rules("> foo\n---\n", &table);
        assert!(o1.contains(&RuleId::THEMATIC_BREAK));
        assert!(!o1.contains(&RuleId::HEADING_SETEXT));

        // 2. `> foo\n===\n` -> single `PARAGRAPH` inside `BLOCK_QUOTE` (zero `HEADING_SETEXT`)!
        let o2 = run_mini_dialect_rules("> foo\n===\n", &table);
        assert_eq!(o2.iter().filter(|&&r| r == RuleId::PARAGRAPH).count(), 1);
        assert!(!o2.contains(&RuleId::HEADING_SETEXT));

        // 3. `> foo\n> ---\n` -> promoted to `HEADING_SETEXT` inside `BLOCK_QUOTE`!
        let o3 = run_mini_dialect_rules("> foo\n> ---\n", &table);
        assert!(o3.contains(&RuleId::HEADING_SETEXT));

        // 4. `[![a [b](c)](d)](e)` -> inner `[b](c)` Link + `![...](d)` Image, outer `[` is Unmatched/Unclosed (NOT Link)!
        let o4 = run_mini_dialect_rules("[![a [b](c)](d)](e)", &table);
        let link_enters = o4.iter().filter(|&&r| r == RuleId::LINK_START).count();
        let image_enters = o4.iter().filter(|&&r| r == RuleId::IMAGE_START).count();
        assert_eq!((link_enters, image_enters), (1, 1));

        // 5. `[x ^[a [b](c)]](e)` -> `InlineNote` stops `LinkBarrier`, so BOTH inner `[b](c)` AND outer `[x ...](e)` form `Link`s!
        let o5 = run_mini_dialect_rules("[x ^[a [b](c)]](e)", &table);
        let link_enters_5 = o5.iter().filter(|&&r| r == RuleId::LINK_START).count();
        assert_eq!(link_enters_5, 2);

        // 6. `a&#64;b.c and a\@b.c` -> TWO `EMAIL_AUTOLINK` nodes formed over decoded `@`!
        let o6 = run_mini_dialect_rules("a&#64;b.c and a\\@b.c", &table);
        let email_enters = o6.iter().filter(|&&r| r == RuleId::EMAIL_AUTOLINK).count();
        assert_eq!(email_enters, 2);
    }

    fn run_mini_dialect_rules(doc: &str, table: &PhaseTable) -> Vec<RuleId> {
        let store = TextStore::from_text(doc);
        let doc_len = store.len_bytes();
        let mut scanner = PieceScanner::new();
        let mut piece_start = 0usize;
        let mut slice = SliceResume::LINE_START;
        let mut containers: Vec<(ElemState, FlowKind)> = Vec::new();
        let mut leaf: Option<(ElemState, FlowKind)> = None;
        let mut in_prose = false;
        let mut peers: Vec<Option<ElemState>> = vec![None];
        let mut blanks: Vec<bool> = vec![false];
        let mut headed: Vec<bool> = vec![false];
        let mut open_cross_stack: Vec<u16> = Vec::new();
        let mut entered_rules: Vec<RuleId> = Vec::new();

        while piece_start < doc_len {
            let entry = PieceEntryRef {
                slice,
                containers: &containers,
                leaf,
                in_prose_body: in_prose,
                peers_at_depth: &peers,
                blanks_at_depth: &blanks,
                headed_at_depth: &headed,
            };
            let scan = scanner.scan_piece(
                (&store, table),
                piece_start,
                entry,
                (
                    SliceLimits {
                        prose_span: 512,
                        row_limits: (8, 512),
                        prior_cut: None,
                    },
                    PieceScanHooks::default(),
                ),
                false,
            );
            assert!(scan.piece_end > piece_start);
            assert_skeleton_partition_and_mates(
                &scan.tape,
                &scan.aux,
                scan.piece_end - piece_start,
                &mut open_cross_stack,
                &mut entered_rules,
            );
            for host in scan.hosts.iter() {
                let host_bounds = Bounds::new(
                    piece_start + host.rel_bounds.start,
                    piece_start + host.rel_bounds.end,
                );
                for ev in run_lone_inline_events(&store, table, host_bounds) {
                    if let super::probe::DraftEvent::Enter { state, .. } = ev {
                        entered_rules.push(state.rule);
                    }
                }
            }
            piece_start = scan.piece_end;
            slice = scan.exit_slice;
            containers.clear();
            containers.extend_from_slice(scan.exit_containers);
            leaf = scan.exit_leaf;
            in_prose = scan.in_prose_body;
            peers.clear();
            peers.extend_from_slice(scan.peers_at_depth);
            blanks.clear();
            blanks.extend_from_slice(scan.blanks_at_depth);
            headed.clear();
            headed.extend_from_slice(scan.headed_at_depth);
        }
        assert!(
            open_cross_stack.is_empty(),
            "all cross-piece Enters must Exit by EOF"
        );
        entered_rules
    }

    #[allow(clippy::cast_possible_truncation)]
    fn assert_skeleton_partition_and_mates(
        tape: &[crate::contract::TapeRec],
        aux: &crate::contract::TapeAux,
        piece_len: usize,
        open_cross_stack: &mut Vec<u16>,
        entered_rules: &mut Vec<RuleId>,
    ) {
        let mut cur = 0u32;
        let mut local_open: Vec<(usize, usize, u16)> = Vec::new();
        for (idx, rec) in tape.iter().enumerate() {
            if rec.tag.is_leaf() || rec.tag == RecTag::HOST {
                assert_eq!(
                    rec.rel_start, cur,
                    "leaf/host gap or overlap at tape[{idx}]: expected start {cur}, found {}",
                    rec.rel_start
                );
                assert!(rec.rel_end >= rec.rel_start);
                cur = rec.rel_end;
            } else if rec.tag == RecTag::ENTER {
                let slot = rec.link as usize;
                assert!(slot < aux.states.len());
                entered_rules.push(RuleId(rec.rule_or_depth));
                local_open.push((idx, slot, rec.rule_or_depth));
            } else if rec.tag == RecTag::EXIT {
                if rec.link != NONE_LINK && (rec.flag & EXIT_FOLDED) == 0 {
                    let (enter_idx, enter_slot, _) =
                        local_open.pop().expect("balanced local Enter before Exit");
                    assert_eq!(rec.link, enter_idx as u32);
                    assert_eq!(aux.mates[enter_slot], idx as u32);
                } else {
                    if (rec.flag & EXIT_FOLDED) != 0 {
                        assert!((rec.link as usize) < aux.states.len());
                    }
                    let _ = open_cross_stack
                        .pop()
                        .expect("open cross-piece Enter before Exit");
                }
            }
        }
        for &(_, enter_slot, rule) in &local_open {
            assert_eq!(aux.mates[enter_slot], NONE_LINK);
            open_cross_stack.push(rule);
        }
        assert_eq!(
            cur, piece_len as u32,
            "leaves and hosts must cover [0, piece_len)"
        );
    }
}
