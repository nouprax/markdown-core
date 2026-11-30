//! A persistent balanced sequence with summaries.
//!
//! Every revision of a session keeps its text and its segments in one of
//! these trees. A tree is an AVL tree over `Arc` nodes: splitting, joining
//! and replacing a range copy only the O(log n) nodes on the paths they
//! touch, so a later revision shares every untouched subtree with the one
//! before it, and an old revision stays valid and unchanged.
//!
//! Each node caches the summary of its subtree, an associative combination
//! of its items' summaries (byte and line counts, the furthest read end of
//! a segment, ...). A seek walks down by a monotone predicate over the
//! running summary, in O(log n).

use std::sync::Arc;

/// An associative summary of a run of items.
pub trait Measure: Clone + Default {
    /// The summary of `self` followed by `right`.
    #[must_use]
    fn combine(&self, right: &Self) -> Self;
}

/// An item of a tree.
pub trait Item: Clone {
    type Measure: Measure;
    fn measure(&self) -> Self::Measure;
}

/// A persistent sequence of items.
pub struct Tree<T: Item> {
    root: Option<Arc<Node<T>>>,
}

struct Node<T: Item> {
    left: Tree<T>,
    item: T,
    right: Tree<T>,
    measure: T::Measure,
    height: u8,
    count: usize,
}

impl<T: Item> Clone for Tree<T> {
    fn clone(&self) -> Self {
        Tree {
            root: self.root.clone(),
        }
    }
}

impl<T: Item> Default for Tree<T> {
    fn default() -> Self {
        Tree { root: None }
    }
}

impl<T: Item + core::fmt::Debug> core::fmt::Debug for Tree<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Tree({} items)", self.len())
    }
}

/// Dropping a deep tree drops its nodes without recursion.
impl<T: Item> Drop for Tree<T> {
    fn drop(&mut self) {
        let mut stack: Vec<Arc<Node<T>>> = vec![];
        if let Some(root) = self.root.take() {
            stack.push(root);
        }
        while let Some(node) = stack.pop() {
            if let Some(mut node) = Arc::into_inner(node) {
                if let Some(left) = node.left.root.take() {
                    stack.push(left);
                }
                if let Some(right) = node.right.root.take() {
                    stack.push(right);
                }
            }
        }
    }
}

