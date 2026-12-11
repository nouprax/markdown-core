//! Pure `L2` callback traits, scoped probes, stack items, lowering contracts,
//! and [`TapeBuilder`] connecting the sole `L2` scheduler to isolated `L3`
//! syntax elements.

use crate::ast::{Attributes, Bounds, Kind, Node, Status};
use crate::contract::{
    DefKey, DefRecord, Feature, MarkRole, MarkState, Phase, RecTag, RuleId, TapeAux, TapeRec,
    EXIT_FOLDED, NONE_LINK,
};
pub use crate::contract::{ElemState, Miss, OwnerId};
use crate::sum::SumTree;
use crate::text::{HoleSlice, RopeCursor, TextStore};
use crate::util::parts::{skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos};

pub(crate) fn unescape_host_delim(text: &str, host_delim: Option<u8>) -> String {
    let Some(delim) = host_delim else {
        return text.to_string();
    };
    let delim_ch = char::from(delim);
    let mut needle = [0u8; 2];
    needle[0] = b'\\';
    needle[1] = delim;
    let Ok(pat) = core::str::from_utf8(&needle) else {
        return text.to_string();
    };
    if text.contains(pat) {
        let mut rep = [0u8; 4];
        text.replace(pat, delim_ch.encode_utf8(&mut rep))
    } else {
        text.to_string()
    }
}

/// Flag bit on `RecTag::EXIT` indicating an inherited frame closed at `prev_end < piece_bounds.start`.
pub const EXIT_BEFORE_PIECE: u8 = 2;
/// Flag bit on a delimiter leaf indicating it is the continuation slice of a token split across a piece cut.
pub const SPLIT_CONT_LEAF: u8 = 1 << 6;

/// 256-bit starter byte mask (`4 * u64`, `Copy`, `const`-constructible).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ByteMask(pub [u64; 4]);

impl ByteMask {
    pub const NONE: Self = Self([0; 4]);
    pub const ALL: Self = Self([u64::MAX; 4]);

    pub const fn of(bytes: &[u8]) -> Self {
        let mut bits = [0u64; 4];
        let mut idx = 0;
        while idx < bytes.len() {
            let byte = bytes[idx] as usize;
            bits[byte >> 6] |= 1u64 << (byte & 63);
            idx += 1;
        }
        Self(bits)
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }

    #[inline]
    pub const fn has(&self, byte: u8) -> bool {
        (self.0[(byte as usize) >> 6] & (1u64 << (byte & 63))) != 0
    }

    pub const fn first_shared(&self, other: &Self) -> Option<u8> {
        let mut limb = 0usize;
        while limb < 4 {
            let both = self.0[limb] & other.0[limb];
            if both != 0 {
                let mut bit = 0usize;
                while (both & (1u64 << bit)) == 0 {
                    bit += 1;
                }
                #[allow(clippy::cast_possible_truncation)]
                return Some(((limb << 6) | bit) as u8);
            }
            limb += 1;
        }
        None
    }

    pub fn to_vec(self) -> Vec<u8> {
        let mut out = Vec::new();
        for code in 0u16..256 {
            #[allow(clippy::cast_possible_truncation)]
            let byte = code as u8;
            if self.has(byte) {
                out.push(byte);
            }
        }
        out
    }
}

/// Candidate paired delimiter or bracket token emitted during inline scanning.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PairToken {
    pub rule: RuleId,
    pub group: u8,
    pub can_open: bool,
    pub can_close: bool,
    pub run_len: usize,
    pub flag: u16,
}

/// Coordinate-free open bracket record (zero byte offsets, zero stack heights).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StackBra {
    pub piece_owner: OwnerId,
    pub local_ord: u32,
    pub rule: RuleId,
    pub token: PairToken,
}

/// Bracket stack item stored in `SumTree<BraEntry>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BraEntry {
    Bra(StackBra),
    LinkBarrier,
}

/// Coordinate-free open attention delimiter record (`rem_len: usize` supports
/// unrestricted marker runs `>= 65,536` without truncation or saturation).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StackDelim {
    pub piece_owner: OwnerId,
    pub local_ord: u32,
    pub rem_len: usize,
    pub token: PairToken,
}

/// Attention stack item stored in `SumTree<DelimEntry>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelimEntry {
    Delim(StackDelim),
    ScopeFloor {
        piece_owner: OwnerId,
        local_ord: u32,
    },
    WordBreak,
}

/// Symmetric cross-piece endpoint pairing record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrossMate {
    pub local_ord: u32,
    pub mate_owner: OwnerId,
    pub mate_ord: u32,
    pub rule: RuleId,
    pub used_len: usize,
}

/// Coordinate-free bracket and lexical entry/exit state across pieces.
#[derive(Clone, Debug, Default)]
pub struct BraState {
    pub lex_mode: u8,
    pub entries: SumTree<BraEntry>,
}

/// Coordinate-free attention delimiter entry/exit state across pieces.
#[derive(Clone, Debug, Default)]
pub struct DelimState {
    pub entries: SumTree<DelimEntry>,
}

/// Associative lexical and bracket transfer record for a piece or subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BraFlow {
    pub text_entry_and_exit: bool,
    pub has_unmatched_ket_past_popped: bool,
    pub depends_on_bra_ctx: bool,
    pub recorded_bra_ctx: u8,
    pub popped_bras: u32,
}

/// Associative attention delimiter transfer record for a piece or subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DelimFlow {
    pub popped_delims: u32,
    pub exposed_delim_close_mask: u32,
    pub exposed_word_close_mask: u32,
}

/// Associative seam-bounded decoded email character summary.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmailStats {
    pub all_email_chars: bool,
    pub lead_email_len: u32,
    pub tail_email_len: u32,
    pub lead_has_at: bool,
    pub tail_has_at: bool,
    pub has_at: bool,
}

impl Default for EmailStats {
    fn default() -> Self {
        Self {
            all_email_chars: true,
            lead_email_len: 0,
            tail_email_len: 0,
            lead_has_at: false,
            tail_has_at: false,
            has_at: false,
        }
    }
}

/// Cross-piece GFM protocol / `www.` autolink literal extent result.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UrlExtent {
    pub end: usize,
    pub read_to: usize,
    pub valid: bool,
    pub hit_ket: bool,
}

/// Concrete `Copy` function-pointer lookup for resolved link and footnote definitions.
#[derive(Clone, Copy)]
pub struct DefLookup<'a> {
    data: *const (),
    call: fn(*const (), &DefKey) -> bool,
    marker: core::marker::PhantomData<&'a ()>,
}

impl<'a> DefLookup<'a> {
    pub const fn none() -> Self {
        fn vacant(_: *const (), _: &DefKey) -> bool {
            false
        }
        Self {
            data: core::ptr::null(),
            call: vacant,
            marker: core::marker::PhantomData,
        }
    }

    pub fn of<F: Fn(&DefKey) -> bool>(func: &'a F) -> Self {
        fn tramp<F: Fn(&DefKey) -> bool>(ptr: *const (), key: &DefKey) -> bool {
            let func = unsafe { &*(ptr.cast::<F>()) };
            func(key)
        }
        Self {
            data: core::ptr::from_ref(func).cast::<()>(),
            call: tramp::<F>,
            marker: core::marker::PhantomData,
        }
    }

    #[inline]
    pub fn has(&self, key: &DefKey) -> bool {
        (self.call)(self.data, key)
    }

    pub fn has_link_ref(&self, norm_label: &str) -> bool {
        self.has(&DefKey::LinkRef(norm_label.to_string()))
    }

    pub fn has_footnote(&self, norm_label: &str) -> bool {
        self.has(&DefKey::Footnote(norm_label.to_string()))
    }
}

/// Pure `L2` multi-piece closer and checkpoint seeker implemented by `TileTree` (`L4`)
/// and by `SliceAhead` in forced-cut tests.
pub trait SpanOps {
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds>;
    fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds>;
    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)>;
    fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds>;
    fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss>;
    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent;
    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize);
    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds>;
    fn load_bra_state(&self, host: Bounds) -> (usize, BraState);
    fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize>;
    fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState;
    fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize>;
}

struct SpanVtable {
    find_tick_run: fn(*const (), usize, usize, usize) -> Option<Bounds>,
    find_raw_close: fn(*const (), usize, u8, usize) -> Option<Bounds>,
    find_autolink_stop: fn(*const (), usize, usize) -> Option<(usize, u8)>,
    find_esc_close: fn(*const (), usize, u8, bool, usize) -> Option<Bounds>,
    find_raw_dest_stop: fn(*const (), usize, bool, usize) -> Result<usize, Miss>,
    find_url_extent: fn(*const (), usize, bool, usize) -> UrlExtent,
    scan_colon_email: fn(*const (), usize, usize) -> (bool, usize),
    bra_open_bounds: fn(*const (), OwnerId, u32) -> Option<Bounds>,
    load_bra_state: fn(*const (), Bounds) -> (usize, BraState),
    step_kept_bra_subtree: fn(*const (), usize, usize, &mut BraState) -> Option<usize>,
    load_delim_state: fn(*const (), Bounds, usize) -> DelimState,
    step_kept_delim_subtree: fn(*const (), usize, usize, &mut DelimState) -> Option<usize>,
}

/// Concrete `Copy` function-pointer wrapper around [`SpanOps`].
#[derive(Clone, Copy)]
pub struct SpanAhead<'a> {
    data: *const (),
    vtable: &'static SpanVtable,
    marker: core::marker::PhantomData<&'a ()>,
}

impl<'a> SpanAhead<'a> {
    pub fn of<S: SpanOps>(ops: &'a S) -> Self {
        fn find_tick_run<S: SpanOps>(
            ptr: *const (),
            from: usize,
            open_ticks: usize,
            host_end: usize,
        ) -> Option<Bounds> {
            unsafe { &*(ptr.cast::<S>()) }.find_tick_run(from, open_ticks, host_end)
        }
        fn find_raw_close<S: SpanOps>(
            ptr: *const (),
            from: usize,
            kind: u8,
            host_end: usize,
        ) -> Option<Bounds> {
            unsafe { &*(ptr.cast::<S>()) }.find_raw_close(from, kind, host_end)
        }
        fn find_autolink_stop<S: SpanOps>(
            ptr: *const (),
            from: usize,
            host_end: usize,
        ) -> Option<(usize, u8)> {
            unsafe { &*(ptr.cast::<S>()) }.find_autolink_stop(from, host_end)
        }
        fn find_esc_close<S: SpanOps>(
            ptr: *const (),
            from: usize,
            mode: u8,
            entry_escaped: bool,
            host_end: usize,
        ) -> Option<Bounds> {
            unsafe { &*(ptr.cast::<S>()) }.find_esc_close(from, mode, entry_escaped, host_end)
        }
        fn find_raw_dest_stop<S: SpanOps>(
            ptr: *const (),
            from: usize,
            entry_escaped: bool,
            host_end: usize,
        ) -> Result<usize, Miss> {
            unsafe { &*(ptr.cast::<S>()) }.find_raw_dest_stop(from, entry_escaped, host_end)
        }
        fn find_url_extent<S: SpanOps>(
            ptr: *const (),
            from: usize,
            stop_on_ket: bool,
            host_end: usize,
        ) -> UrlExtent {
            unsafe { &*(ptr.cast::<S>()) }.find_url_extent(from, stop_on_ket, host_end)
        }
        fn scan_colon_email<S: SpanOps>(
            ptr: *const (),
            after_colon: usize,
            limit: usize,
        ) -> (bool, usize) {
            unsafe { &*(ptr.cast::<S>()) }.scan_colon_email(after_colon, limit)
        }
        fn bra_open_bounds<S: SpanOps>(
            ptr: *const (),
            piece_owner: OwnerId,
            local_ord: u32,
        ) -> Option<Bounds> {
            unsafe { &*(ptr.cast::<S>()) }.bra_open_bounds(piece_owner, local_ord)
        }
        fn load_bra_state<S: SpanOps>(ptr: *const (), host: Bounds) -> (usize, BraState) {
            unsafe { &*(ptr.cast::<S>()) }.load_bra_state(host)
        }
        fn step_kept_bra_subtree<S: SpanOps>(
            ptr: *const (),
            at: usize,
            host_end: usize,
            state: &mut BraState,
        ) -> Option<usize> {
            unsafe { &*(ptr.cast::<S>()) }.step_kept_bra_subtree(at, host_end, state)
        }
        fn load_delim_state<S: SpanOps>(ptr: *const (), host: Bounds, from: usize) -> DelimState {
            unsafe { &*(ptr.cast::<S>()) }.load_delim_state(host, from)
        }
        fn step_kept_delim_subtree<S: SpanOps>(
            ptr: *const (),
            at: usize,
            host_end: usize,
            state: &mut DelimState,
        ) -> Option<usize> {
            unsafe { &*(ptr.cast::<S>()) }.step_kept_delim_subtree(at, host_end, state)
        }

        const fn build_vtable<S: SpanOps>() -> SpanVtable {
            SpanVtable {
                find_tick_run: find_tick_run::<S>,
                find_raw_close: find_raw_close::<S>,
                find_autolink_stop: find_autolink_stop::<S>,
                find_esc_close: find_esc_close::<S>,
                find_raw_dest_stop: find_raw_dest_stop::<S>,
                find_url_extent: find_url_extent::<S>,
                scan_colon_email: scan_colon_email::<S>,
                bra_open_bounds: bra_open_bounds::<S>,
                load_bra_state: load_bra_state::<S>,
                step_kept_bra_subtree: step_kept_bra_subtree::<S>,
                load_delim_state: load_delim_state::<S>,
                step_kept_delim_subtree: step_kept_delim_subtree::<S>,
            }
        }

        trait HasVtable {
            const VTABLE: SpanVtable;
        }
        impl<S: SpanOps> HasVtable for S {
            const VTABLE: SpanVtable = build_vtable::<S>();
        }

        Self {
            data: core::ptr::from_ref(ops).cast::<()>(),
            vtable: &<S as HasVtable>::VTABLE,
            marker: core::marker::PhantomData,
        }
    }

