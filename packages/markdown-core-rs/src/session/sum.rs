//! Persistent B-tree of items under associative summaries (`SumTree`).
//!
//! The one tree of the session: the text is a `SumTree` of chunks and the
//! tiles are a `SumTree` of records. A node holds `4..=8` children (a root
//! holds what there is) and, per child, the summary of the children up to
//! and including it, so a lookup picks its child by binary search and a
//! scan passes a whole subtree by its summary. Trees share every subtree
//! that an edit does not touch; a clone is one pointer.
//!
//! A walk that sums up a stretch from a place inside the tree asks each
//! sibling it passes, at each tier: with few children a node, that is a
//! few summaries a tier, whatever the size of the tree, and an edit sums
//! up as few again along its path.

use std::sync::Arc;

const FANOUT_MIN: usize = 4;
const FANOUT_MAX: usize = 8;

/// A summary of a run of items: `combine` is associative, and the default
/// is the summary of no items.
pub trait TreeStats: Copy + Default + core::fmt::Debug {
    /// What a run of items starts in, where what its summary reads as
    /// turns on the items before it: the default is what the first item
    /// of a tree starts in.
    type Flow: Copy + Default;

    /// The summary of the run of `self` followed by the run of `right`.
    #[must_use]
    fn combine(&self, right: &Self) -> Self;

    /// What the run after this one starts in, where this one starts in
    /// `flow`.
    #[must_use]
    fn flow(&self, flow: Self::Flow) -> Self::Flow;
}

/// An item of a tree.
pub trait TreeItem: core::fmt::Debug {
    type Stats: TreeStats;

    /// The summary of this item alone.
    fn stats(&self) -> Self::Stats;
}

/// The children of a node: items, or nodes one tier lower.
#[derive(Debug)]
enum Kids<T: TreeItem> {
    Items(Vec<Arc<T>>),
    Nodes {
        /// Distance to the items: `1` over nodes of items.
        tier: u8,
        list: Vec<Arc<TreeNode<T>>>,
        /// Per child, the count of items up to and including it.
        counts: Vec<usize>,
    },
}

/// One node of a tree.
#[derive(Debug)]
pub struct TreeNode<T: TreeItem> {
    /// Per child, the summary of the children up to and including it.
    sums: Vec<T::Stats>,
    kids: Kids<T>,
}

impl<T: TreeItem> TreeNode<T> {
    fn stats(&self) -> T::Stats {
        self.sums[self.sums.len() - 1]
    }

    fn count(&self) -> usize {
        match &self.kids {
            Kids::Items(items) => items.len(),
            Kids::Nodes { counts, .. } => counts[counts.len() - 1],
        }
    }

    fn tier(&self) -> u8 {
        match &self.kids {
            Kids::Items(_) => 0,
            Kids::Nodes { tier, .. } => *tier,
        }
    }

    /// How many children it has.
    fn width(&self) -> usize {
        self.sums.len()
    }

    /// Whether this node is filled as one below a root is: what keeps the
    /// tier count `O(log n)`.
    fn filled(&self) -> bool {
        self.width() >= FANOUT_MIN
    }

    /// The summary of the children before child `index`.
    fn before(&self, index: usize) -> T::Stats {
        if index == 0 {
            T::Stats::default()
        } else {
            self.sums[index - 1]
        }
    }

    /// What child `index` starts in, where the node starts in `enter`:
    /// what the children before it leave.
    fn flow_at(
        &self,
        index: usize,
        enter: <T::Stats as TreeStats>::Flow,
    ) -> <T::Stats as TreeStats>::Flow {
        if index == 0 {
            enter
        } else {
            self.sums[index - 1].flow(enter)
        }
    }

    /// The count of items before child `index`.
    fn count_before(&self, index: usize) -> usize {
        match &self.kids {
            Kids::Items(_) => index,
            Kids::Nodes { counts, .. } => {
                if index == 0 {
                    0
                } else {
                    counts[index - 1]
                }
            }
        }
    }

    /// The child that holds item `at` (`at < count`), and the items before it.
    fn child_at(&self, at: usize) -> (usize, usize) {
        match &self.kids {
            Kids::Items(_) => (at, at),
            Kids::Nodes { counts, .. } => {
                let index = counts.partition_point(|count| *count <= at);
                (index, self.count_before(index))
            }
        }
    }
}