impl<T: Item> Tree<T> {
    pub fn new() -> Tree<T> {
        Tree { root: None }
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// The number of items.
    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |node| node.count)
    }

    fn height(&self) -> u8 {
        self.root.as_ref().map_or(0, |node| node.height)
    }

    /// The summary of all items.
    pub fn measure(&self) -> T::Measure {
        self.root
            .as_ref()
            .map_or_else(T::Measure::default, |node| node.measure.clone())
    }

    /// Whether `self` and `other` are the same tree, shared.
    pub fn ptr_eq(&self, other: &Tree<T>) -> bool {
        match (&self.root, &other.root) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn node(left: Tree<T>, item: T, right: Tree<T>) -> Tree<T> {
        let measure = left
            .measure()
            .combine(&item.measure())
            .combine(&right.measure());
        let height = 1 + left.height().max(right.height());
        let count = left.len() + 1 + right.len();
        Tree {
            root: Some(Arc::new(Node {
                left,
                item,
                right,
                measure,
                height,
                count,
            })),
        }
    }

    /// The parts of the root: copies of the shared children and item.
    fn expose(&self) -> (Tree<T>, T, Tree<T>) {
        let node = self.root.as_ref().expect("expected a node");
        (node.left.clone(), node.item.clone(), node.right.clone())
    }

    fn rotate_left(&self) -> Tree<T> {
        let (left, item, right) = self.expose();
        let (right_left, right_item, right_right) = right.expose();
        Tree::node(Tree::node(left, item, right_left), right_item, right_right)
    }

    fn rotate_right(&self) -> Tree<T> {
        let (left, item, right) = self.expose();
        let (left_left, left_item, left_right) = left.expose();
        Tree::node(left_left, left_item, Tree::node(left_right, item, right))
    }

    /// `left`, then `item`, then `right`, balanced.
    pub fn join(left: Tree<T>, item: T, right: Tree<T>) -> Tree<T> {
        let (hl, hr) = (left.height(), right.height());
        if hl > hr + 1 {
            Tree::knit_right(&left, item, right)
        } else if hr > hl + 1 {
            Tree::knit_left(left, item, &right)
        } else {
            Tree::node(left, item, right)
        }
    }

    fn knit_right(left: &Tree<T>, item: T, right: Tree<T>) -> Tree<T> {
        let (ll, lk, lr) = left.expose();
        if lr.height() <= right.height() + 1 {
            let knitted = Tree::node(lr, item, right);
            if knitted.height() <= ll.height() + 1 {
                Tree::node(ll, lk, knitted)
            } else {
                Tree::node(ll, lk, knitted.rotate_right()).rotate_left()
            }
        } else {
            let knitted = Tree::knit_right(&lr, item, right);
            let height = knitted.height();
            let tree = Tree::node(ll.clone(), lk, knitted);
            if height <= ll.height() + 1 {
                tree
            } else {
                tree.rotate_left()
            }
        }
    }

    fn knit_left(left: Tree<T>, item: T, right: &Tree<T>) -> Tree<T> {
        let (rl, rk, rr) = right.expose();
        if rl.height() <= left.height() + 1 {
            let knitted = Tree::node(left, item, rl);
            if knitted.height() <= rr.height() + 1 {
                Tree::node(knitted, rk, rr)
            } else {
                Tree::node(knitted.rotate_left(), rk, rr).rotate_right()
            }
        } else {
            let knitted = Tree::knit_left(left, item, &rl);
            let height = knitted.height();
            let tree = Tree::node(knitted, rk, rr.clone());
            if height <= rr.height() + 1 {
                tree
            } else {
                tree.rotate_right()
            }
        }
    }

    /// The items before `index` and those from it.
    pub fn split_at(&self, index: usize) -> (Tree<T>, Tree<T>) {
        if self.is_empty() {
            return (Tree::new(), Tree::new());
        }
        let (left, item, right) = self.expose();
        let size = left.len();
        if index <= size {
            let (a, b) = left.split_at(index);
            (a, Tree::join(b, item, right))
        } else {
            let (a, b) = right.split_at(index - size - 1);
            (Tree::join(left, item, a), b)
        }
    }

    /// The last item and the tree without it.
    fn split_last(&self) -> (Tree<T>, T) {
        let (left, item, right) = self.expose();
        if right.is_empty() {
            (left, item)
        } else {
            let (rest, last) = right.split_last();
            (Tree::join(left, item, rest), last)
        }
    }

    /// `left` followed by `right`.
    pub fn concat(left: Tree<T>, right: Tree<T>) -> Tree<T> {
        if left.is_empty() {
            return right;
        }
        if right.is_empty() {
            return left;
        }
        let (rest, last) = left.split_last();
        Tree::join(rest, last, right)
    }

    /// A balanced tree of `items`, in O(n).
    pub fn from_vec(items: Vec<T>) -> Tree<T> {
        fn build<T: Item>(items: &mut std::vec::IntoIter<T>, count: usize) -> Tree<T> {
            if count == 0 {
                return Tree::new();
            }
            let left_count = count / 2;
            let left = build(items, left_count);
            let item = items.next().expect("expected an item");
            let right = build(items, count - left_count - 1);
            Tree::node(left, item, right)
        }
        let count = items.len();
        build(&mut items.into_iter(), count)
    }

    /// This tree with the items `from..to` replaced by `items`.
    #[must_use]
    pub fn replace(&self, from: usize, to: usize, items: Tree<T>) -> Tree<T> {
        let (head, rest) = self.split_at(from);
        let (_, tail) = rest.split_at(to - from);
        Tree::concat(Tree::concat(head, items), tail)
    }

    /// The item at `index`, with the summary of the items before it.
    pub fn get(&self, mut index: usize) -> Option<(&T, T::Measure)> {
        let mut tree = self;
        let mut acc = T::Measure::default();
        while let Some(node) = &tree.root {
            let size = node.left.len();
            if index < size {
                tree = &node.left;
                continue;
            }
            if index == size {
                return Some((&node.item, acc.combine(&node.left.measure())));
            }
            acc = acc
                .combine(&node.left.measure())
                .combine(&node.item.measure());
            index -= size + 1;
            tree = &node.right;
        }
        None
    }

    /// The first item at which `done`, given the summary of the items up to
    /// and including it, holds; with its index and the summary of the items
    /// before it. `done` must be monotone: once true, true for every longer
    /// prefix.
    pub fn seek(&self, done: impl Fn(&T::Measure) -> bool) -> Option<(usize, &T, T::Measure)> {
        let mut tree = self;
        let mut acc = T::Measure::default();
        let mut base = 0;
        while let Some(node) = &tree.root {
            let with_left = acc.combine(&node.left.measure());
            if done(&with_left) && !node.left.is_empty() {
                tree = &node.left;
                continue;
            }
            let with_item = with_left.combine(&node.item.measure());
            if done(&with_item) {
                return Some((base + node.left.len(), &node.item, with_left));
            }
            acc = with_item;
            base += node.left.len() + 1;
            tree = &node.right;
        }
        None
    }

    /// The items in order.
    #[allow(clippy::iter_without_into_iter)]
    pub fn iter(&self) -> Iter<'_, T> {
        let mut iter = Iter { stack: vec![] };
        iter.descend(self);
        iter
    }

    /// The items from `index` on, in order.
    pub fn iter_from(&self, mut index: usize) -> Iter<'_, T> {
        let mut iter = Iter { stack: vec![] };
        let mut tree = self;
        while let Some(node) = &tree.root {
            let size = node.left.len();
            if index < size {
                iter.stack.push(node);
                tree = &node.left;
                continue;
            }
            if index == size {
                iter.stack.push(node);
                break;
            }
            index -= size + 1;
            tree = &node.right;
        }
        iter
    }

    /// Visit the shared subtrees of `self`: `visit` is called with the
    /// address of every node; returning false skips its children.
    pub fn visit_nodes(&self, visit: &mut impl FnMut(usize) -> bool) {
        let mut stack: Vec<&Tree<T>> = vec![self];
        while let Some(tree) = stack.pop() {
            if let Some(node) = &tree.root {
                if visit(Arc::as_ptr(node) as usize) {
                    stack.push(&node.left);
                    stack.push(&node.right);
                }
            }
        }
    }
}

