# Tricky areas for a Rust port

Written 2026-12-25 from a read of all of `source/btdu/` at fe166ff9cd15, plus the parts of its D dependencies that it calls. [Porting D to Rust.md](Porting%20D%20to%20Rust.md) has the method and the general D traps (random numbers, `real`, unstable sort, asserts, byte strings, indices instead of pointers); this file has the traps in btdu's own design. Line numbers refer to that commit. **(ran)** marks what a throwaway D or Rust program confirmed; everything else comes from reading.

Hardest first: eviction, how workers exit, the deletion thread, the ncurses wrapper. The rest is mostly mechanical.

## Bugs in the D code that a faithful port would copy

The user decided on 2026-12-25 to leave the first four in the D code and to fix them in the Rust port later. As the other note says, port the behavior first, and fix it in a separate commit.

- **`*.log` doesn't match `x.log.log`** in `--prefer`/`--ignore` (ran): ae's matcher keeps the first position where the rest of the pattern fits, even if characters are left over. `globset` matches it, but don't give it whole paths: btdu matches each path component by itself, and every rule also covers everything below its path.
- **The P and I keys can't undo a rule for a name like `foo[1]`**: `browser.d:314` parses the real path as a glob, and that glob doesn't match its own path (ran).
- **A corrupt `.btdu` file can index out of bounds**: `binexp.d:936` doesn't check `parentRootIndex`, and `binexp.d:879` accepts the parent -1 for every browser root, although only the first one can have it.
- **A name that isn't UTF-8 can throw in the "Shares data with" table**: `pathabbrev.d` converts paths with `to!dstring`, which throws `UTFException` on such a name. Drawing the table then ends btdu (ran).

These are also still in the D code:

- **A deletion that fails or is stopped partway changes nothing in the tree**, although some files are gone (`browser.d:414` handles only success). Return what was deleted along with the error.
- **A deletion can reach files that the user didn't mean** (from reading):
	- The path of the item is looked up again from `/`, so a symlink that replaced one of its parent directories is followed, and so is a filesystem that is mounted below the sampled one.
	- An imported name can be `..` or contain `/`.
	- If a directory is marked under two profiles, and a file in it is excluded under only one of them, the walk for the other profile deletes the file.
	- If a directory has replaced a file since the scan, btdu asks as for a file, and deletes the directory with everything in it.
- **Marks from a JSON import are mostly invisible**, which can delete excluded files (from reading): `fromJSON` sets the marks, but not `childrenHaveMark` on the directories above, so `enumerateMarks` doesn't reach them. M and D then say "No marks". After the user marks something else, D can find a marked subvolume, but the check at `deletion.d:177` doesn't find an excluded file inside it, so btdu deletes the whole subvolume after its usual question.
- **Only the selected node is evicted.** A file with extents in several places (such as `<SINGLE>` and `<RAID1>`) has a node under each, and the others keep their samples.
- **Deleting from a JSON import leaves the totals of the parent directories as they were**, because such an import has no groups to evict from.
- **P and I on a JSON import erase its numbers and leave the popup open**: `startRebuild` resets the tree, but there are no groups to rebuild it from, so the main loop never sees a rebuild finish (a reviewer ran it).
- **Workers can fall behind the generation counter for good.** Each deletion sends SIGUSR1, and signals that arrive while a worker is stopped collapse into one. After two deletions while paused, every later sample from that worker is discarded. Send the generation itself instead of counting signals.
- **With `--expert`, each rebuild adds the marked exclusive samples again**: `startRebuild` resets `markTotalSamples`, but not the exclusive total in `marked` (a reviewer ran it). Changing a mark resets both, so a rebuild is still correct if no samples arrived since then, as in an import or a paused run.
- **After a restart, a deleted node still points to its freed groups**, because the reset walks the tree from the root. The UI can still be showing that node.
- **Merging groups doesn't correct `numSingleSampleGroups`**, so the coverage estimate comes out too low.
- With `--compare`:
	- P and I erase the numbers of a JSON baseline, as they do for a JSON import.
	- With `--expert`, pressing `m` until it shows the distributed size ends btdu: `sizeMetricSampleType` has `assert(false)` for it (a reviewer ran it).
	- The text output leaves out items that only the baseline has (ran), and items that now have less than 1% of the samples, however much they shrank. If the current data has 0 samples, it prints nothing.
	- A live run doesn't warn if the baseline was sampled with another `--expert` or `--physical`, because `main.d:169` checks that only for imports, and there it compares with the options instead of the imported data. It doesn't warn about another filesystem either, because that check runs before the first worker reports the UUID.

## Tree and sharing groups