/// A node over `items` (one or more).
fn node_of_items<T: TreeItem>(items: Vec<Arc<T>>) -> Arc<TreeNode<T>> {
    let mut stats = T::Stats::default();
    let mut sums = Vec::with_capacity(items.len());
    for item in &items {
        stats = stats.combine(&item.stats());
        sums.push(stats);
    }
    Arc::new(TreeNode {
        sums,
        kids: Kids::Items(items),
    })
}

/// A node over `list` (one or more nodes of one tier), or the lone node.
fn node_of_nodes<T: TreeItem>(mut list: Vec<Arc<TreeNode<T>>>) -> Arc<TreeNode<T>> {
    if list.len() == 1 {
        return list.pop().expect("one node");
    }
    let mut stats = T::Stats::default();
    let mut total = 0usize;
    let mut sums = Vec::with_capacity(list.len());
    let mut counts = Vec::with_capacity(list.len());
    for node in &list {
        stats = stats.combine(&node.stats());
        total += node.count();
        sums.push(stats);
        counts.push(total);
    }
    let tier = list[0].tier() + 1;
    Arc::new(TreeNode {
        sums,
        kids: Kids::Nodes { tier, list, counts },
    })
}

/// One node over the nodes `left` then `right`, all of one tier.
fn fuse_nodes<T: TreeItem>(
    left: &[Arc<TreeNode<T>>],
    right: &[Arc<TreeNode<T>>],
) -> Arc<TreeNode<T>> {
    let mut all = Vec::with_capacity(left.len() + right.len());
    all.extend_from_slice(left);
    all.extend_from_slice(right);
    if all.len() <= FANOUT_MAX {
        return node_of_nodes(all);
    }
    let back = all.split_off(all.len() / 2);
    node_of_nodes(vec![node_of_nodes(all), node_of_nodes(back)])
}

/// One node over the items `left` then `right`.
fn fuse_items<T: TreeItem>(left: &[Arc<T>], right: &[Arc<T>]) -> Arc<TreeNode<T>> {
    let mut all = Vec::with_capacity(left.len() + right.len());
    all.extend_from_slice(left);
    all.extend_from_slice(right);
    if all.len() <= FANOUT_MAX {
        return node_of_items(all);
    }
    let back = all.split_off(all.len() / 2);
    node_of_nodes(vec![node_of_items(all), node_of_items(back)])
}

/// The tree of `left` followed by `right`, in `O(|tier difference| + 1)`
/// new nodes. Each node below the root of either stays shared or is rebuilt
/// filled; the recursion follows one path, so its depth is the tier count.
fn concat<T: TreeItem>(left: &Arc<TreeNode<T>>, right: &Arc<TreeNode<T>>) -> Arc<TreeNode<T>> {
    use core::cmp::Ordering as Order;
    match left.tier().cmp(&right.tier()) {
        Order::Equal => {
            if left.filled() && right.filled() {
                return node_of_nodes(vec![Arc::clone(left), Arc::clone(right)]);
            }
            match (&left.kids, &right.kids) {
                (Kids::Items(a), Kids::Items(b)) => fuse_items(a, b),
                (Kids::Nodes { list: a, .. }, Kids::Nodes { list: b, .. }) => fuse_nodes(a, b),
                _ => unreachable!("nodes of one tier are of one kind"),
            }
        }
        Order::Less => {
            let Kids::Nodes { tier, list, .. } = &right.kids else {
                unreachable!("a node above another holds nodes");
            };
            if left.tier() + 1 == *tier && left.filled() {
                return fuse_nodes(core::slice::from_ref(left), list);
            }
            let head = concat(left, &list[0]);
            if head.tier() + 1 == *tier {
                fuse_nodes(core::slice::from_ref(&head), &list[1..])
            } else {
                let Kids::Nodes { list: pair, .. } = &head.kids else {
                    unreachable!("an overfull fusion holds nodes");
                };
                fuse_nodes(pair, &list[1..])
            }
        }
        Order::Greater => {
            let Kids::Nodes { tier, list, .. } = &left.kids else {
                unreachable!("a node above another holds nodes");
            };
            let last = list.len() - 1;
            if right.tier() + 1 == *tier && right.filled() {
                return fuse_nodes(list, core::slice::from_ref(right));
            }
            let tail = concat(&list[last], right);
            if tail.tier() + 1 == *tier {
                fuse_nodes(&list[..last], core::slice::from_ref(&tail))
            } else {
                let Kids::Nodes { list: pair, .. } = &tail.kids else {
                    unreachable!("an overfull fusion holds nodes");
                };
                fuse_nodes(&list[..last], pair)
            }
        }
    }
}