    pub fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        (self.vtable.find_tick_run)(self.data, from, open_ticks, host_end)
    }

    pub fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds> {
        (self.vtable.find_raw_close)(self.data, from, kind, host_end)
    }

    pub fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        (self.vtable.find_autolink_stop)(self.data, from, host_end)
    }

    pub fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds> {
        (self.vtable.find_esc_close)(self.data, from, mode, entry_escaped, host_end)
    }

    pub fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss> {
        (self.vtable.find_raw_dest_stop)(self.data, from, entry_escaped, host_end)
    }

    pub fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        (self.vtable.find_url_extent)(self.data, from, stop_on_ket, host_end)
    }

    pub fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        (self.vtable.scan_colon_email)(self.data, after_colon, limit)
    }

    pub fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        (self.vtable.bra_open_bounds)(self.data, piece_owner, local_ord)
    }

    pub fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        (self.vtable.load_bra_state)(self.data, host)
    }

    pub fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize> {
        (self.vtable.step_kept_bra_subtree)(self.data, at, host_end, state)
    }

    pub fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState {
        (self.vtable.load_delim_state)(self.data, host, from)
    }

    pub fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize> {
        (self.vtable.step_kept_delim_subtree)(self.data, at, host_end, state)
    }
}

/// Continuation class managed across lines and pieces by [`super::run::Kernel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlowKind {
    OneLine,
    /// Single-line container header (e.g. callout `[!NOTE] Title`) that leaves the enclosing
    /// container open to lazy continuation on the immediately following non-blank line.
    ContainerHeader,
    Container {
        indent_cols: u16,
    },
    RawLeaf {
        concrete: bool,
        closer_mask: u16,
    },
    Prose,
    TableRows,
}

/// Inline host slice scheduled inside a block construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostSpan {
    pub bounds: Bounds,
    pub slot: u16,
    pub host_delim: Option<u8>,
}

/// Pending tape event recorded into a transactional [`ClaimSink`] or [`InlineSink`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftEvent {
    Enter {
        start: usize,
        state: ElemState,
    },
    Exit {
        end: usize,
        rule: RuleId,
    },
    Leaf {
        bounds: Bounds,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        text_slot: u32,
    },
    Host(HostSpan),
}

/// Transactional scratch sink for one block callback invocation (`open` or `cont`).
#[derive(Clone, Debug, Default)]
pub struct ClaimSink {
    /// Optional events emitted onto a prior prose frame right before [`ProbeOutcome::FoldPrior`]
    /// (e.g. peeled `{attrs}` on the last line of a Setext heading).
    pub pre_events: Vec<DraftEvent>,
    pub events: Vec<DraftEvent>,
    pub defs: Vec<DefRecord>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
}

impl ClaimSink {
    pub fn clear(&mut self) {
        self.pre_events.clear();
        self.events.clear();
        self.defs.clear();
        self.texts.clear();
        self.attrs.clear();
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_text(&mut self, text: impl Into<Box<str>>) -> u32 {
        let slot = self.texts.len() as u32;
        self.texts.push(text.into());
        slot
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_attrs(&mut self, item: Attributes) -> u32 {
        let slot = self.attrs.len() as u32;
        self.attrs.push(item);
        slot
    }

    pub fn push_enter(&mut self, start: usize, state: ElemState) {
        self.events.push(DraftEvent::Enter { start, state });
    }

    pub fn push_exit(&mut self, end: usize, rule: RuleId) {
        self.events.push(DraftEvent::Exit { end, rule });
    }

    pub fn push_leaf(&mut self, bounds: Bounds, tag: RecTag, flag: u8, rule_or_depth: u16) {
        self.events.push(DraftEvent::Leaf {
            bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot: NONE_LINK,
        });
    }

    pub fn push_decoded(
        &mut self,
        bounds: Bounds,
        text: impl Into<Box<str>>,
        has_escapes: bool,
        rule: RuleId,
    ) {
        let slot = self.push_text(text);
        self.events.push(DraftEvent::Leaf {
            bounds,
            tag: RecTag::CONTENT,
            flag: u8::from(has_escapes),
            rule_or_depth: rule.0,
            text_slot: slot,
        });
    }

    pub fn push_host(&mut self, bounds: Bounds, slot: u16, host_delim: Option<u8>) {
        self.events.push(DraftEvent::Host(HostSpan {
            bounds,
            slot,
            host_delim,
        }));
    }

    pub fn push_def(&mut self, def: DefRecord) {
        self.defs.push(def);
    }

    pub fn push_parsed_attrs_frame(
        &mut self,
        attr_rule: RuleId,
        flag: u16,
        bounds: Bounds,
        parsed: crate::util::parts::ParsedAttrs,
    ) {
        let attr_slot = self.push_attrs(parsed.attrs);
        let mut anc_slot = parsed.anchor.map_or(NONE_LINK, |anc| self.push_text(anc));
        self.push_enter(
            bounds.start,
            ElemState {
                rule: attr_rule,
                flag,
                word_a: 0,
                word_b: 0,
                aux: (1u32 << 31) | attr_slot,
            },
        );
        if bounds.start < bounds.end {
            let open_end = (bounds.start + 1).min(bounds.end);
            let close_start = bounds.end.saturating_sub(1).max(open_end);
            self.push_leaf(
                Bounds::new(bounds.start, open_end),
                RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                0,
                attr_rule.0,
            );
            let mut cur_pos = open_end;
            for &(mark_at, role) in &parsed.inner_marks {
                if mark_at >= cur_pos && mark_at < close_start {
                    if cur_pos < mark_at {
                        self.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(cur_pos, mark_at),
                            tag: RecTag::CONTENT,
                            flag: u8::from(anc_slot != NONE_LINK),
                            rule_or_depth: attr_rule.0,
                            text_slot: anc_slot,
                        });
                        anc_slot = NONE_LINK;
                    }
                    self.push_leaf(
                        Bounds::new(mark_at, mark_at + 1),
                        RecTag::delimiter(role, MarkState::Paired),
                        0,
                        attr_rule.0,
                    );
                    cur_pos = mark_at + 1;
                }
            }
            if cur_pos < close_start || anc_slot != NONE_LINK {
                self.events.push(DraftEvent::Leaf {
                    bounds: Bounds::new(cur_pos, close_start.max(cur_pos)),
                    tag: RecTag::CONTENT,
                    flag: u8::from(anc_slot != NONE_LINK),
                    rule_or_depth: attr_rule.0,
                    text_slot: anc_slot,
                });
            }
            if close_start < bounds.end {
                self.push_leaf(
                    Bounds::new(close_start, bounds.end),
                    RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                    0,
                    attr_rule.0,
                );
            }
        }
        self.push_exit(bounds.end, attr_rule);
    }

    pub fn push_str_leaves(
        &mut self,
        bounds: Bounds,
        delims: &[(Bounds, MarkRole, MarkState)],
        default_tag: RecTag,
        owner_rule: RuleId,
    ) {
        if bounds.start >= bounds.end {
            return;
        }
        let mut cur_pos = bounds.start;
        for &(d_bounds, role, st) in delims {
            if cur_pos < d_bounds.start {
                self.push_leaf(
                    Bounds::new(cur_pos, d_bounds.start),
                    default_tag,
                    0,
                    owner_rule.0,
                );
            }
            self.push_leaf(d_bounds, RecTag::delimiter(role, st), 0, 0);
            cur_pos = d_bounds.end;
        }
        if cur_pos < bounds.end {
            self.push_leaf(
                Bounds::new(cur_pos, bounds.end),
                default_tag,
                0,
                owner_rule.0,
            );
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn append_from(&mut self, other: Self, into_pre_events: bool) {
        let text_base = self.texts.len() as u32;
        let attr_base = self.attrs.len() as u32;
        self.texts.extend(other.texts);
        self.attrs.extend(other.attrs);
        self.defs.extend(other.defs);

        let remap_event = |mut ev: DraftEvent| -> DraftEvent {
            match &mut ev {
                DraftEvent::Enter { state, .. } => {
                    if state.aux != NONE_LINK {
                        if (state.aux & (1u32 << 31)) != 0 {
                            let idx = state.aux & 0x7FFF_FFFF;
                            state.aux = (1u32 << 31) | (idx + attr_base);
                        } else {
                            state.aux += text_base;
                        }
                    }
                }
                DraftEvent::Leaf { text_slot, .. } => {
                    if *text_slot != NONE_LINK {
                        *text_slot += text_base;
                    }
                }
                DraftEvent::Exit { .. } | DraftEvent::Host(_) => {}
            }
            ev
        };

        let dst = if into_pre_events {
            &mut self.pre_events
        } else {
            &mut self.events
        };
        for ev in other.pre_events.into_iter().chain(other.events) {
            dst.push(remap_event(ev));
        }
    }
}

/// Scoped block probe passed from `Kernel` (`L2`) into [`BlockHooks`] (`L3`).
#[allow(clippy::struct_excessive_bools)]
pub struct BlockProbe<'a, 'b> {
    pub features: u64,
    pub table_opt: Option<&'a super::table::PhaseTable>,
    pub store: &'a TextStore,
    pub cursor: RopeCursor<'a>,
    pub line_bounds: Bounds,
    pub indent_cols: usize,
    pub start_col: usize,
    pub virt_spaces: u8,
    pub out_virt_spaces: u8,
    pub at_doc_start: bool,
    pub blank_before: bool,
    pub prose_open: bool,
    pub pierced: bool,
    pub active_flow: Option<FlowKind>,
    pub prior_peer: Option<ElemState>,
    pub uncontinued_container: Option<ElemState>,
    pub containers: &'b [ElemState],
    pub lazy_containers: &'b [ElemState],
    pub holes: HoleSlice<'b>,
    pub prose_lines: &'b [Bounds],
    pub prose_holes: HoleSlice<'b>,
    pub barren: &'b mut BarrenCache,
    pub sink: &'b mut ClaimSink,
}

impl BlockProbe<'_, '_> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
    }

    #[inline]
    pub fn has_rule(&self, id: RuleId) -> bool {
        self.table_opt.is_none_or(|t| t.has_rule(id))
    }

    #[inline]
    pub fn is_span_refused(&self, rule: RuleId, sub_mode: u8, at: usize, limit: usize) -> bool {
        self.barren.is_span_refused(rule, sub_mode, at, limit)
    }

