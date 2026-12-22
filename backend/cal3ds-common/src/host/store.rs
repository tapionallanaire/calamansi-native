// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: storage with stable ids, and a cache of a fixed number of elements.

use std::ops::{Index, IndexMut};

/// Index into a [`SlotVector`]. `NONE` is the C++ `NULL_SLOT`-style invalid id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct SlotId(pub u32);

impl SlotId {
    pub const NONE: Self = Self(u32::MAX);
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }
}

impl Default for SlotId {
    fn default() -> Self {
        Self::NONE
    }
}

/// Storage with stable ids that are used again after `remove`.
///
/// The ids have no generation: one that is kept after `remove` names whatever comes into the slot next.
pub struct SlotVector<T> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
}

impl<T> Default for SlotVector<T> {
    fn default() -> Self {
        Self { slots: Vec::new(), free: Vec::new() }
    }
}

impl<T> SlotVector<T> {
    pub fn insert(&mut self, value: T) -> SlotId {
        if let Some(index) = self.free.pop() {
            self.slots[index as usize] = Some(value);
            return SlotId(index);
        }
        self.slots.push(Some(value));
        SlotId(self.slots.len() as u32 - 1)
    }
    /// Puts `value` at `id` and returns the new id of what was there. For users of `id` who shall see the
    /// new element. Panics if `id` is gone.
    pub fn swap_and_insert(&mut self, id: SlotId, value: T) -> SlotId {
        let old = std::mem::replace(&mut self[id], value);
        self.insert(old)
    }
    pub fn remove(&mut self, id: SlotId) -> Option<T> {
        let value = self.slots.get_mut(id.0 as usize)?.take()?;
        self.free.push(id.0);
        Some(value)
    }
    pub fn contains(&self, id: SlotId) -> bool {
        self.get(id).is_some()
    }
    pub fn get(&self, id: SlotId) -> Option<&T> {
        self.slots.get(id.0 as usize)?.as_ref()
    }
    pub fn get_mut(&mut self, id: SlotId) -> Option<&mut T> {
        self.slots.get_mut(id.0 as usize)?.as_mut()
    }
    /// Two different elements at once, for a copy between surfaces. `None` if `a == b` or either is gone.
    pub fn pair_mut(&mut self, a: SlotId, b: SlotId) -> Option<(&mut T, &mut T)> {
        let [a, b] = self.slots.get_disjoint_mut([a.0 as usize, b.0 as usize]).ok()?;
        Some((a.as_mut()?, b.as_mut()?))
    }
    pub fn iter(&self) -> impl Iterator<Item = (SlotId, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| Some((SlotId(i as u32), s.as_ref()?)))
    }
    pub fn len(&self) -> usize {
        self.slots.len() - self.free.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Panics if the element is gone.
impl<T> Index<SlotId> for SlotVector<T> {
    type Output = T;
    fn index(&self, id: SlotId) -> &T {
        self.get(id).expect("no element with this slot id")
    }
}
impl<T> IndexMut<SlotId> for SlotVector<T> {
    fn index_mut(&mut self, id: SlotId) -> &mut T {
        self.get_mut(id).expect("no element with this slot id")
    }
}

/// Keeps the `capacity` elements used last. A new key gets the element of the key that was used longest ago,
/// so buffers are allocated once.
///
/// Lookup is a search through the keys, which is meant for a few hundred of them.
pub struct LruCache<K, V> {
    /// Key and index into `values`, last used first.
    order: Vec<(K, usize)>,
    values: Vec<V>,
    capacity: usize,
    make: Box<dyn FnMut() -> V + Send>,
}

impl<K: PartialEq, V> LruCache<K, V> {
    /// `make` is called for at most `capacity` elements, each when it is first needed.
    pub fn new(capacity: usize, make: impl FnMut() -> V + Send + 'static) -> Self {
        assert!(capacity != 0);
        Self { order: Vec::with_capacity(capacity), values: Vec::new(), capacity, make: Box::new(make) }
    }

    /// The element of `key`, which now counts as used last.
    pub fn get(&mut self, key: &K) -> Option<&mut V> {
        let position = self.order.iter().position(|(k, _)| k == key)?;
        self.order[..=position].rotate_right(1);
        Some(&mut self.values[self.order[0].1])
    }

    /// The same, but makes room for a key that is not there. Then the result is `false`, and the element has
    /// the content of its last use, which the caller replaces.
    pub fn request(&mut self, key: K) -> (bool, &mut V) {
        let hit = self.get(&key).is_some();
        if !hit {
            let index = if self.order.len() < self.capacity {
                self.order.len()
            } else {
                self.order.pop().expect("the capacity is not 0").1
            };
            if index == self.values.len() {
                self.values.push((self.make)());
            }
            self.order.insert(0, (key, index));
        }
        (hit, &mut self.values[self.order[0].1])
    }

    pub fn contains(&self, key: &K) -> bool {
        self.order.iter().any(|(k, _)| k == key)
    }
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    /// Forgets the keys. The elements stay for the next ones.
    pub fn clear(&mut self) {
        self.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// slot_vector.cpp of the C++ tests.
    #[test]
    fn slot_vector_contains() {
        let mut slots = SlotVector::default();
        assert!(!slots.contains(SlotId::default()));
        assert!(!slots.contains(SlotId(128)));
        let first = slots.insert(1);
        let second = slots.insert(2);
        assert!(slots.contains(first) && slots.contains(second));
        assert_eq!(slots.remove(first), Some(1));
        assert!(!slots.contains(first));
        assert!(slots.contains(second));
    }

    #[test]
    fn slots_are_used_again_and_ids_stay() {
        let mut slots = SlotVector::default();
        let ids: Vec<_> = (0..100).map(|i| slots.insert(i)).collect();
        assert_eq!(slots.remove(ids[40]), Some(40));
        assert_eq!(slots.remove(ids[40]), None);
        assert_eq!(slots.remove(SlotId::NONE), None);
        assert_eq!(slots.len(), 99);
        assert_eq!(slots.insert(1000), ids[40]);
        assert_eq!(slots[ids[40]], 1000);
        assert_eq!(slots[ids[99]], 99);
        assert!(slots.iter().eq(ids.iter().map(|id| (*id, &slots[*id]))));
    }

    #[test]
    fn swap_and_insert_moves_the_old_element() {
        let mut slots = SlotVector::default();
        let id = slots.insert("old");
        let moved = slots.swap_and_insert(id, "new");
        assert_ne!(moved, id);
        assert_eq!((slots[id], slots[moved], slots.len()), ("new", "old", 2));
    }

    #[test]
    fn pair_mut_wants_two_elements() {
        let mut slots = SlotVector::default();
        let (a, b) = (slots.insert(1), slots.insert(2));
        let (x, y) = slots.pair_mut(b, a).unwrap();
        assert_eq!((*x, *y), (2, 1));
        std::mem::swap(x, y);
        assert_eq!((slots[a], slots[b]), (2, 1));
        assert!(slots.pair_mut(a, a).is_none());
        assert!(slots.pair_mut(a, SlotId::NONE).is_none());
        slots.remove(b);
        assert!(slots.pair_mut(a, b).is_none());
    }

    #[test]
    fn lru_evicts_the_oldest_and_hands_its_element_on() {
        let mut made = 0;
        let mut cache = LruCache::new(3, move || {
            made += 1;
            vec![made]
        });
        for key in ["a", "b", "c"] {
            let (hit, value) = cache.request(key);
            assert!(!hit);
            value.push(key.as_bytes()[0]);
        }
        assert!(cache.get(&"x").is_none());
        assert_eq!(cache.len(), 3);
        // "a" was the oldest until it is used, by either way.
        assert_eq!(cache.get(&"a"), Some(&mut vec![1, b'a']));
        assert_eq!(cache.request("b"), (true, &mut vec![2, b'b']));
        assert_eq!(cache.request("d"), (false, &mut vec![3, b'c']));
        assert!(!cache.contains(&"c"));
        assert_eq!(cache.request("e"), (false, &mut vec![1, b'a']));
        assert!(cache.contains(&"b") && cache.contains(&"d"));
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.request("b"), (false, &mut vec![1, b'a']));
        assert_eq!((cache.len(), cache.capacity()), (1, 3));
    }
}