- **The order of the four phases in `populateOrUnpopulateBrowserPathsFromSharingGroup` matters.** `updateStructure` copies the children's current sums into a new `AggregateData`, so it must run after the nodes are created but before the group is linked; otherwise samples count twice.
- **Deletion marks the nodes, then evicts from the groups, then unlinks the nodes**, because eviction looks up paths in the tree to see whether they were deleted. It checks every group: without `--expert`, only a group's representative has a node, so a group can contain a deleted path without any deleted node leading to it. Test each case with and without `--expert`, and again after a rebuild; the represented samples must be the same.
- **A merged group stays behind with 0 samples** (a "tombstone"). It has the same paths as the group it was merged into, so eviction must edit its paths too, but not take it out of the set, which would remove the other group. Rebuilds and `.btdu` exports include it.
- **Never free or reuse a node.** The selection, `directoryState`, `previousPath`, `deleter.items` and the info panel ("This item was deleted…") keep pointing at unlinked nodes.
- **A group is a hash set key that is edited in place.** Remove it from the set before editing its paths. If the set stores only arena indices, use `hashbrown::HashTable`; `std`'s `HashMap` can't look up such a key by its contents.
- **`GlobalPath`: `==` compares pointers, `<` compares contents.** Don't implement both `Eq` and `Ord` on it. `identityLess` is a third order, used to sort the paths of a group.
- **Path order is per component** (`a/b` < `a-b`, although `-` < `/` as bytes) (ran); `GlobalPath` compares subvolume by subvolume first. And "shortest" counts the bytes of the displayed form, including the `<>` around special names. Don't use `std::path::Path`, which considers `a//b/` equal to `a/b` (ran).
- **Code recognizes the special nodes by address**: `subPathRoot` (index -1 in `.btdu` files), `marked`, and the `browserRoot` of the main and of the compare dataset. [Data model for the Rust port.md](Data%20model%20for%20the%20Rust%20port.md) says what they become.
- **Calls go up through the layers**: `BrowserPath.remove` → `incrementGeneration` → `kill` on each worker. Return the effect to the caller instead.
- **`markTotalSamples` goes below zero** during eviction after a mark changed (`state.d:873`), and then back (ran). Rust debug builds panic there.

## Workers

- **SIGPIPE is what ends a worker.** Its SIGTERM and SIGINT handler does nothing (`sample.d:63`), so `terminate()` works only because it closes the pipe first. Rust ignores SIGPIPE before `main` (ran), so `write` returns `EPIPE` instead: the worker must then exit at once, without sending `FatalErrorMessage` or printing on the terminal. A port that ignores the write error leaves workers reading the disk forever. Restarting (Shift+R) works differently, because a worker can be paused or stuck in an ioctl: it sends SIGKILL, and collects the exit status later (`subproc.d:484`).
- For the same reason `println!` panics in `btdu --headless … | head`. Restore `SIG_DFL` in the workers only: in the main process, a closed export pipe or clipboard helper would then kill btdu before it restores the terminal.
- **The SIGUSR1 handler clears a hash map** (`sample.d:336`). In Rust, only set an atomic there. Store the generation with each cached root and check it after resolving: today a signal between `sample.d:383` and `:385` caches a root whose message the main process discards, and a later sample can then fail with "Unknown inode root", which ends btdu. A signal between `:381` and `:383` does the same to the parent's message ("Unknown parent root").
- **`EINTR` from the main loop's `select` is a wake-up, not an error**: SIGINT in headless mode and window resizes arrive that way.
- **`wantData` runs before each message**, which makes `--max-samples` exact. It reads the limit through a pointer into `SamplingRun`; pass the limit as an argument instead. Split the receive buffer from the rest of `Subprocess`, because `parse` lends the messages out of the buffer while the handler changes the struct.
- **`unshare(CLONE_NEWNS)`** (`mount.d:98`) affects only the calling thread, so call it before starting any thread.

## Deletion thread (`ui/deletion.d`)

- **It reads the tree while the main thread adds samples to it** (`main.d:293` pauses only for `paused` and rebuilds). Rust won't allow that. Marks can't change while the popup is open, so copy the excluded paths before starting the thread, and give it only that copy.
- Each deleted subvolume leaves a file descriptor open (`deletion.d:185`), and an export of a relative path (`btdu ./mnt`) fails an assertion (`:124`).
- `state.stopping` and `state.status` cross threads without consistent locking. Use an atomic and channels, including for the subvolume confirmation.
- **`std::fs::remove_dir_all` can't replace it**: that would ignore exclusions, and would empty nested subvolumes (inode 2 or 256) without asking. `std::fs::read_dir` can't open a directory relative to a file descriptor, so use `rustix` or `nix`, and add `O_NOFOLLOW`, which ae leaves out.

## Terminal UI (`ui/curses.d`, `ui/browser.d`)