    #[inline]
    pub fn mark_span_refused(
        &mut self,
        rule: RuleId,
        sub_mode: u8,
        from: usize,
        valid_to: usize,
        limit: usize,
    ) {
        self.barren
            .mark_span_refused(rule, sub_mode, from, valid_to, limit);
    }

    #[inline]
    pub fn prior_is_prose_fallback(&self) -> bool {
        let Some(prior) = self.prior_peer else {
            return false;
        };
        self.table_opt
            .is_some_and(|t| t.is_prose_fallback(prior.rule))
    }

    pub fn inline_crosses_cut(&self, bounds: Bounds, cut: usize) -> bool {
        let Some(table) = self.table_opt else {
            return false;
        };
        super::inline::inline_crosses_cut(self.store, table, bounds, self.holes, cut)
    }

    /// Simulates continuation of `stack` across `next_line` by invoking each container's
    /// registered [`BlockHooks::cont`] callback in [`PhaseTable`] (the single unified
    /// container state machine).
    pub fn continue_containers_on_line(
        &self,
        next_line: Bounds,
        stack: &[ElemState],
    ) -> Option<LinePos> {
        let table = self.table_opt?;
        let mut pos = next_line.start;
        let mut col = 1usize;
        let mut virt_spaces = 0u8;
        let mut ws_cache: Option<(usize, usize)> = None;
        let mut local_barren = BarrenCache::default();
        let mut scratch = ClaimSink::default();

        for &frame_state in stack {
            let spec = table.spec_of(frame_state.rule)?;
            let cont_fn = spec.block.and_then(|b| b.cont)?;
            let cur = self.store.cursor_in(Bounds::new(pos, next_line.end));
            let raw_indent =
                super::run::line_indent_at(cur, col + usize::from(virt_spaces), &mut ws_cache);
            let indent_cols = usize::from(virt_spaces) + raw_indent;
            scratch.clear();
            let mut child_probe = BlockProbe {
                features: self.features,
                table_opt: self.table_opt,
                store: self.store,
                cursor: cur,
                line_bounds: next_line,
                indent_cols,
                start_col: col,
                virt_spaces,
                out_virt_spaces: 0,
                at_doc_start: false,
                blank_before: false,
                prose_open: false,
                pierced: false,
                active_flow: None,
                prior_peer: None,
                uncontinued_container: None,
                containers: stack,
                lazy_containers: stack,
                holes: HoleSlice::NONE,
                prose_lines: &[],
                prose_holes: HoleSlice::NONE,
                barren: &mut local_barren,
                sink: &mut scratch,
            };
            match cont_fn(&mut child_probe, frame_state) {
                ContOutcome::Continue { next_pos, .. } => {
                    let next_pos = next_pos.max(pos).min(next_line.end);
                    col = super::run::advance_col_in(
                        self.store,
                        pos,
                        next_pos,
                        col,
                        virt_spaces,
                        child_probe.out_virt_spaces,
                    );
                    pos = next_pos;
                    virt_spaces = child_probe.out_virt_spaces;
                }
                ContOutcome::Close { .. } | ContOutcome::End { .. } => return None,
            }
        }
        Some(LinePos::new(pos, col, virt_spaces))
    }

    /// Continues `self.lazy_containers` on `next_line` via [`Self::continue_containers_on_line`]
    /// and verifies no new `Phase::Container` pierces at the resulting position.
    pub fn next_line_flow_pos(&self, next_line: Bounds) -> Option<LinePos> {
        let lp = self.continue_containers_on_line(next_line, self.lazy_containers)?;
        if let Some(table) = self.table_opt {
            let cur = self.store.cursor_in(Bounds::new(lp.pos, next_line.end));
            let first_byte = if lp.virt_spaces > 0 {
                Some(b' ')
            } else {
                cur.peek()
            };
            if let Some(byte) = first_byte {
                let (raw_indent, _) =
                    super::run::scan_indent(cur, lp.col + usize::from(lp.virt_spaces));
                let indent_cols = usize::from(lp.virt_spaces) + raw_indent;
                let (specs, cand_indices) = table.candidates_at(Phase::Container, byte);
                let mut local_barren = BarrenCache::default();
                let mut scratch = ClaimSink::default();
                for &spec_idx in cand_indices {
                    let spec = &specs[spec_idx as usize];
                    let Some(hooks) = spec.block else {
                        continue;
                    };
                    scratch.clear();
                    let mut child_probe = BlockProbe {
                        features: self.features,
                        table_opt: self.table_opt,
                        store: self.store,
                        cursor: cur,
                        line_bounds: next_line,
                        indent_cols,
                        start_col: lp.col,
                        virt_spaces: lp.virt_spaces,
                        out_virt_spaces: 0,
                        at_doc_start: false,
                        blank_before: false,
                        prose_open: true,
                        pierced: false,
                        active_flow: Some(FlowKind::Prose),
                        prior_peer: None,
                        uncontinued_container: None,
                        containers: self.lazy_containers,
                        lazy_containers: self.lazy_containers,
                        holes: HoleSlice::NONE,
                        prose_lines: &[],
                        prose_holes: HoleSlice::NONE,
                        barren: &mut local_barren,
                        sink: &mut scratch,
                    };
                    if matches!((hooks.open)(&mut child_probe), ProbeOutcome::Claim { .. }) {
                        return None;
                    }
                }
            }
        }
        Some(lp)
    }

    /// Checks whether any active `Phase::FlowLeaf` element with [`BlockHooks::preempts_container`]
    /// claims the current line starting at `at_pos` (e.g. thematic break `- - -` preempting list item).
    pub fn preempted_at_flow_leaf(&mut self, at_pos: usize) -> bool {
        let Some(table) = self.table_opt else {
            return false;
        };
        let Some(byte) = self.store.byte_at(at_pos) else {
            return false;
        };
        let (specs, cand_indices) = table.candidates_at(Phase::FlowLeaf, byte);
        let cur = self
            .store
            .cursor_in(Bounds::new(self.cursor.pos(), self.line_bounds.end));
        let mut scratch = ClaimSink::default();
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            if !hooks.preempts_container {
                continue;
            }
            scratch.clear();
            let mut child_probe = BlockProbe {
                features: self.features,
                table_opt: self.table_opt,
                store: self.store,
                cursor: cur,
                line_bounds: self.line_bounds,
                indent_cols: self.indent_cols,
                start_col: self.start_col,
                virt_spaces: self.virt_spaces,
                out_virt_spaces: 0,
                at_doc_start: self.at_doc_start,
                blank_before: self.blank_before,
                prose_open: self.prose_open,
                pierced: self.pierced,
                active_flow: self.active_flow,
                prior_peer: self.prior_peer,
                uncontinued_container: self.uncontinued_container,
                containers: self.containers,
                lazy_containers: self.lazy_containers,
                holes: self.holes,
                prose_lines: self.prose_lines,
                prose_holes: self.prose_holes,
                barren: &mut *self.barren,
                sink: &mut scratch,
            };
            if matches!((hooks.open)(&mut child_probe), ProbeOutcome::Claim { .. }) {
                return true;
            }
        }
        false
    }

    /// Checks whether any active `Phase::ContentDef` element claims `bounds` (used by `def_term`
    /// so `[ref]: url` yields to active reference definitions solely via [`PhaseTable`]).
    pub fn matches_content_def(&self, bounds: Bounds) -> bool {
        let Some(table) = self.table_opt else {
            return false;
        };
        let Some(byte) = self.store.byte_at(bounds.start) else {
            return false;
        };
        let (specs, cand_indices) = table.candidates_at(Phase::ContentDef, byte);
        let cur = self.store.cursor_in(bounds);
        let mut local_barren = BarrenCache::default();
        let mut scratch = ClaimSink::default();
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            scratch.clear();
            let mut child_probe = BlockProbe {
                features: self.features,
                table_opt: self.table_opt,
                store: self.store,
                cursor: cur,
                line_bounds: bounds,
                indent_cols: 0,
                start_col: 1,
                virt_spaces: 0,
                out_virt_spaces: 0,
                at_doc_start: false,
                blank_before: false,
                prose_open: false,
                pierced: false,
                active_flow: None,
                prior_peer: None,
                uncontinued_container: None,
                containers: self.containers,
                lazy_containers: self.lazy_containers,
                holes: HoleSlice::NONE,
                prose_lines: &[],
                prose_holes: HoleSlice::NONE,
                barren: &mut local_barren,
                sink: &mut scratch,
            };
            if let ProbeOutcome::Claim { next_pos, .. } = (hooks.open)(&mut child_probe) {
                if next_pos >= bounds.end {
                    return true;
                }
            }
        }
        false
    }

    /// Counts how many leading lines of `self.prose_lines` are consumed by active
    /// `Phase::ContentDef` rules in [`PhaseTable`].
    pub fn count_front_prose_defs(&self) -> usize {
        let Some(table) = self.table_opt else {
            return 0;
        };
        let def_specs = table.rules_in(Phase::ContentDef);
        if def_specs.is_empty() || self.prose_lines.is_empty() {
            return 0;
        }
        let prose_end = self.prose_lines[self.prose_lines.len() - 1].end;
        let mut line_idx = 0usize;
        let mut local_barren = BarrenCache::default();
        let mut scratch = ClaimSink::default();

        while line_idx < self.prose_lines.len() {
            let cur_line = self.prose_lines[line_idx];
            let (raw_indent, non_blank) =
                super::run::scan_indent(self.store.cursor_in(cur_line), 1);
            if raw_indent >= 4 || non_blank >= cur_line.end {
                break;
            }
            let Some(first_byte) = self.store.byte_at(non_blank) else {
                break;
            };
            let (specs, cand_indices) = table.candidates_at(Phase::ContentDef, first_byte);
            let mut matched_to: Option<usize> = None;
            for &spec_idx in cand_indices {
                let spec = &specs[spec_idx as usize];
                let Some(hooks) = spec.block else {
                    continue;
                };
                scratch.clear();
                let mut child_probe = BlockProbe {
                    features: self.features,
                    table_opt: self.table_opt,
                    store: self.store,
                    cursor: self.store.cursor_in(Bounds::new(cur_line.start, prose_end)),
                    line_bounds: Bounds::new(cur_line.start, prose_end),
                    indent_cols: raw_indent,
                    start_col: 1,
                    virt_spaces: 0,
                    out_virt_spaces: 0,
                    at_doc_start: false,
                    blank_before: false,
                    prose_open: false,
                    pierced: false,
                    active_flow: None,
                    prior_peer: None,
                    uncontinued_container: None,
                    containers: self.containers,
                    lazy_containers: self.lazy_containers,
                    holes: self.prose_holes,
                    prose_lines: &[],
                    prose_holes: HoleSlice::NONE,
                    barren: &mut local_barren,
                    sink: &mut scratch,
                };
                if let ProbeOutcome::Claim { next_pos, .. } = (hooks.open)(&mut child_probe) {
                    matched_to = Some(next_pos);
                    break;
                }
            }
            let Some(def_end) = matched_to else {
                break;
            };
            let mut next_idx = line_idx;
            while next_idx < self.prose_lines.len() && self.prose_lines[next_idx].end <= def_end {
                next_idx += 1;
            }
            if next_idx == line_idx {
                next_idx += 1;
            }
            line_idx = next_idx;
        }
        line_idx
    }

    /// Claims the current line as a fresh `FlowKind::Prose` block using the active
    /// prose fallback rule from [`PhaseTable`] (or refuses if none is enabled).
    pub fn claim_prose_fallback(&self) -> ProbeOutcome {
        if let Some(rule) = self
            .table_opt
            .and_then(super::table::PhaseTable::prose_fallback_rule)
        {
            ProbeOutcome::Claim {
                next_pos: self.line_bounds.end,
                read_to: self.line_bounds.end,
                state: ElemState {
                    rule,
                    ..ElemState::default()
                },
                flow: FlowKind::Prose,
            }
        } else {
            ProbeOutcome::Miss(Miss::Refused {
                at: self.line_bounds.end,
            })
        }
    }

    /// Dispatches single-line trailing `{attrs}` peeling through any active `Phase::InlineLexical`
    /// element implementing [`InlineHooks::peel_line_tail`], returning `Some((trimmed_content_end, attr_sink))`
    /// so the caller can emit `attr_sink` at its exact monotonic byte position via [`Self::emit_claim_sink`].
    pub fn peel_tail_inline_attrs(
        &self,
        content_start: usize,
        line_no_eol: usize,
        check_inline_cut: bool,
    ) -> Option<(usize, ClaimSink)> {
        let table = self.table_opt?;
        let mut scratch = ClaimSink::default();
        for spec in table.rules_in(Phase::InlineLexical) {
            let Some(peel_fn) = spec.inline.and_then(|h| h.peel_line_tail) else {
                continue;
            };
            scratch.clear();
            if let Some((text_end, attr_bounds)) =
                peel_fn(self.store, content_start, line_no_eol, &mut scratch)
            {
                if check_inline_cut
                    && self.inline_crosses_cut(
                        Bounds::new(content_start, attr_bounds.end),
                        attr_bounds.start,
                    )
                {
                    return None;
                }
                return Some((text_end, scratch));
            }
        }
        None
    }

    pub fn emit_claim_sink(&mut self, other: ClaimSink, into_pre_events: bool) {
        self.sink.append_from(other, into_pre_events);
    }

    /// Peels trailing `{attrs}` from the last buffered prose line (`self.prose_lines[front_def_lines..]`)
    /// into `self.sink.pre_events` when folding a prior prose block (e.g. Setext heading),
    /// returning `Some(trimmed_prose_end)` when attributes were peeled.
    pub fn peel_prior_prose_tail_attrs(&mut self, front_def_lines: usize) -> Option<usize> {
        let table = self.table_opt?;
        let active_lines = self.prose_lines.get(front_def_lines..)?;
        let last_idx = active_lines.len().checked_sub(1)?;
        let last_line = active_lines[last_idx];
        let last_no_eol = strip_line_end(self.store, last_line);
        let skip_holes = |mut pos: usize, limit: usize, holes: HoleSlice<'_>| -> usize {
            let idx = holes.partition_end_le(pos);
            for slot in &holes.spans()[idx..] {
                let h = slot.bounds;
                if h.start <= pos && pos < h.end {
                    pos = h.end.min(limit);
                } else {
                    break;
                }
            }
            pos
        };
        let last_start = skip_holes(last_line.start, last_no_eol, self.prose_holes);
        if last_start >= last_no_eol {
            return None;
        }

        let mut scratch = ClaimSink::default();
        for spec in table.rules_in(Phase::InlineLexical) {
            let Some(peel_fn) = spec.inline.and_then(|h| h.peel_line_tail) else {
                continue;
            };
            scratch.clear();
            let Some((text_end, attr_bounds)) =
                peel_fn(self.store, last_start, last_no_eol, &mut scratch)
            else {
                continue;
            };
            if self.inline_crosses_cut(
                Bounds::new(active_lines[0].start, attr_bounds.end),
                attr_bounds.start,
            ) {
                return None;
            }
            let first_ink = skip_spaces_tabs(self.store, last_start, attr_bounds.start);
            let trimmed_end = if text_end > first_ink {
                text_end
            } else if last_idx >= 1 {
                let prev_line = active_lines[last_idx - 1];
                let prev_no_eol = strip_line_end(self.store, prev_line);
                let prev_start = skip_holes(prev_line.start, prev_no_eol, self.prose_holes);
                let mut slashes = 0usize;
                let mut pos = prev_no_eol;
                while pos > prev_start && self.store.byte_at(pos - 1) == Some(b'\\') {
                    slashes += 1;
                    pos -= 1;
                }
                if slashes % 2 == 1 {
                    return None;
                }
                trim_end_spaces_tabs(self.store, prev_start, prev_no_eol)
            } else {
                active_lines[0].start
            };
            self.sink.append_from(scratch, true);
            return Some(trimmed_end);
        }
        None
    }

    #[inline]
    pub fn set_out_spaces(&mut self, spaces: u8) {
        self.out_virt_spaces = spaces;
    }

    pub fn emit_leaf(&mut self, bounds: Bounds, tag: RecTag, flag: u8, rule_or_depth: u16) {
        self.sink.push_leaf(bounds, tag, flag, rule_or_depth);
    }

    pub fn emit_delimiter(
        &mut self,
        bounds: Bounds,
        role: MarkRole,
        state: MarkState,
        owner_rule: RuleId,
    ) {
        self.sink
            .push_leaf(bounds, RecTag::delimiter(role, state), 0, owner_rule.0);
    }

    pub fn emit_decoded(
        &mut self,
        bounds: Bounds,
        text: impl Into<Box<str>>,
        has_escapes: bool,
        rule: RuleId,
    ) {
        self.sink.push_decoded(bounds, text, has_escapes, rule);
    }

    pub fn emit_enter(&mut self, start: usize, state: ElemState) {
        self.sink.push_enter(start, state);
    }

    pub fn emit_exit(&mut self, end: usize, rule: RuleId) {
        self.sink.push_exit(end, rule);
    }

    pub fn emit_host(&mut self, bounds: Bounds, slot: u16, host_delim: Option<u8>) {
        self.sink.push_host(bounds, slot, host_delim);
    }

    pub fn emit_def(&mut self, def: DefRecord) {
        self.sink.push_def(def);
    }

    pub fn push_text(&mut self, text: impl Into<Box<str>>) -> u32 {
        self.sink.push_text(text)
    }

    pub fn push_attrs(&mut self, item: Attributes) -> u32 {
        self.sink.push_attrs(item)
    }
}

