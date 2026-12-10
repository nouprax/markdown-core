//! Pure `L2` callback traits, scoped probes, stack items, and `TapeBuilder`
//! connecting the sole `L2` scheduler to isolated `L3` syntax elements.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, Feature, MarkRole, MarkState, Phase, RecTag, RuleId, TapeAux, TapeRec,
    EXIT_FOLDED, NONE_LINK,
};
pub use crate::contract::{ElemState, Miss, OwnerId};
use crate::sum::SumTree;
use crate::text::{RopeCursor, TextStore};

/// Flag bit on `RecTag::EXIT` indicating an inherited frame closed at `prev_end < piece_bounds.start`.
pub const EXIT_BEFORE_PIECE: u8 = 2;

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
    Container { indent_cols: u16 },
    RawLeaf { concrete: bool, closer_mask: u16 },
    Prose,
    TableRows,
}

/// Inline host slice scheduled inside a block construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostSpan {
    pub bounds: Bounds,
    pub slot: u16,
    pub in_cell: bool,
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
    pub events: Vec<DraftEvent>,
    pub defs: Vec<DefRecord>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
}

impl ClaimSink {
    pub fn clear(&mut self) {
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

    pub fn push_host(&mut self, bounds: Bounds, slot: u16, in_cell: bool) {
        self.events.push(DraftEvent::Host(HostSpan {
            bounds,
            slot,
            in_cell,
        }));
    }

    pub fn push_def(&mut self, def: DefRecord) {
        self.defs.push(def);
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
    pub holes: &'b [Bounds],
    pub sink: &'b mut ClaimSink,
}

impl BlockProbe<'_, '_> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
    }

    pub fn inline_crosses_cut(&self, bounds: Bounds, cut: usize) -> bool {
        let Some(table) = self.table_opt else {
            return false;
        };
        super::inline::inline_crosses_cut(self.store, table, bounds, self.holes, cut)
    }