- **`ncurses` and `pancurses` have RustSec advisories without a patched version** (RUSTSEC-2019-0006, RUSTSEC-2019-0005). A grid of cells, such as ratatui's `Buffer`, is a better base.
- **ratatui's widgets can't replace `Wand`.** It wraps words by reading them back from the screen (`curses.d:232`), measures by drawing off screen (`:548`), uses negative coordinates, and draws again if the scroll position was wrong (`browser.d:1343`). Port `Wand` itself onto the grid, and pass `&mut Wand` into each closure instead of capturing it.
- Drawing closures run more than once, and `writeOffset` depends on that: its static `maxWidth` grows in the measuring pass (`browser.d:1259`).
- **Drawing changes the tree**: `update()` finishes deletions, and compare mode adds placeholder nodes (`browser.d:481`, and `impexp.d:466` during an export). The port doesn't add those: see [Data model for the Rust port.md](Data%20model%20for%20the%20Rust%20port.md).
- **Replace control characters yourself**, as `curses.d:953` does; otherwise a file name can send escape sequences to the terminal. In `unicode-width` 0.2.3, ESC has width `None` as a `char` but 1 as a `str` (ran).
- **ncurses also handles** Ctrl+C, SIGTERM, Ctrl+Z and resizes. In crossterm's raw mode, Ctrl+C and Ctrl+Z are ordinary keys.
- `pathabbrev.d` picks what to shorten from the edit path of Phobos's `levenshteinDistanceAndPath`, so ties between equally short paths affect the display. It also counts code points, not columns, so wide characters overflow.
- The UI reads from `/dev/tty` when stdin is redirected (`curses.d:59`), and draws on stderr or `/dev/tty` when stdout is (`curses.d:67`); `-o -` needs this.
- `endwin` runs in a destructor. `panic = "abort"` and `process::exit` skip destructors, which leaves the terminal broken.

## btrfs ioctls

- **`btrfs-uapi` 0.13.0 covers these ioctls, but only its raw bindings are safe to use here** (from reading it). `ino_paths` silently skips paths that aren't UTF-8, and its buffer is 4 KiB instead of 64 KiB, so files with many hard links lose paths. `subvolid_resolve` fails for names that aren't UTF-8. After `tree_search_v2` has grown its buffer, the next batch uses a pointer to the old one. Its errors don't say which ioctl failed.
- **A full buffer isn't an error**: the kernel counts the results that didn't fit in `elem_missed`. The D program ignores that; check it.
- **Error names are data.** "logical ino" with `ENOENT` becomes `<UNUSED>`, and "logical ino", "ino paths" and "open" are node names in the tree, in exports and in the UI's explanations. Carry the operation, an optional errno and an optional path in the error type: "Unresolvable root" has no errno, and a failed "open" also gets a node for its path.
- **Alignment**: tree search results are unaligned (use `read_unaligned` or `zerocopy`), and a `[u8; 65536]` isn't aligned enough for `btrfs_data_container`.
- **Tree search treats (objectid, type, offset) as one long key.** Filter the results by each field, and continue from the last key plus one, with carry. Reset `nr_items` before each call, because the kernel overwrites it (the D library doesn't reset it).
- **`BLKGETSIZE64` encodes `size_t`, not `u64`.** `nix::ioctl_read!` with `u64` makes the wrong number on 32-bit, and CI builds armv6l. The kernel still writes a `u64`, so make the number from `usize` but pass a pointer to a `u64`.

## File formats

- **serde_json's recursion limit rejects trees deeper than 63 directories** (ran, on nodes without sample data, which nests a few levels more). Use `disable_recursion_limit` and a big enough stack; Rust's spawned threads get only 2 MiB.
- **btdu's JSON isn't always valid JSON.** Bytes that aren't UTF-8 are written as they are (ran). serde_json rejects them in a `String` field but reads them with `serde_bytes` (ran); writing them needs your own string writer.
- The root's `name` is `null`, not `""` (ran). `<`, `>` and `&` are written as `\u003c` and so on.
- `distributedSamples` has only 7 significant digits, because the format is `%17e` (probably meant `%.17e`), so a JSON round trip loses precision.
- **An empty `Offset` has all three fields at `u64::MAX`.** `logical` alone isn't enough: unallocated space also has `logical == u64::MAX`.
- **`.btdu` deltas and -1 indices need wrapping arithmetic** (`binexp.d:533`). The string table must be sorted by bytes, because the writer searches it with a binary search.
- An import doesn't add its groups to `sharingGroups` (ran); only eviction does, for the groups that it edits. So a group that became equal to an untouched imported group isn't merged into it.

## When comparing the port with the D program

- **Don't compare exports byte for byte.** `seenAs` comes out in another order on each run, and children can follow memory addresses instead of creation order, because `identityLess` sorts pointers (both ran). In JSON, sort children by name and treat `seenAs` as a map. In `.btdu` files, also sort the paths of each group by their contents, and compare the representative path instead of its index.
- **Test values for the random numbers**, printed by D and reproduced with `rand_mt` 6.1.0 plus the algorithm in the other note (ran). `--seed=0` gives worker seeds 2357136044, 2546248239, 3071714933, 3626093760. Worker 0 with a `totalSize` of 10^12 then samples 603952854181, 904490366072, 681835566754, 998487961044, 899807550487. With 2^63+1, which exercises the retry: 2948243904490366072, 7208752681835566754, 2053719866408104328.
- `sampleIndexToSector` with `f64` returns 8192, one past the end, for the last byte of a filesystem of 2^60+1 bytes (ran). Use `u128`.

## Things to leave out of the port

- `devices` in `StartMessage` and `state.d`: the main process never reads it, and it points into a receive buffer that gets overwritten.
- The `memoize` around `abbreviatePath`, which never forgets an entry. A cache per frame is enough.
- `initLocale` and its test characters, if widths come from `unicode-width` instead of libc.