/// Outcome of [`BlockHooks::open`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeOutcome {
    Claim {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
        flow: FlowKind,
    },
    FoldPrior {
        next_pos: usize,
        read_to: usize,
        updated_prior: ElemState,
        close_prior: bool,
        prose_end: Option<usize>,
    },
    Miss(Miss),
}

/// Outcome of [`BlockHooks::cont`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContOutcome {
    Continue { next_pos: usize, state: ElemState },
    Close { next_pos: usize, state: ElemState },
    End { read_to: usize },
}

/// Callback invoked when a prose fallback block closes to peel any trailing sidecar
/// (e.g. `#id#` block identifier at the end of a paragraph).
pub type PeelProseTailFn =
    fn(&TextStore, &[Bounds], HoleSlice<'_>, usize, &mut ClaimSink) -> Option<usize>;

/// Block-phase callback hooks and declarative properties on an [`ElementSpec`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
pub struct BlockHooks {
    pub open: fn(&mut BlockProbe<'_, '_>) -> ProbeOutcome,
    pub cont: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> ContOutcome>,
    pub is_prose_fallback: bool,
    pub is_blank_line: bool,
    pub preempts_container: bool,
    pub excludes_tail_blanks: bool,
    pub host_delim: Option<u8>,
    pub peel_prose_tail: Option<PeelProseTailFn>,
}

impl BlockHooks {
    pub const fn simple(
        open: fn(&mut BlockProbe<'_, '_>) -> ProbeOutcome,
        cont: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> ContOutcome>,
    ) -> Self {
        Self {
            open,
            cont,
            is_prose_fallback: false,
            is_blank_line: false,
            preempts_container: false,
            excludes_tail_blanks: false,
            host_delim: None,
            peel_prose_tail: None,
        }
    }
}

/// Transactional scratch sink for one inline callback invocation (`scan`).
#[derive(Clone, Debug, Default)]
pub struct InlineSink {
    pub events: Vec<DraftEvent>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
    pub post_marks: Vec<(Bounds, RecTag, u16)>,
}

impl InlineSink {
    pub fn clear(&mut self) {
        self.events.clear();
        self.texts.clear();
        self.attrs.clear();
        self.unresolved_defs.clear();
        self.post_marks.clear();
    }

    pub fn push_unresolved_def(&mut self, probed_def: DefKey, label_bounds: Bounds) {
        self.unresolved_defs.push((probed_def, label_bounds));
    }

    pub fn push_post_mark(&mut self, bounds: Bounds, tag: RecTag, rule: RuleId) {
        if bounds.start < bounds.end {
            self.post_marks.push((bounds, tag, rule.0));
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_text(&mut self, text: impl Into<Box<str>>) -> u32 {
        let slot = self.texts.len() as u32;
        self.texts.push(text.into());
        slot
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_attrs(&mut self, item: Attributes) -> u32 {
        let slot = self.attrs.len() as u32;
        self.attrs.push(item);
        slot
    }

    pub fn push_leaf(&mut self, bounds: Bounds, tag: RecTag, flag: u8, rule_or_depth: u16) {
        self.events.push(DraftEvent::Leaf {
            bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot: NONE_LINK,
        });
    }

    pub fn push_parsed_attrs_leaves(
        &mut self,
        attr_rule: RuleId,
        bounds: Bounds,
        inner_marks: &[(usize, MarkRole)],
        mut anc_slot: u32,
    ) {
        if bounds.start >= bounds.end {
            return;
        }
        let open_end = (bounds.start + 1).min(bounds.end);
        let close_start = bounds.end.saturating_sub(1).max(open_end);
        self.push_leaf(
            Bounds::new(bounds.start, open_end),
            RecTag::delimiter(MarkRole::Open, MarkState::Paired),
            0,
            attr_rule.0,
        );
        let mut cur_pos = open_end;
        for &(mark_at, role) in inner_marks {
            if mark_at >= cur_pos && mark_at < close_start {
                if cur_pos < mark_at {
                    self.events.push(DraftEvent::Leaf {
                        bounds: Bounds::new(cur_pos, mark_at),
                        tag: RecTag::CONTENT,
                        flag: u8::from(anc_slot != NONE_LINK),
                        rule_or_depth: attr_rule.0,
                        text_slot: anc_slot,
                    });
                    anc_slot = NONE_LINK;
                }
                self.push_leaf(
                    Bounds::new(mark_at, mark_at + 1),
                    RecTag::delimiter(role, MarkState::Paired),
                    0,
                    attr_rule.0,
                );
                cur_pos = mark_at + 1;
            }
        }
        if cur_pos < close_start || anc_slot != NONE_LINK {
            self.events.push(DraftEvent::Leaf {
                bounds: Bounds::new(cur_pos, close_start.max(cur_pos)),
                tag: RecTag::CONTENT,
                flag: u8::from(anc_slot != NONE_LINK),
                rule_or_depth: attr_rule.0,
                text_slot: anc_slot,
            });
        }
        if close_start < bounds.end {
            self.push_leaf(
                Bounds::new(close_start, bounds.end),
                RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                0,
                attr_rule.0,
            );
        }
    }

    pub fn push_parsed_attrs_frame(
        &mut self,
        attr_rule: RuleId,
        flag: u16,
        bounds: Bounds,
        parsed: crate::util::parts::ParsedAttrs,
    ) {
        let attr_slot = self.push_attrs(parsed.attrs);
        let anc_slot = parsed.anchor.map_or(NONE_LINK, |anc| self.push_text(anc));
        self.events.push(DraftEvent::Enter {
            start: bounds.start,
            state: ElemState {
                rule: attr_rule,
                flag,
                word_a: 0,
                word_b: 0,
                aux: (1u32 << 31) | attr_slot,
            },
        });
        self.push_parsed_attrs_leaves(attr_rule, bounds, &parsed.inner_marks, anc_slot);
        self.events.push(DraftEvent::Exit {
            end: bounds.end,
            rule: attr_rule,
        });
    }

    pub fn push_str_leaves(
        &mut self,
        bounds: Bounds,
        delims: &[(Bounds, MarkRole, MarkState)],
        default_tag: RecTag,
        owner_rule: RuleId,
    ) {
        if bounds.start >= bounds.end {
            return;
        }
        let mut cur_pos = bounds.start;
        for &(d_bounds, role, st) in delims {
            if cur_pos < d_bounds.start {
                self.push_leaf(
                    Bounds::new(cur_pos, d_bounds.start),
                    default_tag,
                    0,
                    owner_rule.0,
                );
            }
            self.push_leaf(d_bounds, RecTag::delimiter(role, st), 0, 0);
            cur_pos = d_bounds.end;
        }
        if cur_pos < bounds.end {
            self.push_leaf(
                Bounds::new(cur_pos, bounds.end),
                default_tag,
                0,
                owner_rule.0,
            );
        }
    }
}

/// Scoped inline probe passed from `Kernel` (`L2`) into [`InlineHooks`] (`L3`).
#[allow(clippy::struct_excessive_bools)]
pub struct InlineProbe<'a, 'b> {
    pub rule: RuleId,
    pub features: u64,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub host_delim: Option<u8>,
    pub in_label: bool,
    pub in_bracket: bool,
    pub after_note_open: bool,
    pub prev_attaches_attrs: bool,
    pub prev_is_escape: bool,
    pub prev_scalar: Option<char>,
    pub prev_atom: Option<RuleId>,
    pub prev_plain_dollars: usize,
    pub opened_end: Option<usize>,
    pub ahead: SpanAhead<'b>,
    pub defs: DefLookup<'b>,
    pub barren: &'b mut BarrenCache,
    pub sink: &'b mut InlineSink,
}

impl InlineProbe<'_, '_> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
    }

    pub fn unescape_host(&self, text: &str) -> String {
        unescape_host_delim(text, self.host_delim)
    }

    /// Records that the opener prefix `[start..open_end)` of this inline construct is whole
    /// (matching `Tokenizer::opened`), so if completion fails it is ranked and emitted as an
    /// unclosed marker (`Miss::Exhausted`) or literal marker (`Miss::Refused`).
    #[inline]
    pub fn note_opened(&mut self, open_end: usize) {
        self.opened_end = Some(open_end);
    }

    #[inline]
    pub fn is_mode_barren(&self, sub_mode: u8, from: usize) -> bool {
        self.barren
            .is_mode_barren(self.rule, sub_mode, from, self.host_bounds.end)
    }

    #[inline]
    pub fn mark_mode_barren(&mut self, sub_mode: u8, from: usize) {
        self.barren
            .mark_mode_barren(self.rule, sub_mode, from, self.host_bounds.end);
    }

    pub fn emit_leaf(&mut self, bounds: Bounds, tag: RecTag, flag: u8, rule_or_depth: u16) {
        self.sink.events.push(DraftEvent::Leaf {
            bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot: NONE_LINK,
        });
    }

    pub fn emit_content(&mut self, bounds: Bounds, has_escapes: bool) {
        self.emit_leaf(bounds, RecTag::CONTENT, u8::from(has_escapes), 0);
    }

    pub fn emit_decoded(&mut self, bounds: Bounds, text: impl Into<Box<str>>, has_escapes: bool) {
        let slot = self.sink.push_text(text);
        self.sink.events.push(DraftEvent::Leaf {
            bounds,
            tag: RecTag::CONTENT,
            flag: u8::from(has_escapes),
            rule_or_depth: 0,
            text_slot: slot,
        });
    }

    pub fn emit_delimiter(
        &mut self,
        bounds: Bounds,
        role: MarkRole,
        state: MarkState,
        owner_rule: RuleId,
    ) {
        self.emit_leaf(bounds, RecTag::delimiter(role, state), 0, owner_rule.0);
    }

    pub fn push_text(&mut self, text: impl Into<Box<str>>) -> u32 {
        self.sink.push_text(text)
    }

    pub fn push_attrs(&mut self, item: Attributes) -> u32 {
        self.sink.push_attrs(item)
    }
}

/// Outcome of [`InlineHooks::scan`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InlineOutcome {
    Atom {
        next_pos: usize,
        read_to: usize,
        state: ElemState,
    },
    Candidate {
        next_pos: usize,
        read_to: usize,
        token: PairToken,
    },
    /// Consumes `[pos..next_pos)` as plain text while recording `read_to` lookahead.
    Plain {
        next_pos: usize,
        read_to: usize,
    },
    Miss(Miss),
}

/// Context passed to [`InlineHooks::pair`] when evaluating `(open, close)`.
pub struct PairCheck<'a, 'b> {
    pub features: u64,
    pub table_opt: Option<&'a super::table::PhaseTable>,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub open_bounds: Option<Bounds>,
    pub close_bounds: Bounds,
    pub has_inner_link: bool,
    pub opaque_spans: &'b [(Bounds, Option<RuleId>)],
    pub opaque_from: usize,
    pub ahead: SpanAhead<'b>,
    pub defs: DefLookup<'b>,
    pub sink: &'b mut InlineSink,
}

impl PairCheck<'_, '_> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
    }

    #[inline]
    pub fn has_rule(&self, id: RuleId) -> bool {
        self.table_opt.is_none_or(|t| t.has_rule(id))
    }
}

