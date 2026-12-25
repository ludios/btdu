# Data model for the Rust port

How the nodes in `paths.d` and `state.d` refer to each other in the port, and who owns them. Decided 2026-12-25. Line numbers refer to 913c80ebb553. Sizes are for 64-bit; assert them at compile time under `#[cfg(target_pointer_width = "64")]`.

	struct App {
	    main:     Dataset<Main>,
	    baseline: Option<Dataset<Baseline>>,  // --compare
	}

`Dataset<D>` owns its tree nodes, aggregates, `SubPath`s, subvolume roots, groups and links, each in an `Arena<D, T>`. `Main` and `Baseline` are empty types, so using an id of the main data on the baseline is a compile error (tried).

## Typed `u32` ids into `Vec`s, not pointers

`Id<D, T>` wraps a `NonZeroU32` (position + 1), so an optional link takes 4 bytes. `Arena<D, T>` wraps a `Vec<T>` and can only append, look up and iterate: nodes are never removed one at a time, because the UI keeps pointing at deleted ones. Together they are about 40 lines without `unsafe`.

What rules out the others:

- **References (`&'a Node` with `Cell`)**: tree nodes survive a restart of sampling, but the groups that they lead to must be freed. A node can't keep a reference to something that is freed before it, so the links would need a table of their own, and the struct that owns everything would borrow from itself. In a prototype with 1.92 million nodes, the peak was 131 MiB, and 102 MiB with ids.
- **Raw pointers**: links are 8 bytes, as with references, and following one needs `unsafe`.
- **Crates**: an optional id takes 8 bytes with `la-arena` and `slotmap` (measured), and `slotmap` pays for removal, which we don't do. `cranelift-entity` would work, with a separate `PackedOption` type, but replaces only those 40 lines.

Rules:

- `push` checks that position + 1 fits in a `u32`, and otherwise stops the program with "too many ...".
- Offsets into `Vec`s that hold runs of items (the paths of all groups, the bytes of long names) are `usize`, because 2^32 paths are only 34 GB.
- Only the arena module converts between ids and integers. If a growing `Vec` ever costs too much memory, store fixed chunks inside `Arena`; callers don't change.
- **A hash index finds a node by its parent and name**, and a node stores its last child instead of its first; the children form a ring. In D, adding a file walks through its whole directory. For an export of aclank's root filesystem with 1.4 million samples, that took 96% of the time of an import: 22 s in D, 16 s in Rust before the index, 0.3 s with it.
- **Names** take 24 bytes with an alignment of 1: a length byte, then up to 23 bytes inline, or the offset and length of a longer name, packed as bytes. With an aligned `usize` inside, `SubPath` would grow to 40 bytes.

| | D | Rust |
|---|---|---|
| `BrowserPath` | 80 | 48 (with a 4-byte id for its `AggregateData`) |
| `SubPath` | 48 | 36 |
| `GlobalPath` | 16 | 8 |

## How a node finds its groups

In D, `PathData.next` leads to a group, and each step scans the paths of that group to find the node's place in it. Counting how often the node occurs is another scan. Instead, each node heads a list of links, `Link { group, next }`, 8 bytes each. A group adds one link for each of its paths that has a node, all at once, so a node that occurs twice in a group gets two adjacent links. Other code sees only this:

	/// The groups linked to `node`, each once, with the number of its links there. Without --expert, only the
	/// representative path of a group is linked, so the number is 1. Groups that were merged into others have 0 samples.
	fn groups_at(&self, node: Id<D, Node<D>>) -> impl Iterator<Item = (Id<D, Group<D>>, u32)>;

A group stores the index of its representative path and the node of that path. With `--expert`, a second `Vec` has the node of every path. Rules that keep the counts right:

- **Linking:** link a group only while it has 0 samples. Then add the samples to the group and to the totals above it in one step. This replaces the order of phases that D needs, because a total that is copied from the children in between doesn't include the new samples.
- **Deletion**, after marking the nodes:
	1. For every group that has a deleted path, take its samples out of the totals and out of the group, and keep them aside.
	2. Empty the link lists of the deleted nodes. They lead only to those groups.
	3. For each of those groups: remove the deleted paths, choose another representative if it was among them, find or add the group in the set, link it if it isn't linked there, and put the samples back. Keep a representative that wasn't deleted: an import doesn't contain the `--prefer` and `--ignore` rules that chose it, so choosing again could move samples to another path.
