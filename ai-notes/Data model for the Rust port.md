# Data model for the Rust port

How the nodes in `paths.d` and `state.d` refer to each other in the port. Sizes are for 64-bit; assert them at compile time.

## Decided 2026-12-25: typed `u32` ids into `Vec`s, not pointers

`Id<T>` wraps a `NonZeroU32` (position + 1), so an optional link takes 4 bytes. `Arena<T>` wraps a `Vec<T>` and can only append, look up, iterate and be cleared as a whole: nodes are never removed one at a time, because the UI keeps pointing at deleted ones. Together they are about 40 lines without `unsafe`.

What rules out the others:

- **References (`&'a Node` with `Cell`)**: a restart of live sampling must free all groups, which `&'static` can't do, and with `&'a` the struct that owns the nodes would borrow from itself. In a prototype with 1.92 million nodes, the peak was 131 MiB, and 102 MiB with ids.
- **Raw pointers**: links are 8 bytes, as with references, and every use needs `unsafe`.
- **Crates**: an optional id takes 8 bytes with `la-arena` and `slotmap` (measured), and `slotmap` pays for removal, which we don't do. `cranelift-entity` would work, with a separate `PackedOption` type, but replaces only those 40 lines.

Rules:

- `push` checks the conversion to `u32` and stops the program with "too many ..." when it fails. The first table to get there would be the links below, with `--expert`, when paths, nodes and links take 86 GB; D needs 137 GB for the same data.
- Offsets into `Vec`s that hold runs of items (the paths of all groups, name bytes) are `usize`, because 2^32 paths are only 34 GB.
- Only the arena module converts between ids and integers. If a growing `Vec` ever costs too much memory (or address space, on armv6l), store fixed chunks inside `Arena`; callers don't change.
- An id isn't an index in a `.btdu` file. The reader must translate, because old files can contain a `SubPath` twice.

| | D | Rust |
|---|---|---|
| `BrowserPath` | 80 | 48 |
| `SubPath` | 48 | 36 |
| `GlobalPath` | 16 | 8 |

## Decided 2026-12-25: how a node finds its groups

Today `PathData.next` leads to a group, and each step scans all paths of that group to find the node's place in it, then again to count how often the node occurs. Instead, each node heads a list of links, `Link { group, next }`, 8 bytes each. Linking a group adds one link for each of its paths that has a node, so a node that occurs twice in a group gets two adjacent links. Other code sees only this:

	/// Each group with a path at `node`, once, with the number of its paths there.
	fn groups_at(&self, node: NodeId) -> impl Iterator<Item = (GroupId, u32)>;

- A link leads to a group, never to a position in its list of paths, because eviction shifts those.
- A group stores the node of its representative. With `--expert`, a second `Vec` has the node of every path. Without it, the other paths don't need anything, although D allocates 16 empty bytes for each.
- Per path: 8 bytes by default, 20 with `--expert`; D needs 32 in both cases (16 on armv6l).
- `rustc` compiled this, and the shared and exclusive counts agreed with brute force for 20,000 random groups. That test didn't cover eviction.

Nobody has measured how many groups a real node has or how many paths a real group has. Change the storage behind `groups_at` if real exports show that something else is smaller.

## Decided 2026-12-25: the three special nodes

`subPathRoot` and each `browserRoot` are the first item of their arena, and have `parent: None`. `marked` isn't a node: it never has a name, parent or children, and 14 places compare a node with its address. It becomes a struct of totals, and "the UI is showing the marks" becomes a variant of an enum that says what the UI is showing.

## Decided by the user 2026-12-25: the `--compare` baseline has arenas of its own

	struct App {
	    main:     Dataset<Main>,
	    baseline: Option<Dataset<Baseline>>,
	}

`Dataset<D>` owns its nodes, `SubPath`s, subvolume roots, groups and links, and its ids are `Id<D, T>`, so using an id of the main data on the baseline is a compile error (tried with `rustc`).

- D allocates the nodes of both from shared arenas. This is why a `.btdu` export made after `--compare` with a `.btdu` baseline contains the baseline's file names; in the port, that can't happen. It is a deliberate difference from D's output.
- The shared arenas don't save memory in D: `binexp.d:795` creates each imported `SubPath` without adding it to its parent's children, so nothing else ever finds it.
- One module looks up a node of the main tree in the baseline, by name, as `findInCompareTree` does. Nothing outside it keeps baseline ids.
- Items that only the baseline has still get an empty node in the main tree, as in D, so that the UI can point at them.
- A restart of sampling can also drop the main `SubPath`s, which D keeps, because the UI holds only ids of tree nodes.

Rejected: **one tree with numbers for both datasets.** It wouldn't need the lookup or the empty nodes, but about 20 loops over children would each have to skip items that only the other dataset has, and a path that was a file in one and is a directory in the other would break the rule that a node has either groups or children. Reconsider it if comparing grows, for example to more than two datasets.