    pub fn next_line_flow_pos(&self, next_line: Bounds) -> Option<crate::util::parts::LinePos> {
        let lp = crate::util::parts::continue_containers_on_line(
            self.store,
            next_line,
            self.lazy_containers,
        )?;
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
                        holes: &[],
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

    pub fn emit_host(&mut self, bounds: Bounds, slot: u16, in_cell: bool) {
        self.sink.push_host(bounds, slot, in_cell);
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

/// Block-phase callback hooks on an [`ElementSpec`].
#[derive(Clone, Copy)]
pub struct BlockHooks {
    pub open: fn(&mut BlockProbe<'_, '_>) -> ProbeOutcome,
    pub cont: Option<fn(&mut BlockProbe<'_, '_>, ElemState) -> ContOutcome>,
}

/// Transactional scratch sink for one inline callback invocation (`scan`).
#[derive(Clone, Debug, Default)]
pub struct InlineSink {
    pub events: Vec<DraftEvent>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
}

impl InlineSink {
    pub fn clear(&mut self) {
        self.events.clear();
        self.texts.clear();
        self.attrs.clear();
        self.unresolved_defs.clear();
    }

    pub fn push_unresolved_def(&mut self, probed_def: DefKey, label_bounds: Bounds) {
        self.unresolved_defs.push((probed_def, label_bounds));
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
}

/// Scoped inline probe passed from `Kernel` (`L2`) into [`InlineHooks`] (`L3`).
#[allow(clippy::struct_excessive_bools)]
pub struct InlineProbe<'a, 'b> {
    pub rule: RuleId,
    pub features: u64,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub in_table_cell: bool,
    pub in_label: bool,
    pub in_bracket: bool,
    pub after_note_open: bool,
    pub prev_scalar: Option<char>,
    pub prev_atom: Option<RuleId>,
    pub prev_plain_dollars: usize,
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
    Miss(Miss),
}

/// Context passed to [`InlineHooks::pair`] when evaluating `(open, close)`.
pub struct PairCheck<'a, 'b> {
    pub features: u64,
    pub cursor: RopeCursor<'a>,
    pub host_bounds: Bounds,
    pub open_bounds: Option<Bounds>,
    pub close_bounds: Bounds,
    pub has_inner_link: bool,
    pub cite_spans: &'b [(Bounds, bool)],
    pub cite_from: usize,
    pub ahead: SpanAhead<'b>,
    pub defs: DefLookup<'b>,
    pub sink: &'b mut InlineSink,
}

impl PairCheck<'_, '_> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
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
    },
    Unresolved {
        probed_def: DefKey,
        label_bounds: Bounds,
        read_to: usize,
    },
    Pass,
}

/// Inline-phase callback hooks on an [`ElementSpec`].
#[derive(Clone, Copy)]
pub struct InlineHooks {
    pub scan: fn(&mut InlineProbe<'_, '_>) -> InlineOutcome,
    pub pair: Option<fn(&mut PairCheck<'_, '_>, PairToken, PairToken) -> PairVerdict>,
}

/// Read-only lowering view passed into [`SemanticHooks::lower`].
pub struct LowerView<'a> {
    pub text: &'a TextStore,
    pub bounds: Bounds,
    pub content_bounds: Bounds,
    pub aux: &'a TapeAux,
    pub features: u64,
    pub in_table_cell: bool,
    pub at_doc_end: bool,
}

impl<'a> LowerView<'a> {
    #[inline]
    pub fn has_feature(&self, feature: Feature) -> bool {
        (self.features & (1u64 << u32::from(feature.code()))) != 0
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

/// Lowering, completion slot, spelling, and command callbacks on an [`ElementSpec`].
#[derive(Clone, Copy)]
pub struct SemanticHooks {
    pub lower: fn(&LowerView<'_>, ElemState, Vec<Node>) -> Kind,
    pub slots: &'static [SlotSpec],
    pub spell: Option<SpellFn>,
    pub command: Option<CommandHooks>,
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
    entries: std::collections::HashMap<(u16, usize), Miss>,
    modes: std::collections::HashMap<(u16, u8), (usize, usize)>,
}

impl BarrenCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.modes.clear();
    }

    pub fn lookup(&self, rule: RuleId, offset: usize) -> Option<Miss> {
        self.entries.get(&(rule.0, offset)).copied()
    }

    pub fn insert(&mut self, rule: RuleId, offset: usize, miss: Miss) {
        self.entries.insert((rule.0, offset), miss);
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

    pub const fn piece_bounds(&self) -> Bounds {
        self.piece_bounds
    }

    pub fn note_read(&mut self, read_to: usize) {
        self.max_read_to = self.max_read_to.max(read_to);
    }

    pub const fn max_read_to(&self) -> usize {
        self.max_read_to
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

    pub fn update_local_state(&mut self, state_slot: u32, updated: ElemState) {
        let idx = state_slot as usize;
        if idx < self.states.len() {
            self.states[idx] = updated;
        }
        for rec in &mut self.recs {
            if rec.tag == RecTag::ENTER && rec.link == state_slot {
                rec.rule_or_depth = updated.rule.0;
                break;
            }
        }
    }

    /// Reopens a previously closed local [`OpenTapeHandle`] so additional [`ProbeOutcome::FoldPrior`]
    /// children (such as Setext underline or GFM table body rows) are enclosed before its new `EXIT`.
    pub fn reopen_for_fold(&mut self, handle: OpenTapeHandle, updated: ElemState) {
        self.update_local_state(handle.state_slot, updated);
        let slot = handle.state_slot as usize;
        if let Some(&old_exit) = self.mates.get(slot) {
            if old_exit != NONE_LINK {
                self.order
                    .retain(|item| *item != TapeOrderSlot::Rec(old_exit));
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
        if start >= end {
            return None;
        }
        let idx = self.push_rec(TapeRec {
            rel_start: (start - self.piece_bounds.start) as u32,
            rel_end: (end - self.piece_bounds.start) as u32,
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
                }
                if start < end {
                    rec.rel_start = start;
                    rec.rel_end = end;
                    remap[old_idx] = out.len() as u32;
                    out.push(rec);
                    cursor_rel = end;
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
