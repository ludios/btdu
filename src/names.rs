//! Trees of names, such as directories with the files in them.

use std::cmp::Ordering;
use std::hash::BuildHasher;
use std::iter;

use hashbrown::{DefaultHashBuilder, HashTable};

use crate::arena::{Arena, Id};

/// Whether a name stands for something else than a file.
pub fn is_special(name: &[u8]) -> bool {
    name.first() == Some(&0)
}

/// Appends a name to `out` as the interface shows it: special names in angle brackets.
pub fn print_name(name: &[u8], out: &mut Vec<u8>) {
    match name.strip_prefix(b"\0") {
        Some(special) => out.extend([b"<", special, b">"].concat()),
        None          => out.extend(name),
    }
}

/// Up to this many bytes of a name are stored in the node itself.
const INLINE: usize = 23;

/// The name of a node: its bytes, or where they are if there are more than [`INLINE`].
#[derive(Clone, Copy)]
struct Name {
    /// The number of bytes, or [`Name::LONG`].
    length: u8,
    /// The bytes, or for a long name the start and the end in [`NameTree::long_names`].
    bytes: [u8; INLINE],
}

impl Name {
    const LONG: u8 = u8::MAX;

    /// The bytes of the name. `long_names` are those of the tree that the node belongs to.
    fn get<'a>(&'a self, long_names: &'a [u8]) -> &'a [u8] {
        if self.length != Name::LONG {
            return &self.bytes[..usize::from(self.length)];
        }
        let position = |at: usize| {
            u64::from_le_bytes(self.bytes[at..at + 8].try_into().expect("a u64 has 8 bytes")) as usize
        };
        &long_names[position(0)..position(8)]
    }
}

pub type NodeId<D, T> = Id<D, Node<D, T>>;

/// An entry in a [`NameTree`], with whatever else the tree is for in `data`.
pub struct Node<D, T> {
    parent:       Option<NodeId<D, T>>,
    last_child:   Option<NodeId<D, T>>,
    /// The next node in the same directory. After the last one comes the first one.
    next_sibling: Option<NodeId<D, T>>,
    name: Name,
    pub data: T,
}

/// A tree of names. Its root has an empty name.
///
/// Names are bytes, because Linux doesn't require them to be UTF-8. A name that starts with a NUL
/// byte isn't the name of a file. It stands for something else, such as the kind of a chunk.
pub struct NameTree<D, T> {
    nodes: Arena<D, Node<D, T>>,
    long_names: Vec<u8>,
    root: NodeId<D, T>,
    /// Finds nodes by their parent and name, because a directory can contain very many.
    index: HashTable<NodeId<D, T>>,
    hasher: DefaultHashBuilder,
}

impl<D, T> NameTree<D, T> {
    /// Makes a tree that has only a root.
    pub fn new(root: T) -> NameTree<D, T> {
        let mut nodes = Arena::new();
        let name = Name { length: 0, bytes: [0; INLINE] };
        let root = nodes.push(Node { parent: None, last_child: None, next_sibling: None, name, data: root });
        NameTree { nodes, long_names: Vec::new(), root, index: HashTable::new(), hasher: DefaultHashBuilder::default() }
    }

    pub fn root(&self) -> NodeId<D, T> {
        self.root
    }

    /// The number of nodes, including the root and nodes that were unlinked.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// All nodes, in the order in which they were made. The root is the first.
    pub fn ids(&self) -> impl DoubleEndedIterator<Item = NodeId<D, T>> + use<D, T> {
        self.nodes.ids()
    }

    pub fn data(&self, node: NodeId<D, T>) -> &T {
        &self.nodes[node].data
    }

    pub fn data_mut(&mut self, node: NodeId<D, T>) -> &mut T {
        &mut self.nodes[node].data
    }

    pub fn name(&self, node: NodeId<D, T>) -> &[u8] {
        self.nodes[node].name.get(&self.long_names)
    }

    pub fn parent(&self, node: NodeId<D, T>) -> Option<NodeId<D, T>> {
        self.nodes[node].parent
    }

    /// The nodes in a directory, in the order in which they were added.
    pub fn children(&self, node: NodeId<D, T>) -> impl Iterator<Item = NodeId<D, T>> {
        let last = self.nodes[node].last_child;
        let first = last.and_then(|last| self.nodes[last].next_sibling);
        iter::successors(first, move |&child| {
            if Some(child) == last { None } else { self.nodes[child].next_sibling }
        })
    }