/// In-order iterator.
pub struct Iter<'a, T: Item> {
    stack: Vec<&'a Node<T>>,
}

impl<'a, T: Item> Iter<'a, T> {
    fn descend(&mut self, mut tree: &'a Tree<T>) {
        while let Some(node) = &tree.root {
            self.stack.push(node);
            tree = &node.left;
        }
    }
}

impl<'a, T: Item> Iterator for Iter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<&'a T> {
        let node = self.stack.pop()?;
        self.descend(&node.right);
        Some(&node.item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct N(usize);

    #[derive(Clone, Default, Debug)]
    struct S {
        sum: usize,
        count: usize,
    }

    impl Measure for S {
        fn combine(&self, right: &S) -> S {
            S {
                sum: self.sum + right.sum,
                count: self.count + right.count,
            }
        }
    }

    impl Item for N {
        type Measure = S;
        fn measure(&self) -> S {
            S {
                sum: self.0,
                count: 1,
            }
        }
    }

    fn check(tree: &Tree<N>) -> u8 {
        match &tree.root {
            None => 0,
            Some(node) => {
                let (l, r) = (check(&node.left), check(&node.right));
                assert!(l.abs_diff(r) <= 1, "unbalanced");
                assert_eq!(node.height, 1 + l.max(r));
                assert_eq!(node.count, node.left.len() + 1 + node.right.len());
                node.height
            }
        }
    }

    fn items(tree: &Tree<N>) -> Vec<usize> {
        tree.iter().map(|n| n.0).collect()
    }

    #[test]
    fn split_knit_replace() {
        let mut seed = 7u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed).unwrap() % n
        };
        let mut model: Vec<usize> = (0..300).collect();
        let mut tree = Tree::from_vec(model.iter().map(|v| N(*v)).collect());
        check(&tree);
        for round in 0..2000 {
            let from = next(model.len() + 1);
            let to = from + next(model.len() - from + 1);
            let count = next(20);
            let new: Vec<usize> = (0..count).map(|i| 1000 * round + i).collect();
            let old = tree.clone();
            let old_items = items(&old);
            tree = tree.replace(
                from,
                to,
                Tree::from_vec(new.iter().map(|v| N(*v)).collect()),
            );
            model.splice(from..to, new);
            check(&tree);
            assert_eq!(items(&tree), model);
            assert_eq!(items(&old), old_items, "the old tree changed");
            assert_eq!(tree.measure().sum, model.iter().sum::<usize>());
            if !model.is_empty() {
                let at = next(model.len());
                let (item, before) = tree.get(at).unwrap();
                assert_eq!(item.0, model[at]);
                assert_eq!(before.sum, model[..at].iter().sum::<usize>());
                let want = model[..=at].iter().sum::<usize>();
                let (index, _, _) = tree.seek(|s| s.sum >= want).unwrap();
                assert!(model[..=index].iter().sum::<usize>() >= want);
                assert_eq!(items(&Tree::from_vec(vec![])), Vec::<usize>::new());
                assert_eq!(
                    tree.iter_from(at).map(|n| n.0).collect::<Vec<_>>(),
                    model[at..].to_vec()
                );
            }
        }
    }

    #[test]
    fn deep_drop() {
        let tree = Tree::from_vec((0..200_000).map(N).collect());
        let mut knitted = tree.clone();
        for _ in 0..10 {
            knitted = Tree::concat(knitted.clone(), tree.clone());
        }
        assert_eq!(knitted.len(), 2_200_000);
    }
}
