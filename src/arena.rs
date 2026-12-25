//! Storage that hands out small typed ids instead of references.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};

/// Refers to an item of an [`Arena<D, T>`]. An `Option<Id>` isn't larger than an `Id`.
pub struct Id<D, T> {
    /// The position in the arena, plus one.
    number: NonZeroU32,
    kind:   PhantomData<fn() -> (D, T)>,
}

impl<D, T> Id<D, T> {
    fn new(position: usize) -> Id<D, T> {
        let number = u32::try_from(position + 1).ok().and_then(NonZeroU32::new);
        let Some(number) = number else {
            panic!("too many items of type {}", std::any::type_name::<T>());
        };
        Id { number, kind: PhantomData }
    }

    fn position(self) -> usize {
        self.number.get() as usize - 1
    }
}

// Deriving these would require them of D and T too
impl<D, T> Clone for Id<D, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D, T> Copy for Id<D, T> {}

impl<D, T> PartialEq for Id<D, T> {
    fn eq(&self, other: &Self) -> bool {
        self.number == other.number
    }
}

impl<D, T> Eq for Id<D, T> {}

impl<D, T> PartialOrd for Id<D, T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The order in which the items were added.
impl<D, T> Ord for Id<D, T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.number.cmp(&other.number)
    }
}

impl<D, T> Hash for Id<D, T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.number.hash(state);
    }
}

impl<D, T> fmt::Debug for Id<D, T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "#{}", self.position())
    }
}

/// A list of items which only grows, so that ids stay valid.
///
/// `D` is the dataset that the items belong to: an id from one dataset can't be used with another.
pub struct Arena<D, T> {
    items: Vec<T>,
    kind:  PhantomData<fn() -> D>,
}

impl<D, T> Arena<D, T> {
    pub fn new() -> Arena<D, T> {
        Arena { items: Vec::new(), kind: PhantomData }
    }

    pub fn push(&mut self, item: T) -> Id<D, T> {
        let id = Id::new(self.items.len());
        self.items.push(item);
        id
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &T> {
        self.items.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.items.iter_mut()
    }

    /// The ids of all items, in the order in which they were added.
    pub fn ids(&self) -> impl DoubleEndedIterator<Item = Id<D, T>> + use<D, T> {
        (0..self.items.len()).map(Id::new)
    }
}

impl<D, T> Index<Id<D, T>> for Arena<D, T> {
    type Output = T;

    fn index(&self, id: Id<D, T>) -> &T {
        &self.items[id.position()]
    }
}

impl<D, T> IndexMut<Id<D, T>> for Arena<D, T> {
    fn index_mut(&mut self, id: Id<D, T>) -> &mut T {
        &mut self.items[id.position()]
    }
}

/// A value for each item of an [`Arena<D, T>`].
pub struct SideTable<D, T, V> {
    values: Vec<V>,
    kind:   PhantomData<fn() -> (D, T)>,
}

impl<D, T, V: Clone> SideTable<D, T, V> {
    /// Makes a table for an arena that has `len` items. All get the same `value`.
    pub fn new(len: usize, value: V) -> SideTable<D, T, V> {
        SideTable { values: vec![value; len], kind: PhantomData }
    }
}

impl<D, T, V> Index<Id<D, T>> for SideTable<D, T, V> {
    type Output = V;

    fn index(&self, id: Id<D, T>) -> &V {
        &self.values[id.position()]
    }
}

impl<D, T, V> IndexMut<Id<D, T>> for SideTable<D, T, V> {
    fn index_mut(&mut self, id: Id<D, T>) -> &mut V {
        &mut self.values[id.position()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_lead_to_their_items() {
        let mut arena = Arena::<(), &str>::new();
        let a = arena.push("a");
        let b = arena.push("b");
        arena[a] = "c";
        assert_eq!((arena[a], arena[b], arena.len()), ("c", "b", 2));
        assert_eq!(arena.ids().collect::<Vec<_>>(), [a, b]);
        assert_eq!(size_of::<Option<Id<(), &str>>>(), 4);
    }
}