fn concat_opt<T: TreeItem>(
    left: Option<Arc<TreeNode<T>>>,
    right: Option<Arc<TreeNode<T>>>,
) -> Option<Arc<TreeNode<T>>> {
    match (left, right) {
        (Some(a), Some(b)) => Some(concat(&a, &b)),
        (Some(one), None) | (None, Some(one)) => Some(one),
        (None, None) => None,
    }
}

/// The tree of the first `at` items of `node`, with each whole subtree in
/// them shared.
fn prefix<T: TreeItem>(node: &Arc<TreeNode<T>>, at: usize) -> Option<Arc<TreeNode<T>>> {
    if at == 0 {
        return None;
    }
    if at >= node.count() {
        return Some(Arc::clone(node));
    }
    match &node.kids {
        Kids::Items(items) => Some(node_of_items(items[..at].to_vec())),
        Kids::Nodes { list, .. } => {
            let (index, before) = node.child_at(at);
            let whole = (index > 0).then(|| node_of_nodes(list[..index].to_vec()));
            concat_opt(whole, prefix(&list[index], at - before))
        }
    }
}

/// The tree of `node` from item `at` on, with each whole subtree in it
/// shared.
fn suffix<T: TreeItem>(node: &Arc<TreeNode<T>>, at: usize) -> Option<Arc<TreeNode<T>>> {
    if at == 0 {
        return Some(Arc::clone(node));
    }
    if at >= node.count() {
        return None;
    }
    match &node.kids {
        Kids::Items(items) => Some(node_of_items(items[at..].to_vec())),
        Kids::Nodes { list, .. } => {
            let (index, before) = node.child_at(at);
            let whole = (index + 1 < list.len()).then(|| node_of_nodes(list[index + 1..].to_vec()));
            concat_opt(suffix(&list[index], at - before), whole)
        }
    }
}

/// The last item of `node`.
fn last_of<T: TreeItem>(node: &TreeNode<T>) -> &T {
    let mut node = node;
    loop {
        match &node.kids {
            Kids::Items(items) => return &items[items.len() - 1],
            Kids::Nodes { list, .. } => node = list[list.len() - 1].as_ref(),
        }
    }
}

/// What a walk does at a subtree or an item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Walk {
    /// Pass it, and walk on.
    Pass,
    /// Walk its children (an item has none, and is passed).
    Open,
    /// End the walk here.
    Stop,
}

/// What a walk is at.
pub enum Visit<'a, T: TreeItem> {
    /// A whole subtree, with its summary, the index of its first item,
    /// and what it starts in.
    Tree {
        stats: T::Stats,
        first: usize,
        flow: <T::Stats as TreeStats>::Flow,
    },
    /// An item, with its index and what it starts in.
    Item {
        item: &'a Arc<T>,
        index: usize,
        flow: <T::Stats as TreeStats>::Flow,
    },
}