- **Rebuild:** drop all links, set the totals to 0, and link each group again. Every dataset has groups, because the port doesn't import JSON.
- **Restart:** replace the arenas of the groups, links, paths and `SubPath`s by new ones (`Vec::clear` would keep the memory), empty the link lists of the tree nodes, and set the totals to 0, including those of the marked items. The tree nodes, their ids, marks and names stay, so their long names must be stored apart from those of the `SubPath`s.

A throwaway Rust program followed these rules for 20,000 random runs with 175,000 deletions, rebuilds under another rule, and restarts. The represented samples of every node, and the shared and exclusive samples of every leaf, always agreed with brute force, with and without `--expert`. It failed at once without step 2. It didn't cover offsets, durations or marks. Write such a test for the port too.

Memory: 8 bytes for each path of a group plus 8 for each group; with `--expert`, 20 for each path. D needs 32 for each path (16 on armv6l). We don't have numbers from real exports on how many groups a node has or how many paths a group has. Change the storage behind `groups_at` if they show that something else is smaller.

## Special nodes

`subPathRoot` and `browserRoot` are the first item of their arena in each dataset, and have `parent: None`. `marked` isn't a node: it never has a name, parent or children, and 14 places compare a node with its address. It becomes an `AggregateData` plus `markTotalSamples`, and "the UI is showing the marks" becomes a variant of an enum that says what the UI is showing.

## `.btdu` files

- Ids aren't the indices in the file. The reader and the writer both translate: `subPathRoot` is -1 in the file and isn't in its table.
- The reader keeps two equal `SubPath`s apart, as D does, because merging them changes `seenAs`.
- **The writer writes only the `SubPath`s that a root or a group of the main data uses.** This is a deliberate difference from D, which writes its whole `SubPath` arena, shared by both datasets, so an export made after `--compare` with a `.btdu` baseline contains the baseline's file names. Files with that leak exist, so a separate arena alone isn't enough. (If D saved a mark on an item that only the baseline had, its name can't be told from a real one.) After a restart, D also writes the names from before it.
- Sharing the arena doesn't make D reuse `SubPath`s: `visitSubPaths` in `binexp.d` creates each imported one without adding it to its parent's children, so a lookup by name never finds it.

## Comparing with the baseline

The user chose separate arenas for the baseline over one tree with numbers for both datasets, and over arenas shared by both as in D. The user also chose to show items that only the baseline has without adding anything to the main tree:

	enum Item {
	    MainOnly(Id<Main, Node<Main>>),
	    Both(Id<Main, Node<Main>>, Id<Baseline, Node<Baseline>>),
	    BaselineOnly(Id<Baseline, Node<Baseline>>),
	}

	/// What is at `path` (names, from the root), or None if neither tree has it.
	fn find(&self, path: &[Name]) -> Option<Item>;
	/// The children that `dir` has in either tree, joined by name.
	fn list(&self, dir: Item) -> Vec<Item>;

- One module knows both datasets, and has `Item` and these functions.
- **An `Item` is valid only until the trees change.** Samples, rebuilds and deletions add and remove nodes: a live run starts with an empty main tree, so at first every item of the baseline is `BaselineOnly`. So what the interface remembers (its position, the selection, the state of each directory) is a path, and it calls `find` again at each refresh. D remembers that `findInCompareTree` didn't find a node, and keeps showing "(new)" after a rebuild added it.
- **`BaselineOnly` doesn't mean deleted.** The file may not have been sampled yet, or, without `--expert`, another path represents its data. The info panel shows "(no samples)" as the new size, where D shows "~0".
- Marking or deleting a `BaselineOnly` item shows a message. Without `--compare`, btdu wouldn't show the item at all. `*`, which inverts the marks of all listed items, skips it. Opening it, P, I and `y` work, because they need only a path.
- If a file was a directory in the baseline, opening the `Both` item lists the baseline's children.
- The text output uses `list` too, but still leaves out items with less than 1% of the main data's samples, as D does: see "Tricky areas".
- D instead adds an empty node to the main tree for each item that only the baseline has, when the interface or the text output lists the directory. Later JSON exports and `--du` output contain those nodes, and `.btdu` exports contain the marked ones. They can also give a file children, which fails an assertion in the build with `debug(check)`. (All of this was run.)
