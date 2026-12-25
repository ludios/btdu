# Tricky areas for a Rust port

Written 2026-12-25 from a read of all of `source/btdu/` at fe166ff9cd15, plus the parts of its D dependencies that it calls. [Porting D to Rust.md](Porting%20D%20to%20Rust.md) has the method and the general D traps (random numbers, `real`, unstable sort, asserts, byte strings, indices instead of pointers); this file has the traps in btdu's own design. **(ran)** marks what a throwaway D or Rust program confirmed; everything else comes from reading.

Hardest first: eviction, how workers exit, the deletion thread, the ncurses wrapper. The rest is mostly mechanical.

## Bugs in the D code that a faithful port would copy

- **Deleted data stays in the parent's total**, without `--expert`, where only the representative path of a group gets a `BrowserPath`. The parent then shows more samples than its children add up to (ran, debug and release builds). Two ways to get there:
	- Delete a directory in which two files share an extent. Evicting the first file makes the second one the representative, which creates a new node inside the doomed directory. `markForDeletion` already ran, so that node isn't marked, isn't evicted, and is unlinked together with its samples.
	- Delete a file that uses one extent twice. The loop at `state.d:613` removes only the one of the two equal paths that has a node; the other becomes the representative, and the samples go back to the deleted file. `state.d:822` also links the group into a list whose head is already that group, which makes a cycle. Debug builds then hang, in the check at the end of `evictPathFromSharingGroups` (ran).
	- One fix covers both: for each group, remove every path under the deleted item at once, and only then choose a new representative and add the samples back.
	- To reproduce in a unittest: set `expert = false`, build groups with `Subprocess.saveSharingGroup` as the unittests in `subproc.d` do, then call `remove(false)` on the node.
- **`*.log` doesn't match `x.log.log`** in `--prefer`/`--ignore` (ran): ae's matcher keeps the first position where the rest of the pattern fits, even if characters are left over. `globset` matches it.
- **The P and I keys can't undo a rule for a name like `foo[1]`**: `browser.d:314` parses the real path as a glob, and that glob doesn't match its own path (ran).
- **A corrupt `.btdu` file can index out of bounds**: `binexp.d:936` doesn't check `parentRootIndex`, unlike the other indices.
- **A name that isn't UTF-8 can throw in the "Shares data with" table**: `pathabbrev.d` converts paths with `to!dstring`, which throws `UTFException` on such a name (ran for the conversion only).

## Tree and sharing groups

- **The order of the four phases in `populateOrUnpopulateBrowserPathsFromSharingGroup` matters.** `updateStructure` copies the children's current sums into a new `AggregateData`, so it must run after the nodes are created but before the group is linked; otherwise samples count twice.
- **Lists change while they are being walked.** `doDelete` (`paths.d:1408`) unlinks a node whose `nextSibling` the caller still follows, and eviction appends nodes (`<DELETED>`, new representatives). Linked lists of indices survive this; an iterator over a `Vec` of children doesn't.
- **Never free or reuse a node.** The selection, `directoryState`, `previousPath`, `deleter.items` and the info panel ("This item was deleted…") keep pointing at unlinked nodes.
- **A group is a hash set key that is edited in place.** Remove it from the set before editing its paths. `hashbrown::HashTable` fits, because the key lives in the arena; `std`'s `HashMap` can't do this lookup.
- **`GlobalPath`: `==` compares pointers, `<` compares contents.** Don't implement both `Eq` and `Ord` on it. `identityLess` is a third order, used to sort the paths of a group.
- **Path order is per component** (`a/b` < `a-b`, although `-` < `/` as bytes) (ran), and "shortest" counts the bytes of the displayed form, including the `<>` around special names. Don't use `std::path::Path`, which considers `a//b/` equal to `a/b` (ran).
- **Three nodes live outside the allocators and are recognized by address**: `marked`, `subPathRoot` (index -1 in `.btdu` files) and each `browserRoot`. Give them reserved indices.
- **Calls go up through the layers**: `BrowserPath.remove` → `incrementGeneration` → `kill` on each worker. Return the effect to the caller instead.
- **`markTotalSamples` goes below zero** during eviction after a mark changed (`state.d:873`), and then back (ran). Rust debug builds panic there.

## Workers

- **SIGPIPE is what ends a worker.** Its SIGTERM and SIGINT handler does nothing (`sample.d:63`), so `terminate()` works only because it closes the pipe first. Rust ignores SIGPIPE before `main` (ran), so `write` returns `EPIPE` instead: the worker must then exit at once, without sending `FatalErrorMessage` or printing on the terminal. A port that misses this leaves workers reading the disk forever.
- For the same reason `println!` panics in `btdu --headless … | head`. Restoring `SIG_DFL` solves both.
- **The SIGUSR1 handler clears a hash map** (`sample.d:336`). In Rust, only increment an `AtomicU32` there. Store the generation with each cached root and check it after resolving: today a signal between `sample.d:383` and `:385` caches a root whose message the main process discards, and a later sample can then fail with "Unknown inode root", which ends btdu.
- **`EINTR` from the main loop's `select` is a wake-up, not an error**: SIGINT in headless mode and window resizes arrive that way.
- **`wantData` runs before each message**, which makes `--max-samples` exact. It reads the limit through a pointer into `SamplingRun`; pass the limit as an argument instead. Split the receive buffer from the rest of `Subprocess`, because `parse` lends the messages out of the buffer while the handler changes the struct.
- **`unshare(CLONE_NEWNS)`** (`mount.d:98`) affects only the calling thread, so call it before starting any thread.

## Deletion thread (`ui/deletion.d`)