    /// The node, its parent, and so on up to the root.
    pub fn ancestors(&self, node: NodeId<D, T>) -> impl Iterator<Item = NodeId<D, T>> + Clone {
        iter::successors(Some(node), |&node| self.nodes[node].parent)
    }

    /// The names that lead from the root to the node. The root's own name isn't among them.
    pub fn path(&self, node: NodeId<D, T>) -> Vec<&[u8]> {
        let mut names: Vec<_> = self.ancestors(node).map(|node| self.name(node)).collect();
        names.pop();
        names.reverse();
        names
    }

    pub fn find(&self, parent: NodeId<D, T>, name: &[u8]) -> Option<NodeId<D, T>> {
        let is_same = |&node: &NodeId<D, T>| self.nodes[node].parent == Some(parent) && self.name(node) == name;
        self.index.find(self.hash(parent, name), is_same).copied()
    }

    /// The hash of a node in `index`.
    fn hash(&self, parent: NodeId<D, T>, name: &[u8]) -> u64 {
        self.hasher.hash_one((Some(parent), name))
    }

    /// Makes a node that knows its parent, but that the parent's children don't include.
    pub fn add_unlisted(&mut self, parent: NodeId<D, T>, name: &[u8], data: T) -> NodeId<D, T> {
        assert!(!name.is_empty() && !name.contains(&b'/'), "{name:?} can't be the name of a file");
        let mut bytes = [0; INLINE];
        let mut length = name.len() as u8;
        if name.len() <= INLINE {
            bytes[..name.len()].copy_from_slice(name);
        } else {
            length = Name::LONG;
            bytes[..8].copy_from_slice(&(self.long_names.len() as u64).to_le_bytes());
            self.long_names.extend_from_slice(name);
            bytes[8..16].copy_from_slice(&(self.long_names.len() as u64).to_le_bytes());
        }
        let name = Name { length, bytes };
        self.nodes.push(Node { parent: Some(parent), last_child: None, next_sibling: None, name, data })
    }

    /// Finds the node `name` in `parent`, or adds it at the end.
    pub fn find_or_add(&mut self, parent: NodeId<D, T>, name: &[u8]) -> NodeId<D, T>
    where
        T: Default,
    {
        if let Some(node) = self.find(parent, name) {
            return node;
        }
        let node = self.add_unlisted(parent, name, T::default());
        let first = match self.nodes[parent].last_child {
            Some(last) => self.nodes[last].next_sibling.replace(node),
            None       => Some(node),
        };
        self.nodes[node].next_sibling = first;
        self.nodes[parent].last_child = Some(node);
        self.index.insert_unique(self.hash(parent, name), node, |&node| {
            let node = &self.nodes[node];
            self.hasher.hash_one((node.parent, node.name.get(&self.long_names)))
        });
        node
    }