/// Verdict of [`InlineHooks::pair`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairVerdict {
    Paired {
        state: ElemState,
        open_take: usize,
        close_take: usize,
        suffix_end: Option<usize>,
        read_to: usize,
        forms_link: bool,
        lone_close: bool,
    },
    UnclosedSuffix {
        extra_close_len: usize,
        quote_marks: Vec<usize>,
        read_to: usize,
    },
    Unresolved {
        probed_def: Option<(DefKey, Bounds)>,
        literal_marks: Vec<usize>,
        read_to: usize,
    },
    Pass,
}

/// Stage-C `Phase::PostText` visibility declared by an [`ElementSpec`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostTextMode {
    /// Post-text scanning skips the entire construct.
    Opaque,
    /// Post-text scanning traverses inside the construct's prose children.
    Transparent,
    /// Transparent inside the label before [`MarkRole::Inner`], opaque inside the resource/ref tail.
    OpaqueAfterInner,
    /// Decoded into the post-text prose stream via [`InlineHooks::decode_for_post_text`].
    DecodedInline,
}

const fn default_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::Opaque
}

/// One construct match discovered over a decoded `Phase::PostText` run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostTextHit {
    pub decoded_bounds: Bounds,
    pub flag: u16,
    pub aux_text: Option<Box<str>>,
}

/// `Phase::PostText` recognizer callback over a contiguous decoded byte run.
pub type ScanPostTextFn = fn(u64, &[u8], &mut Vec<PostTextHit>);

/// Info record of one Stage-A lexical item passed to [`InlineHooks::settle_brackets`].
#[derive(Clone, Copy, Debug)]
pub struct BraItemInfo {
    pub bounds: Bounds,
    pub open_ord: Option<u32>,
    pub close_ord: Option<u32>,
    pub atom_rule: Option<RuleId>,
    pub is_plain_text: bool,
}

/// Mutable formed-bracket entry passed into [`InlineHooks::settle_brackets`].
#[derive(Clone, Copy, Debug)]
pub struct SettledBra {
    pub open_ord: u32,
    pub close_ord: u32,
    pub open_bounds: Bounds,
    pub close_bounds: Bounds,
    pub suffix_end: usize,
    pub state: ElemState,
    pub lone_close: bool,
    pub alive: bool,
}

/// Single-line trailing `{attrs}` peeler signature on [`InlineHooks`].
pub type PeelLineTailFn = fn(&TextStore, usize, usize, &mut ClaimSink) -> Option<(usize, Bounds)>;

/// Post-Stage-A nested bracket state reconciliation hook.
pub type SettleBracketsFn = fn(&TextStore, HoleSlice<'_>, &[BraItemInfo], &mut [SettledBra]);

pub const fn accepts_inline_attrs(_: ElemState) -> bool {
    true
}

pub const fn no_inline_attrs(_: ElemState) -> bool {
    false
}

/// Callback hook decoding an inline element's text into the Stage-C post-text buffer.
pub type DecodePostTextFn = fn(&TextStore, &TapeAux, ElemState, Bounds, &mut Vec<u8>);

/// Inline-phase callback hooks and declarative properties on an [`ElementSpec`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
pub struct InlineHooks {
    pub scan: fn(&mut InlineProbe<'_, '_>) -> InlineOutcome,
    pub pair: Option<fn(&mut PairCheck<'_, '_>, PairToken, PairToken) -> PairVerdict>,
    pub depends_on_bra_ctx_bytes: ByteMask,
    pub is_word_break: bool,
    pub forms_link: bool,
    pub splits_section_scope: bool,
    pub attaches_inline_attrs: fn(ElemState) -> bool,
    pub absorbs_tail_attrs: bool,
    pub is_tail_space_break: bool,
    pub unpaired_prefix_len: u8,
    pub post_text_mode: fn(ElemState) -> PostTextMode,
    pub decode_for_post_text: Option<DecodePostTextFn>,
    pub scan_post_text: Option<ScanPostTextFn>,
    pub peel_line_tail: Option<PeelLineTailFn>,
    pub splits_scope_on_semi: Option<fn(ElemState) -> bool>,
    pub settle_brackets: Option<SettleBracketsFn>,
}

impl InlineHooks {
    pub const fn simple(
        scan: fn(&mut InlineProbe<'_, '_>) -> InlineOutcome,
        pair: Option<fn(&mut PairCheck<'_, '_>, PairToken, PairToken) -> PairVerdict>,
    ) -> Self {
        Self {
            scan,
            pair,
            depends_on_bra_ctx_bytes: ByteMask::NONE,
            is_word_break: false,
            forms_link: false,
            splits_section_scope: false,
            attaches_inline_attrs: no_inline_attrs,
            absorbs_tail_attrs: true,
            is_tail_space_break: false,
            unpaired_prefix_len: 0,
            post_text_mode: default_post_text_mode,
            decode_for_post_text: None,
            scan_post_text: None,
            peel_line_tail: None,
            splits_scope_on_semi: None,
            settle_brackets: None,
        }
    }
}

/// One tape leaf record materialized during [`super::walk::TapeWalker`] lowering.
#[derive(Clone, Debug)]
pub struct WalkLeaf {
    pub bounds: Bounds,
    pub tag: RecTag,
    pub flag: u8,
    pub rule_or_depth: u16,
    pub text: Option<Box<str>>,
}

/// Structural lowering role declared on [`SemanticHooks`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElemRole {
    Metadata,
    BlankLine,
    Block,
    BlockSidecar,
    Inline,
    InlineSidecar,
}

/// Sidecar payload emitted by a [`ElemRole::BlockSidecar`] or block-attached attribute frame.
#[derive(Clone, Debug)]
pub enum BlockSidecar {
    Attrs {
        anchor: Option<String>,
        attrs: Attributes,
    },
    BlockId {
        id: String,
        token_bounds: Bounds,
    },
    TaskStatus(Status),
    ContainerHeader {
        variant: Option<String>,
        collapsed: Option<bool>,
        title: Option<Vec<Node>>,
        anchor: Option<String>,
        attrs: Attributes,
    },
}

/// Inline lowering action produced by [`SemanticHooks::lower_inline`].
#[derive(Clone, Debug)]
pub enum InlineNodeAction {
    Node(Node),
    AppendText {
        literal: String,
        written: bool,
    },
    SpaceHardBreak(Kind),
    EscapeHardBreak(Kind),
    InlineAttrs {
        anchor: Option<String>,
        attrs: Attributes,
        fallback_literal: String,
    },
}

/// Net unmatched bracket transition `(closes, opens)` across an inline leaf or transparent child.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BraDelta {
    pub closes: u32,
    pub opens: u32,
}

impl BraDelta {
    pub const VACANT: Self = Self {
        closes: 0,
        opens: 0,
    };
    pub const OPEN: Self = Self {
        closes: 0,
        opens: 1,
    };
    pub const CLOSE: Self = Self {
        closes: 1,
        opens: 0,
    };

    #[inline]
    #[must_use]
    pub const fn combine(self, next: Self) -> Self {
        if self.opens >= next.closes {
            Self {
                closes: self.closes,
                opens: self.opens - next.closes + next.opens,
            }
        } else {
            Self {
                closes: self.closes + (next.closes - self.opens),
                opens: next.opens,
            }
        }
    }

    #[inline]
    #[must_use]
    pub const fn step_depth(self, depth: usize) -> usize {
        depth.saturating_sub(self.closes as usize) + (self.opens as usize)
    }
}

/// Computes the unmatched [`Phase::Bracket`] transition of a single [`WalkLeaf`].
#[inline]
#[must_use]
pub fn leaf_bra_delta(table: Option<&super::table::PhaseTable>, leaf: &WalkLeaf) -> BraDelta {
    let Some((role, mstate)) = leaf.tag.as_delimiter() else {
        return BraDelta::VACANT;
    };
    if mstate == MarkState::Paired {
        return BraDelta::VACANT;
    }
    let is_bracket = table
        .and_then(|t| t.spec_of(RuleId(leaf.rule_or_depth)))
        .is_some_and(|s| s.phase == Phase::Bracket);
    if !is_bracket {
        return BraDelta::VACANT;
    }
    match role {
        MarkRole::Open => BraDelta::OPEN,
        MarkRole::Close | MarkRole::Inner => BraDelta::CLOSE,
    }
}