- **It reads the tree while the main thread adds samples to it** (`main.d:293` pauses only for `paused` and rebuilds). Rust won't allow that. Marks can't change while the popup is open, so copy the excluded paths before starting the thread, and give it only that copy.
- `state.stopping` and `state.status` cross threads without consistent locking. Use an atomic and channels, including for the subvolume confirmation.
- **`std::fs::remove_dir_all` can't replace it**: that would ignore exclusions, and would empty nested subvolumes (inode 2 or 256) without asking. `std::fs::read_dir` can't open a directory relative to a file descriptor, so use `rustix` or `nix`, and add `O_NOFOLLOW`, which ae leaves out.

## Terminal UI (`ui/curses.d`, `ui/browser.d`)

- **`ncurses` and `pancurses` have RustSec advisories without a patched version** (RUSTSEC-2019-0006, RUSTSEC-2019-0005). A grid of cells, such as ratatui's `Buffer`, is a better base.
- **ratatui's widgets can't replace `Wand`.** It wraps words by reading them back from the screen (`curses.d:232`), measures by drawing off screen (`:548`), uses negative coordinates, and draws again if the scroll position was wrong (`browser.d:1343`). Port `Wand` itself onto the grid, and pass `&mut Wand` into each closure instead of capturing it.
- Drawing closures run more than once, and `writeOffset` depends on that: its static `maxWidth` grows in the measuring pass (`browser.d:1259`).
- **Drawing changes the tree**: `update()` finishes deletions, and compare mode adds placeholder nodes (`browser.d:481`, and `impexp.d:466` during an export).
- **Replace control characters yourself**, as `curses.d:953` does; otherwise a file name can send escape sequences to the terminal. In `unicode-width` 0.2.3, ESC has width `None` as a `char` but 1 as a `str` (ran).
- **ncurses also handles** Ctrl+C, SIGTERM, Ctrl+Z and resizes. In crossterm's raw mode, Ctrl+C and Ctrl+Z are ordinary keys.
- `pathabbrev.d` picks what to shorten from the edit path of Phobos's `levenshteinDistanceAndPath`, so ties between equally short paths affect the display. It also counts code points, not columns, so wide characters overflow.
- The UI falls back to stderr or `/dev/tty` when stdout is redirected (`curses.d:59`); `-o -` needs this.
- `endwin` runs in a destructor. `panic = "abort"` and `process::exit` skip destructors, which leaves the terminal broken.

## btrfs ioctls

- **`btrfs-uapi` 0.13.0 covers these ioctls, but don't use its `ino_paths`**: it silently skips paths that aren't UTF-8, and its buffer is 4 KiB instead of 64 KiB, so files with many hard links lose paths. Its errors also don't say which ioctl failed.
- **Error names are data.** "logical ino" with `ENOENT` becomes `<UNUSED>`, and "logical ino", "ino paths" and "open" are node names in the tree, in exports and in the UI's explanations. Carry (operation, errno) in the error type.
- **Alignment**: tree search results are unaligned (use `read_unaligned` or `zerocopy`), and a `[u8; 65536]` isn't aligned enough for `btrfs_data_container`.
- **Tree search treats (objectid, type, offset) as one long key.** Filter the results by each field, and continue from the last key plus one, with carry. Reset `nr_items` before each call, because the kernel overwrites it (the D library doesn't reset it).
- **`BLKGETSIZE64` encodes `size_t`, not `u64`.** `nix::ioctl_read!` with `u64` makes the wrong number on 32-bit, and CI builds armv6l.

## File formats

- **serde_json's recursion limit rejects trees deeper than 63 directories** (ran). Use `disable_recursion_limit` and a big enough stack; Rust's spawned threads get only 2 MiB.
- **btdu's JSON isn't always valid JSON.** Bytes that aren't UTF-8 are written as they are (ran). serde_json rejects them in a `String` field but reads them with `serde_bytes` (ran); writing them needs your own string writer.
- The root's `name` is `null`, not `""` (ran). `<`, `>` and `&` are written as `\u003c` and so on.
- `distributedSamples` has only 7 significant digits, because the format is `%17e` (probably meant `%.17e`), so a JSON round trip loses precision.
- **An empty `Offset` has all three fields at `u64::MAX`.** `logical` alone isn't enough: unallocated space also has `logical == u64::MAX`.
- **`.btdu` deltas and -1 indices need wrapping arithmetic** (`binexp.d:533`). The string table must be sorted by bytes, because the writer searches it with a binary search.
- Imported groups never enter `sharingGroups` (ran), so eviction after an import doesn't merge groups that became equal.

## When comparing the port with the D program

- **Don't compare exports byte for byte.** `seenAs` comes out in another order on each run, and children can follow memory addresses instead of creation order, because `identityLess` sorts pointers (both ran). Sort children by name and treat `seenAs` as a map.
- **Test values for the random numbers**, printed by D and reproduced with `rand_mt` 6.1.0 plus the algorithm in the other note (ran). `--seed=0` gives worker seeds 2357136044, 2546248239, 3071714933, 3626093760. Worker 0 with a `totalSize` of 10^12 then samples 603952854181, 904490366072, 681835566754, 998487961044, 899807550487. With 2^63+1, which exercises the retry: 2948243904490366072, 7208752681835566754, 2053719866408104328.
- `sampleIndexToSector` with `f64` returns 8192, one past the end, for the last byte of a filesystem of 2^60+1 bytes (ran). Use `u128`.

## Things to leave out of the port

- `devices` in `StartMessage` and `state.d`: the main process never reads it, and it points into a receive buffer that gets overwritten.
- The `memoize` around `abbreviatePath`, which never forgets an entry. A cache per frame is enough.
- `initLocale` and its test characters, if widths come from `unicode-width` instead of libc.
