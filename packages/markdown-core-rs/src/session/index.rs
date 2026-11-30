//! Persistent ordered maps and sets, and the order keys of segments.
//!
//! A map is a [`Tree`] of entries sorted by key, its summary the greatest
//! key, so a key is found, added or removed in O(log n) and every revision
//! shares all but O(log n) nodes with the one before it.
//!
//! An order key names a segment for as long as it lives, and sorts as the
//! segments do: the dependency index (label → segments) holds keys, and a
//! key leads back to its segment's position by one seek. Keys are byte
//! strings over the digits 1..=255 that never end in 1, so there is always
//! a key between two others (fractional indexing).

use super::tree::{Item, Measure, Tree};
use std::sync::Arc;

/// The order key of a segment.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(Arc<[u8]>);

impl Key {
    /// A key strictly between `low` (or the start) and `high` (or the end).
    pub fn between(low: Option<&Key>, top: Option<&Key>) -> Key {
        let low: &[u8] = low.map_or(&[], |key| &key.0);
        let top: Option<&[u8]> = top.map(|key| &key.0[..]);
        debug_assert!(top.is_none_or(|top| low < top), "expected ordered bounds");
        let mut out = vec![];
        let mut index = 0;
        // Whether the key so far equals the prefix of `low` / `high`.
        let mut on_low = true;
        let mut on_top = top.is_some();
        loop {
            let lo = if on_low {
                low.get(index).map_or(0, |place| u16::from(*place))
            } else {
                0
            };
            let hi = if on_top {
                top.unwrap()
                    .get(index)
                    .map_or(256, |place| u16::from(*place))
            } else {
                256
            };
            let floor = lo.max(1);
            let place = |value: u16| u8::try_from(value).expect("a digit");
            if hi > floor + 1 {
                out.push(place(floor + (hi - floor) / 2));
                return Key(Arc::from(out));
            }
            if lo == hi {
                out.push(place(lo));
            } else if floor < hi {
                // `hi == floor + 1`: take `floor`, now below `high`.
                out.push(place(floor));
                on_top = false;
                if floor > lo {
                    on_low = false;
                }
            } else {
                // `lo == 0`, `hi == 1`: follow `high`, which goes on.
                out.push(1);
                on_low = false;
            }
            index += 1;
        }
    }

    /// `count` ordered keys strictly between `low` and `high`.
    pub fn spread(low: Option<&Key>, top: Option<&Key>, count: usize) -> Vec<Key> {
        let mut out = Vec::with_capacity(count);
        fill(low, top, count, &mut out);
        out
    }
}

fn fill(low: Option<&Key>, top: Option<&Key>, count: usize, out: &mut Vec<Key>) {
    if count == 0 {
        return;
    }
    let middle = Key::between(low, top);
    let left = count / 2;
    fill(low, Some(&middle), left, out);
    out.push(middle.clone());
    fill(Some(&middle), top, count - left - 1, out);
}

/// The greatest key of a run of entries.
#[derive(Clone, Debug)]
pub struct Last<K>(Option<K>);

impl<K> Default for Last<K> {
    fn default() -> Self {
        Last(None)
    }
}

impl<K: Clone> Measure for Last<K> {
    fn combine(&self, right: &Self) -> Self {
        Last(right.0.clone().or_else(|| self.0.clone()))
    }
}

#[derive(Clone, Debug)]
pub struct Entry<K, V> {
    key: K,
    value: V,
}

impl<K: Clone, V: Clone> Item for Entry<K, V> {
    type Measure = Last<K>;
    fn measure(&self) -> Last<K> {
        Last(Some(self.key.clone()))
    }
}

/// A persistent sorted map.
#[derive(Clone, Debug)]
pub struct Map<K: Clone + Ord, V: Clone> {
    tree: Tree<Entry<K, V>>,
}

impl<K: Clone + Ord, V: Clone> Default for Map<K, V> {
    fn default() -> Self {
        Map { tree: Tree::new() }
    }
}

impl<K: Clone + Ord, V: Clone> Map<K, V> {
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// The index of the first entry whose key is at least `key`.
    fn find(&self, key: &K) -> (usize, Option<&Entry<K, V>>) {
        match self
            .tree
            .seek(|last| last.0.as_ref().is_some_and(|last| last >= key))
        {
            Some((index, entry, _)) => (index, Some(entry)),
            None => (self.tree.len(), None),
        }
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        match self.find(key) {
            (_, Some(entry)) if entry.key == *key => Some(&entry.value),
            _ => None,
        }
    }