/// Walk `node`, whose first item is item `base`, from item `from` on.
fn walk_in<'a, T: TreeItem>(
    node: &'a TreeNode<T>,
    (base, enter): (usize, <T::Stats as TreeStats>::Flow),
    from: usize,
    visit: &mut impl FnMut(Visit<'a, T>) -> Walk,
) -> bool {
    let (first, _) = node.child_at(from.saturating_sub(base).min(node.count() - 1));
    for index in first..node.width() {
        let start = base + node.count_before(index);
        let flow = node.flow_at(index, enter);
        match &node.kids {
            Kids::Items(items) => {
                if start < from {
                    continue;
                }
                if visit(Visit::Item {
                    item: &items[index],
                    index: start,
                    flow,
                }) == Walk::Stop
                {
                    return false;
                }
            }
            Kids::Nodes { list, .. } => {
                let child = &list[index];
                if start + child.count() <= from {
                    continue;
                }
                let step = if start >= from {
                    visit(Visit::Tree {
                        stats: child.stats(),
                        first: start,
                        flow,
                    })
                } else {
                    Walk::Open
                };
                match step {
                    Walk::Pass => {}
                    Walk::Stop => return false,
                    Walk::Open => {
                        if !walk_in(child, (start, flow), from, visit) {
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}

/// Walk `node`, whose first item is item `base`, back from item `before`
/// (which is not walked).
fn walk_back_in<'a, T: TreeItem>(
    node: &'a TreeNode<T>,
    (base, enter): (usize, <T::Stats as TreeStats>::Flow),
    before: usize,
    visit: &mut impl FnMut(Visit<'a, T>) -> Walk,
) -> bool {
    for index in (0..node.width()).rev() {
        let start = base + node.count_before(index);
        if start >= before {
            continue;
        }
        let flow = node.flow_at(index, enter);
        match &node.kids {
            Kids::Items(items) => {
                if visit(Visit::Item {
                    item: &items[index],
                    index: start,
                    flow,
                }) == Walk::Stop
                {
                    return false;
                }
            }
            Kids::Nodes { list, .. } => {
                let child = &list[index];
                let step = if start + child.count() <= before {
                    visit(Visit::Tree {
                        stats: child.stats(),
                        first: start,
                        flow,
                    })
                } else {
                    Walk::Open
                };
                match step {
                    Walk::Pass => {}
                    Walk::Stop => return false,
                    Walk::Open => {
                        if !walk_back_in(child, (start, flow), before, visit) {
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}

/// Where an item is: the item, its index, and the summary of the items
/// before it.
pub struct Place<'a, T: TreeItem> {
    pub item: &'a Arc<T>,
    pub index: usize,
    pub before: T::Stats,
}

/// A persistent tree of items: `O(log n)` lookups, summaries and splices,
/// `O(1)` clone.
#[derive(Debug)]
pub struct SumTree<T: TreeItem> {
    root: Option<Arc<TreeNode<T>>>,
}

impl<T: TreeItem> Clone for SumTree<T> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
        }
    }
}

impl<T: TreeItem> Default for SumTree<T> {
    fn default() -> Self {
        Self { root: None }
    }
}

impl<T: TreeItem> SumTree<T> {
    /// A balanced tree over `items`.
    #[must_use]
    pub fn from_items(items: &[Arc<T>]) -> Self {
        if items.is_empty() {
            return Self::default();
        }
        let mut row: Vec<Arc<TreeNode<T>>> = Vec::with_capacity(items.len().div_ceil(FANOUT_MAX));
        let mut rest = items;
        while !rest.is_empty() {
            let take = take_of(rest.len());
            row.push(node_of_items(rest[..take].to_vec()));
            rest = &rest[take..];
        }
        while row.len() > 1 {
            let mut above = Vec::with_capacity(row.len().div_ceil(FANOUT_MAX));
            let mut rest = row.as_slice();
            while !rest.is_empty() {
                let take = take_of(rest.len());
                above.push(node_of_nodes(rest[..take].to_vec()));
                rest = &rest[take..];
            }
            row = above;
        }
        Self { root: row.pop() }
    }

    /// The summary of all items (`O(1)`).
    #[must_use]
    pub fn stats(&self) -> T::Stats {
        self.root
            .as_ref()
            .map_or_else(T::Stats::default, |root| root.stats())
    }

    /// The count of items (`O(1)`).
    #[must_use]
    pub fn count(&self) -> usize {
        self.root.as_ref().map_or(0, |root| root.count())
    }

    /// Whether the tree has no item.
    #[must_use]
    pub fn is_vacant(&self) -> bool {
        self.root.is_none()
    }

    /// Count of tiers above the items' nodes (`0` for at most one node).
    #[must_use]
    pub fn tier_count(&self) -> usize {
        self.root
            .as_ref()
            .map_or(0, |root| usize::from(root.tier()))
    }

    /// Item `index`, with what `step` makes of `sum` and the summary of
    /// each stretch of items before it, in order (`O(log n)`).
    fn descend<A>(
        &self,
        index: usize,
        mut sum: A,
        step: impl Fn(&A, &T::Stats) -> A,
    ) -> Option<(&Arc<T>, A)> {
        let mut node = self.root.as_ref()?.as_ref();
        if index >= node.count() {
            return None;
        }
        let mut at = index;
        loop {
            let (child, skipped) = node.child_at(at);
            if let Some(before) = child.checked_sub(1) {
                sum = step(&sum, &node.sums[before]);
            }
            at -= skipped;
            match &node.kids {
                Kids::Items(items) => return Some((&items[child], sum)),
                Kids::Nodes { list, .. } => node = list[child].as_ref(),
            }
        }
    }

    /// Item `index`, with the summary of the items before it (`O(log n)`).
    #[must_use]
    pub fn place(&self, index: usize) -> Option<Place<'_, T>> {
        self.descend(index, T::Stats::default(), TreeStats::combine)
            .map(|(item, before)| Place {
                item,
                index,
                before,
            })
    }

    /// Item `index`, with the sum of `measure` over the items before it:
    /// `measure` of a stretch and then another is the sum of that of each
    /// (`O(log n)`).
    pub fn place_sum<M: Copy + Default + core::ops::Add<Output = M>>(
        &self,
        index: usize,
        measure: impl Fn(&T::Stats) -> M,
    ) -> Option<(&Arc<T>, M)> {
        self.descend(index, M::default(), |sum, next| *sum + measure(next))
    }

    /// Item `index` (`O(log n)`).
    #[must_use]
    pub fn item(&self, index: usize) -> Option<&Arc<T>> {
        self.descend(index, (), |&(), _| ()).map(|(item, ())| item)
    }

    /// The first item with which what `step` makes of the stretches up to
    /// and including it meets `met`, which stays met once it is; the last
    /// item when none does. With it, its index and what `step` makes of
    /// the stretches before it (`O(log n)`).
    fn find<A>(
        &self,
        mut sum: A,
        step: impl Fn(&A, &T::Stats) -> A,
        met: impl Fn(&A) -> bool,
    ) -> Option<(&Arc<T>, usize, A)> {
        let mut node = self.root.as_ref()?.as_ref();
        let mut index = 0usize;
        loop {
            let child = node
                .sums
                .partition_point(|next| !met(&step(&sum, next)))
                .min(node.width() - 1);
            index += node.count_before(child);
            if let Some(before) = child.checked_sub(1) {
                sum = step(&sum, &node.sums[before]);
            }
            match &node.kids {
                Kids::Items(items) => return Some((&items[child], index, sum)),
                Kids::Nodes { list, .. } => node = list[child].as_ref(),
            }
        }
    }

    /// The first item with which the summary of the items up to and
    /// including it meets `met`, which stays met once it is; the last item
    /// when none does (`O(log n)`).
    pub fn seek(&self, met: impl Fn(&T::Stats) -> bool) -> Option<Place<'_, T>> {
        self.find(T::Stats::default(), TreeStats::combine, met)
            .map(|(item, index, before)| Place {
                item,
                index,
                before,
            })
    }

    /// [`SumTree::seek`] by the sum of `measure` over the items, which is
    /// that of a stretch and then another summed: the item, its index and
    /// the sum over the items before it (`O(log n)`).
    pub fn seek_sum<M: Copy + Default + core::ops::Add<Output = M>>(
        &self,
        measure: impl Fn(&T::Stats) -> M,
        met: impl Fn(M) -> bool,
    ) -> Option<(&Arc<T>, usize, M)> {
        self.find(
            M::default(),
            |sum, next| *sum + measure(next),
            |sum| met(*sum),
        )
    }

    /// The item that `order` finds equal, among items in rising order:
    /// `order` tells how an item stands to the one sought. At each tier
    /// the last items of the children are compared, so `O(log² n)`.
    pub fn search(&self, order: impl Fn(&T) -> core::cmp::Ordering) -> Option<Place<'_, T>> {
        let mut node = self.root.as_ref()?.as_ref();
        let mut before = T::Stats::default();
        let mut index = 0usize;
        loop {
            match &node.kids {
                Kids::Items(items) => {
                    let child =
                        items.partition_point(|item| order(item) == core::cmp::Ordering::Less);
                    if child == items.len() || order(&items[child]) != core::cmp::Ordering::Equal {
                        return None;
                    }
                    return Some(Place {
                        item: &items[child],
                        index: index + child,
                        before: before.combine(&node.before(child)),
                    });
                }
                Kids::Nodes { list, .. } => {
                    let child = list
                        .partition_point(|kid| order(last_of(kid)) == core::cmp::Ordering::Less);
                    if child == list.len() {
                        return None;
                    }
                    index += node.count_before(child);
                    before = before.combine(&node.before(child));
                    node = list[child].as_ref();
                }
            }
        }
    }

    /// Walk the items from item `from` on, in order: `visit` is asked at
    /// each whole subtree whether to pass it by its summary or to open
    /// it, and at each item that is reached.
    pub fn walk<'a>(&'a self, from: usize, visit: &mut impl FnMut(Visit<'a, T>) -> Walk) {
        if let Some(root) = self.root.as_ref() {
            if from < root.count() {
                walk_in(root, (0, Default::default()), from, visit);
            }
        }
    }

    /// Walk the items before item `before`, last first.
    pub fn walk_back<'a>(&'a self, before: usize, visit: &mut impl FnMut(Visit<'a, T>) -> Walk) {
        if let Some(root) = self.root.as_ref() {
            if before > 0 {
                walk_back_in(
                    root,
                    (0, Default::default()),
                    before.min(root.count()),
                    visit,
                );
            }
        }
    }

    /// The tree of the first `count` items.
    #[must_use]
    pub fn prefix(&self, count: usize) -> Self {
        Self {
            root: self.root.as_ref().and_then(|root| prefix(root, count)),
        }
    }

    /// The tree of the items from item `from` on.
    #[must_use]
    pub fn suffix(&self, from: usize) -> Self {
        Self {
            root: self.root.as_ref().and_then(|root| suffix(root, from)),
        }
    }

    /// The tree of the items of `self` followed by those of `right`.
    #[must_use]
    pub fn concat(&self, right: &Self) -> Self {
        Self {
            root: concat_opt(self.root.clone(), right.root.clone()),
        }
    }

    /// The tree with items `from..to` replaced by `items`.
    #[must_use]
    pub fn splice(&self, from: usize, to: usize, items: &[Arc<T>]) -> Self {
        self.prefix(from)
            .concat(&Self::from_items(items))
            .concat(&self.suffix(to))
    }

    /// The items from item `from` on, in order.
    #[must_use]
    pub fn items(&self, from: usize) -> Items<'_, T> {
        let mut items = Items {
            path: Vec::new(),
            node: None,
            next: 0,
        };
        let Some(root) = self.root.as_ref() else {
            return items;
        };
        if from >= root.count() {
            return items;
        }
        let mut node = root.as_ref();
        let mut at = from;
        loop {
            let (child, skipped) = node.child_at(at);
            at -= skipped;
            match &node.kids {
                Kids::Items(_) => {
                    items.node = Some(node);
                    items.next = child;
                    return items;
                }
                Kids::Nodes { list, .. } => {
                    items.path.push((node, child + 1));
                    node = list[child].as_ref();
                }
            }
        }
    }

    /// The addresses of the items, in no order: what two trees share.
    /// Explicit `O(n)`.
    #[must_use]
    pub fn addresses(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.count());
        for item in self.items(0) {
            out.push(Arc::as_ptr(item).cast::<()>() as usize);
        }
        out.sort_unstable();
        out
    }
}

/// How many children the next node of a row of `left` takes: the last two
/// of a row are filled alike.
fn take_of(left: usize) -> usize {
    if left > FANOUT_MAX && left < FANOUT_MAX + FANOUT_MIN {
        left / 2
    } else {
        left.min(FANOUT_MAX)
    }
}

/// The items of a tree from one of them on, in order.
pub struct Items<'a, T: TreeItem> {
    /// Nodes from the root to the node of the next item, each with the
    /// index of its next child.
    path: Vec<(&'a TreeNode<T>, usize)>,
    /// The node of the next item.
    node: Option<&'a TreeNode<T>>,
    /// The next item in it.
    next: usize,
}

impl<'a, T: TreeItem> Iterator for Items<'a, T> {
    type Item = &'a Arc<T>;

    fn next(&mut self) -> Option<&'a Arc<T>> {
        loop {
            let node = self.node?;
            let Kids::Items(items) = &node.kids else {
                unreachable!("the node of an item holds items");
            };
            if let Some(item) = items.get(self.next) {
                self.next += 1;
                return Some(item);
            }
            // The first node of items after this one.
            self.node = None;
            self.next = 0;
            while let Some((above, next)) = self.path.pop() {
                let Kids::Nodes { list, .. } = &above.kids else {
                    unreachable!("a node on the path holds nodes");
                };
                if next < list.len() {
                    self.path.push((above, next + 1));
                    let mut below = list[next].as_ref();
                    while let Kids::Nodes { list, .. } = &below.kids {
                        self.path.push((below, 1));
                        below = list[0].as_ref();
                    }
                    self.node = Some(below);
                    break;
                }
            }
        }
    }
}