    /// Finds the node that `names` lead to from `start`, and adds what doesn't exist.
    pub fn find_or_add_path<'a>(
        &mut self,
        start: NodeId<D, T>,
        names: impl IntoIterator<Item = &'a [u8]>,
    ) -> NodeId<D, T>
    where
        T: Default,
    {
        names.into_iter().fold(start, |node, name| self.find_or_add(node, name))
    }

    /// Drops children for which `keep` returns false. The nodes, and what is below them, stay.
    pub fn retain_children(&mut self, parent: NodeId<D, T>, mut keep: impl FnMut(&Self, NodeId<D, T>) -> bool) {
        let children: Vec<_> = self.children(parent).collect();
        let mut kept = Vec::new();
        for child in children {
            if keep(self, child) {
                kept.push(child);
            } else {
                let entry = self.index.find_entry(self.hash(parent, self.name(child)), |&node| node == child);
                entry.expect("all children are in the index").remove();
            }
        }
        self.nodes[parent].last_child = kept.last().copied();
        for (index, &child) in kept.iter().enumerate() {
            self.nodes[child].next_sibling = Some(kept[(index + 1) % kept.len()]);
        }
    }

    /// The deepest node that contains both, which can be one of them.
    pub fn common_ancestor(&self, a: NodeId<D, T>, b: NodeId<D, T>) -> NodeId<D, T> {
        let depth_a = self.ancestors(a).count();
        let depth_b = self.ancestors(b).count();
        let above_a = self.ancestors(a).skip(depth_a.saturating_sub(depth_b));
        let above_b = self.ancestors(b).skip(depth_b.saturating_sub(depth_a));
        above_a.zip(above_b).find(|(a, b)| a == b).expect("the root contains everything").0
    }

    /// Compares two paths name by name, from the root downwards.
    pub fn compare(&self, a: NodeId<D, T>, b: NodeId<D, T>) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        self.path(a).cmp(&self.path(b))
    }

    /// Appends the path to `out` as the interface shows it: with a slash before each name.
    pub fn print(&self, node: NodeId<D, T>, out: &mut Vec<u8>) {
        for name in self.path(node) {
            out.push(b'/');
            print_name(name, out);
        }
    }

    /// The number of bytes that [`NameTree::print`] appends.
    pub fn printed_length(&self, node: NodeId<D, T>) -> usize {
        // The brackets around a special name take one byte more than its NUL
        self.ancestors(node)
            .map(|node| self.name(node))
            .filter(|name| !name.is_empty())
            .map(|name| 1 + name.len() + usize::from(is_special(name)))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Tree = NameTree<(), u8>;

    fn names(path: &str) -> impl Iterator<Item = &[u8]> {
        path.split('/').map(str::as_bytes)
    }

    fn printed(tree: &Tree, node: NodeId<(), u8>) -> String {
        let mut out = Vec::new();
        tree.print(node, &mut out);
        assert_eq!(out.len(), tree.printed_length(node));
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn long_and_short_names_are_kept() {
        let mut tree = Tree::new(0);
        let lengths = [1, 22, 23, 24, 25, 254, 255, 256, 70000];
        let nodes = lengths.map(|length| tree.find_or_add(tree.root(), &vec![b'x'; length]));
        for (node, length) in nodes.into_iter().zip(lengths) {
            assert_eq!(tree.name(node), vec![b'x'; length]);
            assert_eq!(tree.find(tree.root(), &vec![b'x'; length]), Some(node));
        }
    }

    #[test]
    fn paths_are_added_once_and_children_keep_their_order() {
        let mut tree = Tree::new(0);
        let root = tree.root();
        let c = tree.find_or_add_path(root, names("a/b/c"));
        assert_eq!(tree.find_or_add_path(root, names("a/b/c")), c);
        let b = tree.parent(c).unwrap();
        let others = ["z", "a", "\0X"].map(|name| tree.find_or_add(b, name.as_bytes()));
        assert_eq!(tree.children(b).collect::<Vec<_>>(), [c, others[0], others[1], others[2]]);
        assert_eq!(tree.len(), 7);
        assert_eq!(printed(&tree, others[2]), "/a/b/<X>");
        assert_eq!(printed(&tree, root), "");

        assert_eq!(tree.common_ancestor(c, others[0]), b);
        assert_eq!(tree.common_ancestor(c, c), c);
        assert_eq!(tree.common_ancestor(tree.parent(b).unwrap(), c), tree.parent(b).unwrap());

        tree.retain_children(b, |tree, child| tree.name(child) != b"z" && child != others[2]);
        assert_eq!(tree.children(b).collect::<Vec<_>>(), [c, others[1]]);
        tree.retain_children(b, |_, child| child != c);
        assert_eq!(tree.children(b).collect::<Vec<_>>(), [others[1]]);
        tree.retain_children(b, |_, _| false);
        assert_eq!(tree.children(b).count(), 0);
        assert_eq!(printed(&tree, c), "/a/b/c");
        assert_ne!(tree.find_or_add(b, b"c"), c);
    }

    #[test]
    fn paths_are_compared_name_by_name() {
        let mut tree = Tree::new(0);
        let sorted = ["\0X", "a", "a/b", "a/b/c", "a/c", "a-b", "ab", "b", "\u{e9}"];
        let nodes = sorted.map(|path| tree.find_or_add_path(tree.root(), names(path)));
        for (i, &a) in nodes.iter().enumerate() {
            assert_eq!(tree.compare(tree.root(), a), Ordering::Less);
            for (j, &b) in nodes.iter().enumerate() {
                assert_eq!(tree.compare(a, b), i.cmp(&j), "{} and {}", sorted[i], sorted[j]);
            }
        }
        let twin = tree.add_unlisted(tree.root(), b"a", 0);
        assert_eq!(tree.compare(twin, nodes[1]), Ordering::Equal);
        assert_ne!(twin, nodes[1]);
    }

    #[test]
    fn nodes_are_small() {
        assert_eq!(size_of::<Node<(), ()>>(), 36);
    }
}