    /// This map with `key` set to `value`.
    #[must_use]
    pub fn insert(&self, key: K, value: V) -> Map<K, V> {
        let (index, found) = self.find(&key);
        let end = if found.is_some_and(|entry| entry.key == key) {
            index + 1
        } else {
            index
        };
        Map {
            tree: self
                .tree
                .replace(index, end, Tree::from_vec(vec![Entry { key, value }])),
        }
    }

    /// This map without `key`.
    #[must_use]
    pub fn remove(&self, key: &K) -> Map<K, V> {
        match self.find(key) {
            (index, Some(entry)) if entry.key == *key => Map {
                tree: self.tree.replace(index, index + 1, Tree::new()),
            },
            _ => self.clone(),
        }
    }

    /// The first entry.
    pub fn first(&self) -> Option<(&K, &V)> {
        self.tree
            .get(0)
            .map(|(entry, _)| (&entry.key, &entry.value))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.tree.iter().map(|entry| (&entry.key, &entry.value))
    }
}

/// A persistent sorted set.
pub type Set<K> = Map<K, ()>;

impl<K: Clone + Ord> Map<K, ()> {
    #[must_use]
    pub fn with(&self, key: K) -> Set<K> {
        self.insert(key, ())
    }

    pub fn contains(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    pub fn members(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(key, ())| key)
    }
}

/// A map from a label to the set of keys that hold it.
#[derive(Clone, Debug)]
pub struct Multi<L: Clone + Ord> {
    map: Map<L, Set<Key>>,
}

impl<L: Clone + Ord> Default for Multi<L> {
    fn default() -> Self {
        Multi {
            map: Map::default(),
        }
    }
}

impl<L: Clone + Ord> Multi<L> {
    pub fn get(&self, label: &L) -> Option<&Set<Key>> {
        self.map.get(label)
    }

    /// Whether some key holds `label`.
    pub fn has(&self, label: &L) -> bool {
        self.map.get(label).is_some_and(|set| !set.is_empty())
    }

    #[must_use]
    pub fn add(&self, label: L, key: Key) -> Multi<L> {
        let set = self.map.get(&label).cloned().unwrap_or_default().with(key);
        Multi {
            map: self.map.insert(label, set),
        }
    }

    #[must_use]
    pub fn remove(&self, label: &L, key: &Key) -> Multi<L> {
        let Some(set) = self.map.get(label) else {
            return self.clone();
        };
        let set = set.remove(key);
        Multi {
            map: if set.is_empty() {
                self.map.remove(label)
            } else {
                self.map.insert(label.clone(), set)
            },
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&L, &Set<Key>)> {
        self.map.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_order() {
        let mut list = Key::spread(None, None, 1000);
        assert!(list.windows(2).all(|pair| pair[0] < pair[1]));
        let mut seed = 7u64;
        for _ in 0..5000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = usize::try_from(seed).unwrap() % (list.len() + 1);
            let key = Key::between(at.checked_sub(1).map(|i| &list[i]), list.get(at));
            assert_ne!(key.0.last(), Some(&1));
            list.insert(at, key);
        }
        assert!(list.windows(2).all(|pair| pair[0] < pair[1]));
        let more = Key::spread(Some(&list[10]), Some(&list[11]), 300);
        assert!(more.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(list[10] < more[0] && more[299] < list[11]);
    }

    #[test]
    fn maps() {
        let mut map: Map<u32, u32> = Map::default();
        let mut model = std::collections::BTreeMap::new();
        let mut seed = 3u64;
        for _ in 0..3000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let key = (seed % 200) as u32;
            if seed.is_multiple_of(3) {
                map = map.remove(&key);
                model.remove(&key);
            } else {
                map = map.insert(key, key * 2);
                model.insert(key, key * 2);
            }
            assert_eq!(map.len(), model.len());
            assert_eq!(map.get(&key), model.get(&key));
        }
        let have: Vec<_> = map.iter().map(|(k, v)| (*k, *v)).collect();
        let want: Vec<_> = model.into_iter().collect();
        assert_eq!(have, want);
    }
}