/// Lowered frame item passed bottom-up from child frames to parent frames in [`super::walk::TapeWalker`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct BuiltChild {
    pub rule: RuleId,
    pub role: ElemRole,
    pub state: ElemState,
    pub raw_bounds: Bounds,
    pub bra_delta: BraDelta,
    pub node: Option<Node>,
    pub inline_action: Option<InlineNodeAction>,
    pub sidecar: Option<BlockSidecar>,
    pub peeled_block_id: Option<(Bounds, String)>,
    pub absorbs_tail_blank: bool,
    pub accepts_tail_block_id: bool,
    pub suppress_delimiters: bool,
    pub untrimmed_content_end: Option<usize>,
    pub has_inner_loose: bool,
    pub has_tail_blank: bool,
    pub def_body_lead_end: Option<usize>,
    pub tail_blank_end: Option<usize>,
}

impl BuiltChild {
    pub fn block_node(rule: RuleId, state: ElemState, raw_bounds: Bounds, node: Node) -> Self {
        let end = node.span.end;
        Self {
            rule,
            role: ElemRole::Block,
            state,
            raw_bounds,
            bra_delta: BraDelta::VACANT,
            node: Some(node),
            inline_action: None,
            sidecar: None,
            peeled_block_id: None,
            absorbs_tail_blank: false,
            accepts_tail_block_id: false,
            suppress_delimiters: false,
            untrimmed_content_end: Some(end),
            has_inner_loose: false,
            has_tail_blank: false,
            def_body_lead_end: None,
            tail_blank_end: None,
        }
    }

    /// Builds a container [`BuiltChild`] from its assembled [`BlockSeqOut`], uniformly
    /// propagating inner looseness and (when `carries_tail_blank` is `true`, e.g. unclosed
    /// directive containers and list items) trailing blank lines to enclosing list tightness.
    pub fn from_block_seq(
        rule: RuleId,
        state: ElemState,
        raw_bounds: Bounds,
        node: Node,
        seq: &BlockSeqOut,
        carries_tail_blank: bool,
    ) -> Self {
        let mut built = Self::block_node(rule, state, raw_bounds, node);
        built.has_inner_loose = seq.has_inner_loose;
        if carries_tail_blank {
            built.has_tail_blank = seq.has_tail_blank;
            built.tail_blank_end = seq.tail_blank_end;
        }
        built
    }

    pub fn inline_action(
        rule: RuleId,
        elem_role: ElemRole,
        state: ElemState,
        raw_bounds: Bounds,
        action: InlineNodeAction,
    ) -> Self {
        Self {
            rule,
            role: elem_role,
            state,
            raw_bounds,
            bra_delta: BraDelta::VACANT,
            node: None,
            inline_action: Some(action),
            sidecar: None,
            peeled_block_id: None,
            absorbs_tail_blank: false,
            accepts_tail_block_id: false,
            suppress_delimiters: false,
            untrimmed_content_end: None,
            has_inner_loose: false,
            has_tail_blank: false,
            def_body_lead_end: None,
            tail_blank_end: None,
        }
    }

    pub fn sidecar(
        rule: RuleId,
        elem_role: ElemRole,
        state: ElemState,
        raw_bounds: Bounds,
        sidecar: BlockSidecar,
    ) -> Self {
        Self {
            rule,
            role: elem_role,
            state,
            raw_bounds,
            bra_delta: BraDelta::VACANT,
            node: None,
            inline_action: None,
            sidecar: Some(sidecar),
            peeled_block_id: None,
            absorbs_tail_blank: false,
            accepts_tail_block_id: false,
            suppress_delimiters: false,
            untrimmed_content_end: None,
            has_inner_loose: false,
            has_tail_blank: false,
            def_body_lead_end: None,
            tail_blank_end: None,
        }
    }

    pub fn blank_line(rule: RuleId, state: ElemState, raw_bounds: Bounds) -> Self {
        Self {
            rule,
            role: ElemRole::BlankLine,
            state,
            raw_bounds,
            bra_delta: BraDelta::VACANT,
            node: None,
            inline_action: None,
            sidecar: None,
            peeled_block_id: None,
            absorbs_tail_blank: false,
            accepts_tail_block_id: false,
            suppress_delimiters: false,
            untrimmed_content_end: None,
            has_inner_loose: false,
            has_tail_blank: false,
            def_body_lead_end: None,
            tail_blank_end: None,
        }
    }
}

/// Assembled block sequence returned by [`LowerView::assemble_blocks`].
#[derive(Debug, Default)]
pub struct BlockSeqOut {
    pub metadata: Option<Box<Node>>,
    pub content: Vec<Node>,
    pub has_inner_loose: bool,
    pub has_tail_blank: bool,
    pub tail_blank_end: Option<usize>,
    pub last_untrimmed_end: Option<usize>,
}

/// Environment passed to [`SemanticHooks::group_blocks`].
pub struct BlockGroupEnv<'a> {
    pub store: &'a TextStore,
    pub table: &'a super::table::PhaseTable,
    pub holes: HoleSlice<'a>,
    pub doc_len: usize,
    pub seq_limit: usize,
}

impl BlockGroupEnv<'_> {
    pub fn leaf_span(&self, start: usize, end: usize) -> Bounds {
        leaf_span_around_holes(start, end, self.holes)
    }
}

/// Mutable sequence state passed into [`SemanticHooks::group_blocks`].
#[allow(clippy::struct_excessive_bools)]
pub struct BlockSeqState<'a> {
    pub out: Vec<Node>,
    pub out_accepts_block_id: bool,
    pub out_absorbs_tail_blank: bool,
    pub last_untrimmed_end: Option<usize>,
    pub out_had_tail_blank: bool,
    pub can_extend_blank_tail: bool,
    pub seen_blank_after_open: bool,
    pub saw_first_non_blank: bool,
    pub inner_loose: bool,
    pub tail_blank: bool,
    pub last_blank_no_eol: Option<usize>,
    pub item_first_line_hook: Option<(usize, &'a mut Option<String>)>,
}

/// Coalesced plain-text draft during inline host assembly.
#[derive(Clone, Debug)]
pub struct TextDraft {
    pub start: usize,
    pub end: usize,
    pub literal: String,
    pub tail_spaces: usize,
}

/// Block sequence grouping callback (e.g. `list_item` -> `List`, `def_term` -> `DefinitionList`,
/// standalone `block_id` attachment, first-line `paragraph` `#id#` attachment).
///
/// Returns `Some(next_idx)` when handled, or `None` to fall back to default single-block emission.
pub type GroupBlocksFn =
    fn(&BlockGroupEnv<'_>, &mut [BuiltChild], usize, &mut BlockSeqState<'_>) -> Option<usize>;

/// Custom block frame lowerer receiving the full frame children & leaves.
pub type LowerBlockFn =
    fn(&LowerView<'_>, ElemState, Vec<BuiltChild>, Option<String>, Attributes) -> BuiltChild;

/// Custom inline frame lowerer receiving the full frame children & leaves.
pub type LowerInlineFn =
    fn(&LowerView<'_>, ElemState, Vec<BuiltChild>, Option<String>, Attributes) -> InlineNodeAction;

/// Reopened cross-piece `FoldPrior` extender (e.g. GFM table body rows across piece seams).
pub type ExtendFoldedFn = fn(&mut Node, ElemState, Vec<BuiltChild>, usize);

/// Sibling inline coalescing callback (e.g. Pandoc `@author [p. 4]` citation tail fusion).
///
/// Returns `None` if `node` was fused into `nodes`, or `Some(node)` to push `node` normally.
pub type CoalesceInlineFn = fn(
    ElemState,
    Node,
    &mut Vec<Node>,
    &mut Option<RuleId>,
    &mut Option<TextDraft>,
    HoleSlice<'_>,
) -> Option<Node>;

pub fn leaf_span_around_holes(start: usize, end: usize, holes: HoleSlice<'_>) -> Bounds {
    let end = end.max(start);
    let mut from = start;
    let first = holes.partition_end_le(from);
    for slot in &holes.spans()[first..] {
        let hole = slot.bounds;
        if hole.start > from {
            break;
        }
        from = hole.end.min(end);
    }
    Bounds::new(from, end)
}

/// Read-only lowering view passed into [`SemanticHooks`].
pub struct LowerView<'a> {
    pub text: &'a TextStore,
    pub table_opt: Option<&'a super::table::PhaseTable>,
    pub bounds: Bounds,
    pub raw_bounds: Bounds,
    pub lead_start: usize,
    pub content_bounds: Bounds,
    pub aux: &'a TapeAux,
    pub leaves: &'a [WalkLeaf],
    pub holes: HoleSlice<'a>,
    pub doc_len: usize,
    pub features: u64,
    pub host_delim: Option<u8>,
    pub excludes_tail_blanks: bool,
    pub at_doc_end: bool,
}

impl<'a> LowerView<'a> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
    }

    pub fn unescape_host(&self, text: &str) -> String {
        unescape_host_delim(text, self.host_delim)
    }

    pub fn raw_str(&self) -> String {
        self.text.slice_str(self.bounds)
    }

    pub fn content_str(&self) -> String {
        self.text.slice_str(self.content_bounds)
    }

    pub fn aux_text(&self, slot: u32) -> Option<&'a str> {
        self.aux.texts.get(slot as usize).map(Box::as_ref)
    }

    pub fn aux_attrs(&self, slot: u32) -> Option<&'a Attributes> {
        self.aux.attrs.get(slot as usize)
    }

    pub fn leaf_span(&self, start: usize, end: usize) -> Bounds {
        leaf_span_around_holes(start, end, self.holes)
    }

    pub fn bracket_label_bounds(&self) -> Bounds {
        let mut open_end: Option<usize> = None;
        for l in self.leaves {
            if let Some((role, MarkState::Paired)) = l.tag.as_delimiter() {
                if l.flag == 1 || role == MarkRole::Close {
                    let start = open_end.unwrap_or(self.bounds.start);
                    return self.leaf_span(start, l.bounds.start.max(start));
                }
                if open_end.is_none()
                    || (role == MarkRole::Inner && open_end == Some(l.bounds.start))
                {
                    open_end = Some(l.bounds.end);
                    continue;
                }
                let start = open_end.unwrap_or(self.bounds.start);
                return self.leaf_span(start, l.bounds.start.max(start));
            }
        }
        self.content_bounds
    }

    pub fn stop_at_doc_end(&self, start: usize, end: usize, ended_on_eol: bool) -> usize {
        if ended_on_eol && end == self.doc_len && end > start {
            if end >= 2
                && self.text.byte_at(end - 2) == Some(b'\r')
                && self.text.byte_at(end - 1) == Some(b'\n')
            {
                return (end - 2).max(start);
            }
            if matches!(self.text.byte_at(end - 1), Some(b'\n' | b'\r')) {
                return (end - 1).max(start);
            }
        }
        if ended_on_eol {
            let hole_idx = self.holes.partition_end_le(end);
            if let Some(h) = self.holes.get(hole_idx) {
                if h.start <= end && h.end > end {
                    return h.end;
                }
            }
        }
        end.max(start)
    }

    pub fn fenced_literal(&self, has_vacant_eof_line: bool) -> String {
        let mut literal = String::new();
        let mut line_open = false;
        for leaf in self.leaves {
            if leaf.tag == RecTag::CONTENT {
                if let Some(ref dec) = leaf.text {
                    literal.push_str(dec);
                } else {
                    literal.push_str(&self.text.slice_str(leaf.bounds));
                }
                line_open = true;
            } else if leaf.tag == RecTag::SPACE && leaf.flag == 3 {
                literal.push('\n');
                line_open = false;
            }
        }
        if line_open || has_vacant_eof_line {
            literal.push('\n');
        }
        literal
    }

    pub fn html_flow_literal(
        &self,
        closed_on_line: bool,
        has_vacant_eof_line: bool,
        raw_end: usize,
    ) -> String {
        let mut literal = String::new();
        let mut line_open = false;
        for leaf in self.leaves {
            if leaf.tag == RecTag::CONTENT || leaf.tag.as_delimiter().is_some() {
                if let Some(ref dec) = leaf.text {
                    literal.push_str(dec);
                } else {
                    literal.push_str(&self.text.slice_str(leaf.bounds));
                }
                line_open = true;
            } else if leaf.tag == RecTag::SPACE && leaf.flag == 3 {
                literal.push('\n');
                line_open = false;
            }
        }
        if line_open || has_vacant_eof_line || (closed_on_line && raw_end > 0 && literal.is_empty())
        {
            literal.push('\n');
        }
        literal
    }

    pub fn indented_code_literal(&self) -> String {
        let mut literal = String::new();
        let mut ended = false;
        for leaf in self.leaves {
            if leaf.tag == RecTag::CONTENT {
                if let Some(ref dec) = leaf.text {
                    literal.push_str(dec);
                } else {
                    literal.push_str(&self.text.slice_str(leaf.bounds));
                }
                ended = false;
            } else if leaf.tag == RecTag::SPACE && (leaf.flag == 1 || leaf.flag == 3) {
                literal.push('\n');
                ended = true;
            }
        }
        if !ended {
            literal.push('\n');
        }
        while literal.ends_with('\n') {
            let body = &literal[..literal.len() - 1];
            let line_start = body.rfind('\n').map_or(0, |at| at + 1);
            if !body.is_empty()
                && body[line_start..]
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t'))
            {
                literal.truncate(line_start);
            } else {
                break;
            }
        }
        literal
    }

    pub fn raw_inline_literal(
        &self,
        as_code_space: bool,
        strip_delims: bool,
        unescape_delim: bool,
    ) -> String {
        let mut raw = String::new();
        let mut after_break = false;
        let mut prev_cr_end: Option<usize> = None;
        let active_delim = unescape_delim.then_some(self.host_delim).flatten();
        for leaf in self.leaves {
            let include = if strip_delims {
                leaf.tag == RecTag::CONTENT || leaf.tag == RecTag::LITERAL
            } else {
                leaf.tag != RecTag::PREFIX && leaf.tag != RecTag::SPACE
            };
            if include {
                let piece = slice_without_lead_line_ws(
                    self.text,
                    leaf.bounds,
                    self.holes,
                    as_code_space,
                    &mut after_break,
                    &mut prev_cr_end,
                );
                raw.push_str(&unescape_host_delim(&piece, active_delim));
            }
        }
        raw
    }

    pub fn assemble_inlines(&self, children: Vec<BuiltChild>, trim_end: bool) -> Vec<Node> {
        super::walk::assemble_inline_content(
            self.text,
            self.table_opt,
            self.holes,
            self.leaves,
            children,
            self.host_delim,
            trim_end,
        )
    }

    pub fn assemble_inlines_from(
        &self,
        leaves: &[WalkLeaf],
        children: Vec<BuiltChild>,
        trim_end: bool,
    ) -> Vec<Node> {
        super::walk::assemble_inline_content(
            self.text,
            self.table_opt,
            self.holes,
            leaves,
            children,
            self.host_delim,
            trim_end,
        )
    }

    pub fn assemble_blocks(
        &self,
        children: &mut [BuiltChild],
        seq_limit: usize,
        item_first_line_hook: Option<(usize, &mut Option<String>)>,
    ) -> BlockSeqOut {
        let Some(table) = self.table_opt else {
            return BlockSeqOut::default();
        };
        let mut seq = super::walk::assemble_block_sequence(
            self.text,
            table,
            self.holes,
            self.doc_len,
            seq_limit,
            children,
            item_first_line_hook,
        );
        if self.excludes_tail_blanks {
            super::walk::clamp_last_spine(&mut seq.content, seq.last_untrimmed_end);
        }
        seq
    }
}

fn slice_without_lead_line_ws(
    store: &TextStore,
    bounds: Bounds,
    holes: HoleSlice<'_>,
    as_code_space: bool,
    after_break: &mut bool,
    prev_cr_end: &mut Option<usize>,
) -> String {
    if bounds.start >= bounds.end {
        return String::new();
    }
    let mut out = String::with_capacity(bounds.end - bounds.start);
    let mut pos = bounds.start;
    let mut hole_idx = holes.partition_end_le(pos);

    while pos < bounds.end {
        while let Some(h) = holes.get(hole_idx) {
            if h.end <= pos {
                hole_idx += 1;
            } else {
                break;
            }
        }
        if let Some(h) = holes.get(hole_idx) {
            if h.start <= pos && pos < h.end {
                pos = h.end.min(bounds.end);
                continue;
            }
        }
        let Some(b) = store.byte_at(pos) else {
            break;
        };
        if b == b'\n' && *prev_cr_end == Some(pos) {
            *prev_cr_end = None;
            pos += 1;
            continue;
        }
        *prev_cr_end = None;
        if *after_break && matches!(b, b' ' | b'\t') {
            pos += 1;
            continue;
        }
        *after_break = false;
        if b == b'\r' {
            if pos + 1 < bounds.end && store.byte_at(pos + 1) == Some(b'\n') {
                pos += 2;
            } else {
                pos += 1;
                *prev_cr_end = Some(pos);
            }
            out.push(if as_code_space { ' ' } else { '\n' });
            *after_break = true;
            continue;
        }
        if b == b'\n' {
            pos += 1;
            out.push(if as_code_space { ' ' } else { '\n' });
            *after_break = true;
            continue;
        }
        let ch = store
            .cursor_in(Bounds::new(pos, bounds.end))
            .peek_char()
            .unwrap_or(b as char);
        out.push(ch);
        pos += ch.len_utf8();
    }
    out
}

pub fn attach_attrs_to_node(node: &mut Node, anchor: Option<String>, attrs: Attributes) {
    if let Some(anc) = anchor {
        if anc.is_empty() {
            node.anchor = None;
        } else {
            node.anchor = Some(anc);
        }
    }
    node.attributes.classes.extend(attrs.classes);
    node.attributes.records.extend(attrs.records);
}

/// Declarative completion / cursor-context slot descriptor on an [`ElementSpec`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlotSpec {
    pub kind_code: u8,
    pub open_prefix: &'static [u8],
    pub close_suffix: &'static [u8],
}

impl SlotSpec {
    pub const fn one(kind_code: u8, open_prefix: &'static [u8]) -> Self {
        Self {
            kind_code,
            open_prefix,
            close_suffix: b"",
        }
    }

    pub const fn enclosed(
        kind_code: u8,
        open_prefix: &'static [u8],
        close_suffix: &'static [u8],
    ) -> Self {
        Self {
            kind_code,
            open_prefix,
            close_suffix,
        }
    }
}

/// Read-only context passed into [`SemanticHooks::spell`].
pub struct SpellView<'a> {
    pub features: u64,
    pub text: &'a TextStore,
}

/// Validated serialized text produced by [`SemanticHooks::spell`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpelledText {
    pub text: String,
    pub caret_offset: usize,
}

/// Declarative rich-editor command metadata on an [`ElementSpec`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandHooks {
    pub open_mark: &'static str,
    pub close_mark: &'static str,
}

impl CommandHooks {
    pub const PREFIX_ATOM: Self = Self {
        open_mark: "",
        close_mark: "",
    };

    pub const fn twin(mark: &'static str) -> Self {
        Self {
            open_mark: mark,
            close_mark: mark,
        }
    }

    pub const fn paired(open_mark: &'static str, close_mark: &'static str) -> Self {
        Self {
            open_mark,
            close_mark,
        }
    }
}

/// Validated serialized callback signature for [`SemanticHooks::spell`].
pub type SpellFn = fn(&SpellView<'_>, u8, &str, bool) -> Option<SpelledText>;

/// Lowering, grouping, completion slot, spelling, and command callbacks on an [`ElementSpec`].
#[derive(Clone, Copy)]
pub struct SemanticHooks {
    pub role: ElemRole,
    pub lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind,
    pub lower_block: Option<LowerBlockFn>,
    pub lower_inline: Option<LowerInlineFn>,
    pub extend_folded: Option<ExtendFoldedFn>,
    pub group_blocks: Option<GroupBlocksFn>,
    pub coalesce_inline: Option<CoalesceInlineFn>,
    pub slots: &'static [SlotSpec],
    pub spell: Option<SpellFn>,
    pub command: Option<CommandHooks>,
}

impl SemanticHooks {
    pub const fn block(lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind) -> Self {
        Self {
            role: ElemRole::Block,
            lower,
            lower_block: None,
            lower_inline: None,
            extend_folded: None,
            group_blocks: None,
            coalesce_inline: None,
            slots: &[],
            spell: None,
            command: None,
        }
    }

    pub const fn inline(lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind) -> Self {
        Self {
            role: ElemRole::Inline,
            lower,
            lower_block: None,
            lower_inline: None,
            extend_folded: None,
            group_blocks: None,
            coalesce_inline: None,
            slots: &[],
            spell: None,
            command: None,
        }
    }
}

/// Self-contained static callback descriptor defined in `L2` and implemented in `L3`.
#[derive(Clone, Copy)]
pub struct ElementSpec {
    pub id: RuleId,
    pub name: &'static str,
    pub phase: Phase,
    pub feature: Option<Feature>,
    pub starts: ByteMask,
    pub before: &'static [RuleId],
    pub after: &'static [RuleId],
    pub requires: &'static [RuleId],
    pub block: Option<BlockHooks>,
    pub inline: Option<InlineHooks>,
    pub semantic: SemanticHooks,
}

impl core::fmt::Debug for ElementSpec {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "ElementSpec({:?}, {}, {:?}, {:?})",
            self.id, self.name, self.phase, self.feature
        )
    }
}

/// Per-piece negative-lookahead memoization cache keyed by `(rule, byte_offset)`
/// plus suffix-invariant `(rule, sub_mode) -> earliest_barren_pos` watermarks.
#[derive(Clone, Debug, Default)]
pub struct BarrenCache {
    entries: std::collections::HashMap<(u16, usize), (Miss, Option<usize>)>,
    modes: std::collections::HashMap<(u16, u8), (usize, usize)>,
    spans: std::collections::HashMap<(u16, u8), (usize, usize, usize)>,
}

impl BarrenCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.modes.clear();
        self.spans.clear();
    }

    pub fn lookup(&self, rule: RuleId, offset: usize) -> Option<(Miss, Option<usize>)> {
        self.entries.get(&(rule.0, offset)).copied()
    }

    pub fn insert(&mut self, rule: RuleId, offset: usize, miss: Miss, opened_end: Option<usize>) {
        self.entries.insert((rule.0, offset), (miss, opened_end));
    }

    pub fn is_mode_barren(&self, rule: RuleId, sub_mode: u8, from: usize, until: usize) -> bool {
        self.modes
            .get(&(rule.0, sub_mode))
            .is_some_and(|&(earliest, searched_until)| {
                from >= earliest && from <= searched_until && until <= searched_until
            })
    }

    pub fn mark_mode_barren(&mut self, rule: RuleId, sub_mode: u8, from: usize, until: usize) {
        let slot = self
            .modes
            .entry((rule.0, sub_mode))
            .or_insert((usize::MAX, until));
        if slot.1 == until {
            slot.0 = slot.0.min(from);
        } else {
            *slot = (from, until);
        }
    }

    pub fn is_span_refused(&self, rule: RuleId, sub_mode: u8, at: usize, limit: usize) -> bool {
        self.spans
            .get(&(rule.0, sub_mode))
            .is_some_and(|&(earliest, valid_to, cached_limit)| {
                cached_limit == limit && at >= earliest && at <= valid_to
            })
    }

    pub fn mark_span_refused(
        &mut self,
        rule: RuleId,
        sub_mode: u8,
        from: usize,
        valid_to: usize,
        limit: usize,
    ) {
        self.spans
            .insert((rule.0, sub_mode), (from, valid_to, limit));
    }
}

/// Handle to an open `RecTag::ENTER` inside [`TapeBuilder`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenTapeHandle {
    pub tape_idx: u32,
    pub state_slot: u32,
    pub rule: RuleId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TapeOrderSlot {
    Rec(u32),
    Host(u32),
}

/// Sole writer of piece-relative 16-byte [`TapeRec`]s and [`TapeAux`] side tables.
#[derive(Clone, Debug)]
pub struct TapeBuilder {
    piece_bounds: Bounds,
    doc_len: usize,
    recs: Vec<TapeRec>,
    order: Vec<TapeOrderSlot>,
    host_orders: Vec<Vec<u32>>,
    active_host: Option<u32>,
    states: Vec<ElemState>,
    mates: Vec<u32>,
    texts: Vec<Box<str>>,
    attrs: Vec<Attributes>,
    max_read_to: usize,
}

impl TapeBuilder {
    pub fn new(piece_bounds: Bounds) -> Self {
        Self {
            piece_bounds,
            doc_len: piece_bounds.end,
            recs: Vec::new(),
            order: Vec::new(),
            host_orders: Vec::new(),
            active_host: None,
            states: Vec::new(),
            mates: Vec::new(),
            texts: Vec::new(),
            attrs: Vec::new(),
            max_read_to: piece_bounds.end,
        }
    }

    pub fn set_doc_len(&mut self, doc_len: usize) {
        self.doc_len = doc_len;
    }

    pub const fn piece_bounds(&self) -> Bounds {
        self.piece_bounds
    }

    pub fn note_read(&mut self, read_to: usize) {
        self.max_read_to = self.max_read_to.max(read_to);
    }

    pub const fn max_read_to(&self) -> usize {
        self.max_read_to
    }

    pub fn text_at(&self, slot: u32) -> Option<&str> {
        self.texts.get(slot as usize).map(Box::as_ref)
    }

    pub fn attr_at(&self, slot: u32) -> Option<&Attributes> {
        self.attrs.get(slot as usize)
    }

    pub fn enter_start(&self, handle: OpenTapeHandle) -> usize {
        self.recs
            .get(handle.tape_idx as usize)
            .map_or(self.piece_bounds.start, |r| {
                self.piece_bounds.start + (r.rel_start as usize)
            })
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn reserve_host(&mut self) -> u32 {
        let host_id = self.host_orders.len() as u32;
        self.host_orders.push(Vec::new());
        self.order.push(TapeOrderSlot::Host(host_id));
        host_id
    }

    pub fn set_active_host(&mut self, host_id: Option<u32>) {
        self.active_host = host_id;
    }

    #[allow(clippy::cast_possible_truncation)]
    fn push_rec(&mut self, rec: TapeRec) -> u32 {
        let idx = self.recs.len() as u32;
        self.recs.push(rec);
        if let Some(host_id) = self.active_host {
            self.host_orders[host_id as usize].push(idx);
        } else {
            self.order.push(TapeOrderSlot::Rec(idx));
        }
        idx
    }

    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    fn rel(&self, abs_offset: usize) -> u32 {
        let clamped = abs_offset.clamp(self.piece_bounds.start, self.piece_bounds.end);
        (clamped - self.piece_bounds.start) as u32
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_text(&mut self, text: impl Into<Box<str>>) -> u32 {
        let slot = self.texts.len() as u32;
        self.texts.push(text.into());
        slot
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_attrs(&mut self, item: Attributes) -> u32 {
        let slot = self.attrs.len() as u32;
        self.attrs.push(item);
        slot
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn enter(&mut self, start: usize, state: ElemState) -> OpenTapeHandle {
        let state_slot = self.states.len() as u32;
        self.states.push(state);
        self.mates.push(NONE_LINK);
        let rel_start = self.rel(start);
        let tape_idx = self.push_rec(TapeRec {
            rel_start,
            rel_end: rel_start,
            link: state_slot,
            tag: RecTag::ENTER,
            flag: 0,
            rule_or_depth: state.rule.0,
        });
        OpenTapeHandle {
            tape_idx,
            state_slot,
            rule: state.rule,
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn enter_folded(&mut self, start: usize, updated_prior: ElemState) -> OpenTapeHandle {
        let state_slot = self.states.len() as u32;
        self.states.push(updated_prior);
        self.mates.push(NONE_LINK);
        let rel_start = self.rel(start);
        let tape_idx = self.push_rec(TapeRec {
            rel_start,
            rel_end: rel_start,
            link: state_slot,
            tag: RecTag::ENTER,
            flag: EXIT_FOLDED,
            rule_or_depth: updated_prior.rule.0,
        });
        OpenTapeHandle {
            tape_idx,
            state_slot,
            rule: updated_prior.rule,
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn exit(&mut self, handle: Option<OpenTapeHandle>, end: usize, rule: RuleId) -> u32 {
        let before_flag = if end < self.piece_bounds.start {
            EXIT_BEFORE_PIECE
        } else {
            0
        };
        let rel_end = self.rel(end);
        let next_idx = self.recs.len() as u32;
        let enter_link = if let Some(open) = handle {
            self.mates[open.state_slot as usize] = next_idx;
            self.recs[open.tape_idx as usize].rel_end = rel_end;
            open.tape_idx
        } else {
            NONE_LINK
        };
        self.push_rec(TapeRec {
            rel_start: rel_end,
            rel_end,
            link: enter_link,
            tag: RecTag::EXIT,
            flag: before_flag,
            rule_or_depth: rule.0,
        })
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn exit_folded(&mut self, end: usize, updated_prior: ElemState) -> u32 {
        let before_flag = if end < self.piece_bounds.start {
            EXIT_BEFORE_PIECE
        } else {
            0
        };
        let fold_slot = self.states.len() as u32;
        let rule = updated_prior.rule;
        self.states.push(updated_prior);
        self.mates.push(NONE_LINK);
        let rel_end = self.rel(end);
        self.push_rec(TapeRec {
            rel_start: rel_end,
            rel_end,
            link: fold_slot,
            tag: RecTag::EXIT,
            flag: EXIT_FOLDED | before_flag,
            rule_or_depth: rule.0,
        })
    }

    pub fn update_local_state(&mut self, handle: OpenTapeHandle, updated: ElemState) {
        let idx = handle.state_slot as usize;
        if idx < self.states.len() {
            self.states[idx] = updated;
        }
        let rec_idx = handle.tape_idx as usize;
        if rec_idx < self.recs.len() {
            debug_assert!(
                self.recs[rec_idx].tag == RecTag::ENTER
                    && self.recs[rec_idx].link == handle.state_slot
            );
            self.recs[rec_idx].rule_or_depth = updated.rule.0;
        }
    }

    /// Reopens a previously closed local [`OpenTapeHandle`] so additional [`ProbeOutcome::FoldPrior`]
    /// children (such as Setext underline or GFM table body rows) are enclosed before its new `EXIT`.
    pub fn reopen_for_fold(&mut self, handle: OpenTapeHandle, updated: ElemState) {
        self.update_local_state(handle, updated);
        let slot = handle.state_slot as usize;
        if let Some(&old_exit) = self.mates.get(slot) {
            if old_exit != NONE_LINK {
                if let Some(pos) = self
                    .order
                    .iter()
                    .rposition(|item| *item == TapeOrderSlot::Rec(old_exit))
                {
                    self.order.remove(pos);
                }
                self.mates[slot] = NONE_LINK;
            }
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn push_leaf(
        &mut self,
        bounds: Bounds,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        link: u32,
    ) -> Option<u32> {
        let start = bounds.start.max(self.piece_bounds.start);
        let end = bounds.end.min(self.piece_bounds.end);
        let zero_decoded = link != NONE_LINK
            && tag == RecTag::CONTENT
            && bounds.start == bounds.end
            && bounds.start >= self.piece_bounds.start
            && (bounds.start < self.piece_bounds.end
                || (bounds.start == self.piece_bounds.end
                    && self.piece_bounds.end == self.doc_len));
        if start >= end && !zero_decoded {
            return None;
        }
        let rel_s = (start - self.piece_bounds.start) as u32;
        let rel_e = if zero_decoded {
            rel_s
        } else {
            (end - self.piece_bounds.start) as u32
        };
        let idx = self.push_rec(TapeRec {
            rel_start: rel_s,
            rel_end: rel_e,
            link,
            tag,
            flag,
            rule_or_depth,
        });
        Some(idx)
    }

    pub fn link_delimiters(&mut self, open_idx: u32, close_idx: u32) {
        let o = open_idx as usize;
        let c = close_idx as usize;
        if o < self.recs.len() {
            self.recs[o].link = close_idx;
        }
        if c < self.recs.len() {
            self.recs[c].link = open_idx;
        }
    }

    /// Seals the tape and side table, expanding inline host slots in place and ensuring
    /// leaf [`TapeRec`]s partition `[0, piece_len)` in monotonic non-overlapping order without gaps.
    #[allow(clippy::cast_possible_truncation)]
    pub fn seal_partitioned(mut self, _text: &TextStore) -> (Box<[TapeRec]>, TapeAux, usize) {
        let piece_len = (self.piece_bounds.end - self.piece_bounds.start) as u32;
        let mut flat_indices: Vec<usize> = Vec::with_capacity(self.recs.len());
        for slot in self.order {
            match slot {
                TapeOrderSlot::Rec(idx) => flat_indices.push(idx as usize),
                TapeOrderSlot::Host(host_id) => {
                    for &idx in &self.host_orders[host_id as usize] {
                        flat_indices.push(idx as usize);
                    }
                }
            }
        }

        let mut out: Vec<TapeRec> = Vec::with_capacity(self.recs.len() + 4);
        let mut remap = vec![NONE_LINK; self.recs.len()];
        let mut cursor_rel = 0u32;

        let flush_span = |from: u32, to: u32, out: &mut Vec<TapeRec>, _base: usize| {
            if from >= to {
                return;
            }
            out.push(TapeRec {
                rel_start: from,
                rel_end: to,
                link: NONE_LINK,
                tag: RecTag::SPACE,
                flag: 2,
                rule_or_depth: 0,
            });
        };

        for old_idx in flat_indices {
            let mut rec = self.recs[old_idx];
            if rec.tag.is_leaf() {
                let start = rec.rel_start.max(cursor_rel).min(piece_len);
                let end = rec.rel_end.min(piece_len);
                if cursor_rel < start {
                    flush_span(cursor_rel, start, &mut out, self.piece_bounds.start);
                    cursor_rel = start;
                }
                let keep_zero_decoded =
                    rec.tag == RecTag::CONTENT && rec.link != NONE_LINK && start == end;
                if start < end || keep_zero_decoded {
                    rec.rel_start = start;
                    rec.rel_end = end.max(start);
                    remap[old_idx] = out.len() as u32;
                    out.push(rec);
                    cursor_rel = rec.rel_end;
                }
            } else {
                if rec.tag == RecTag::EXIT && cursor_rel < rec.rel_end.min(piece_len) {
                    let aim = rec.rel_end.min(piece_len);
                    flush_span(cursor_rel, aim, &mut out, self.piece_bounds.start);
                    cursor_rel = aim;
                } else if rec.tag == RecTag::ENTER && cursor_rel < rec.rel_start.min(piece_len) {
                    let aim = rec.rel_start.min(piece_len);
                    flush_span(cursor_rel, aim, &mut out, self.piece_bounds.start);
                    cursor_rel = aim;
                }
                remap[old_idx] = out.len() as u32;
                out.push(rec);
            }
        }
        if cursor_rel < piece_len {
            flush_span(cursor_rel, piece_len, &mut out, self.piece_bounds.start);
        }

        for mate in &mut self.mates {
            if *mate != NONE_LINK {
                if let Some(&mapped) = remap.get(*mate as usize) {
                    *mate = mapped;
                }
            }
        }
        for rec in &mut out {
            let needs_remap = (rec.tag == RecTag::EXIT && (rec.flag & EXIT_FOLDED) == 0)
                || rec.tag.as_delimiter().is_some();
            if needs_remap && rec.link != NONE_LINK {
                if let Some(&mapped) = remap.get(rec.link as usize) {
                    rec.link = mapped;
                }
            }
        }

        let aux = TapeAux {
            states: self.states.into_boxed_slice(),
            mates: self.mates.into_boxed_slice(),
            texts: self.texts.into_boxed_slice(),
            attrs: self.attrs.into_boxed_slice(),
        };
        (out.into_boxed_slice(), aux, self.max_read_to)
    }
}
