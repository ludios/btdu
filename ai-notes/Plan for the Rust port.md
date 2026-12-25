# Plan for the Rust port

Written 2026-12-25 for Claude Opus 5.6, which will do the port. Read this first, then:

- [Data model for the Rust port.md](Data%20model%20for%20the%20Rust%20port.md): the types and the rules for the tree, the groups and `--compare`. Settled.
- [Tricky areas for a Rust port.md](Tricky%20areas%20for%20a%20Rust%20port.md): traps, and bugs in the D code. Read the section for a step before you start the step.
- [Porting D to Rust.md](Porting%20D%20to%20Rust.md): how to compare the two programs, D behavior that is easy to change by accident, and what other ports teach.

**(ran)** marks what was tried, not only read.

## What the user decided

On 2026-12-25:

- **The Rust program doesn't import JSON.** It still exports JSON, and imports `.btdu`. So `aggregateOnly` and everything that depends on it goes, and `--compare` takes only `.btdu` files too.
- **`root@aclank` is available for testing.** See the rules below.
- **The D code can be deleted**, during the port or at the end. Step 9 does it, because until then it is easier to read the D code beside the Rust. The fork then stops following upstream.
- The build options in `Cargo.toml` (edition, lints and profiles) are those of `~/code/system/exastash`.
- All other features stay, because the user didn't name any other to drop.

## Testing on aclank

It is a machine that the user and other sessions work on, with the same kernel as xclank. Its root filesystem is btrfs on one device: 1.9 TB, 650 GB used, top-level subvolume mounted at `/`, `/nix/store` mounted read-only on top. So sampling `/` is a realistic test.

- As root, write only below one new directory in `/tmp`, and remove it afterwards.
- Only ever sample `/`. Test deletion, `--auto-mount`, and anything that writes, on filesystems that you make in image files in that directory, mounted below it. Detach the loop devices afterwards.
- Never press `d` or `D` in a btdu that shows `/`. Give such a run a mount namespace with a read-only `/`: `unshare -m sh -c 'mount -o remount,bind,ro / && btdu …'`. Check first that creating a file there fails.
- Exports of `/` have private file names. Leave them on aclank, and don't copy names into the repository, commit messages or prompts for other models.

## Finished means

- All of `ci/tests/test_script.py` passes with the Rust program.
- The comparisons below don't find any difference that isn't listed under "Accepted differences".
- Every line of the D code that a comparison never ran is listed, with the test that covers it instead, or the reason why it doesn't need one.
- On the largest available export, the Rust program doesn't use more memory or time than the D program. In the VM, it takes at least as many samples per second.
- The comparison on aclank's root filesystem (step 8) is done.

## Way of working

**One session writes the whole port, in the order of the steps, beside the D code on `prime`.** The package stays the D program until step 9. The D source is 388,000 characters, which fits into Opus's context at once, and writing the code is the fast part. Several translators at once would save little, and each would have to guess what the others do with the shared types. Use other agents only as reviewers.

Rejected:

- **Mixing D and Rust in one program** and replacing it piece by piece. Almost everything works on one tree of pointers owned by the garbage collector, so each border would need code that is thrown away later. It would also force D's data model on the Rust code. The usual reason for mixing is to have a program that can be tested at every stage, but here exports and screens can be compared from step 5 on.
- **Translating file by file.** `paths.d` and `state.d` get another data model, so their Rust version doesn't have the same functions.
- **Writing it anew from the documentation.** Much of the behavior is written down only in the code.

What goes wrong when Opus ports code, and what prevents it:

- **It leaves things out without noticing.** So D's own coverage tells which D lines the comparisons reach, and a reviewer looks for D code that has no counterpart.
- **It trusts tests that it wrote from its own understanding.** So expected values come from running the D program, never from reading it.
- **It forgets details when its context is summarized.** So read the D code of a step again, in full, right before you write that step. Write down in these notes what later steps need, and keep the table of steps up to date.
- **It improves things on the way.** So copy the behavior first. If copying a bug would take more code than doing it right, do it right and add it to "Accepted differences". Otherwise fix it in step 10.

For each step:

1. Read the D code and the notes for the step. List its observable behavior: errors, order, ties, empty input, names that aren't UTF-8.
2. Port the D unit tests, then the code. Follow the prompt at the end of [Porting D to Rust.md](Porting%20D%20to%20Rust.md).
3. Run the comparisons. Then insert 5 likely mistakes, one at a time, and check that the comparisons find each.
4. Run `cargo test` on x86-64, and on 32 bits: on `i686-unknown-linux-musl`, which runs natively here, and with `qemu-arm -cpu arm1176` on armv6l **(ran, with a small program)**. Run `cargo clippy`.
5. Commit in small pieces, and update the table of steps.
6. Run `review-commits` once for all commits of the step. Go on with the next step while the reviews run.

If a decision is missing, choose what the D program does, and add the question to the end of this file. Don't stop for it.

## Accepted differences

- There is no import of JSON. A file that isn't a `.btdu` file gives an error that says so.
- The differences that the data model note lists: rows for items that only the baseline has, and exports without unused names.
- The order of `seenAs`, and of the paths in a group. If two different paths print the same, `seenAs` has the sum of their counts.
- The last digit of a size that is exactly halfway between two printed values, and the sector (`sampleIndexToSector`) of a few extreme positions, both caused by 80-bit `real`. The positions themselves must be the same.
- The order of rows with equal sizes in the text output, where D's sort is unstable. Break ties by name.
- With `--compare`, the text output draws `└──` before the last row of a directory. D counts items that only the baseline has, but doesn't print them.
- The warning about physical space compares the two files. D warns whenever the baseline has physical samples.
- The wording of errors about files. A damaged `.btdu` file, or one with a name that no file can have, is always an error, and never uses much memory; D can crash, or allocate as much as a wrong number says.
- An export to a file in the `human` format makes an empty file if there are no samples, as `du` does in both programs.
- `.btdu` exports keep the ids of subvolumes that contain one with a lower id. D writes -1 for them.
- The layout of `--help` and of the man page, and the wording of errors about wrong options. The options themselves and their descriptions stay. All of them are checked before anything else happens: D notices a wrong `--min-resolution` only when it knows the size of the filesystem, and an unknown extension after `--export` only at the end.
- Sizes and durations in options are plain decimal numbers (D also takes hexadecimal ones, `inf`, exponents, and negative parts of a duration). A size is rounded to whole bytes, and an error if it is 2^64 or more. A duration is rounded to nanoseconds, where D rounds each part down to 100 ns.
- Switches don't take a value (D accepts `--headless=false`).
- Patterns after `--prefer` and `--ignore`, where doing it right takes less code: `*.log` matches `x.log.log`, `**` at the start of a pattern works (in D, such a rule never matches), and a set with an unknown or unclosed class, such as `[[:foo:]]`, ends at its first `]`.
- Bugs that can't happen with the new data model:
	- A file that btdu also saw as a directory counts the samples of both. The D program's release build ignores what is in the directory.
	- The number of groups with one sample stays right when a deletion makes groups equal.
	- A deletion takes the deleted paths out of the tree under every profile, not only under the selected one.
- Deletion is stricter: see step 8. What the user notices:
	- What can't be deleted safely is refused when the user presses `d` or `D`, with "Cannot delete: …", instead of after the question. The question shows directories with a slash at the end.
	- Marked items aren't deleted if they are an exception under any profile, and not only under the selected one.
	- If a subvolume contains other subvolumes, the error says that they must be deleted first.
	- A snapshot has an empty directory where the original has a nested subvolume. It is removed like any other directory. D asks about it as if it were a subvolume, and then fails.
	- After an error, the sizes are right, because what is gone is always taken out. So the message doesn't warn that they may be inaccurate.
	- "This will free ~…" is left out while btdu doesn't have samples to compute it from.
	- Shift+Y only counts if the whole question is on the screen. In a window that is too small for it, "Window too small" is shown instead. The question lists as many files as fit.
	- An item that only the baseline has can't be deleted.
	- A file that something else deletes in the meantime counts as deleted, and doesn't stop the deletion.
	- `--exit-on-limit` waits until the deletion has ended.

The interface differs in more details. `port/reference.patch` makes the D program do these the Rust way, so that the comparisons in `port/` don't need exceptions:

- The selection stays while the help or the details are shown.
- The full path of the root doesn't end with a slash.
- With `--compare`: an item with children in either file is a directory (the `/` before it, the order with directories first, and the hint about `[i]`). Items that only the baseline has can't be marked, show "(no samples)" as their new size, and aren't in the `json` and `du` exports. The distributed metric can be chosen. The lookup of items in the baseline is right after a rebuild. Changes of sizes are rounded to whole bytes, so that a rounding error doesn't show as many percent.
- `*` forgets the samples of marked files only if a mark changed, and computing the tree again forgets them too (D adds them twice).
- Paths that aren't UTF-8 are shown in "Shares data with", and the character after a wrong byte isn't lost.
- The rules that P and I make escape the characters that patterns use, and work for names that aren't UTF-8, and for the root. The letter of a rule is only shown for paths of files.
- The width of the list of offsets, and the summary of the marks, don't depend on what was shown before.
- An error's number and message are shown for all known names, instead of only those that happened since btdu started.
- `-%` instead of `-nan%`, `inf%` and so on.
- Items that sort as equal keep their order.
- "Export failed." is printed on the normal screen too, and a cancelled prompt ends its line.
- Sizes and bars are computed with 64 instead of 80 bits. (Durations aren't in the patch: of 166,000 screens, one had 715.1ms instead of 715.2ms.)

Not in the patch:

- The time that sampling took is printed with less precision, and an error of a sampling process has other words.
- On the disk map, a cell with data where btdu only found groups that it already knew has the lightest shade. D draws the darkest one, because its subtraction wraps around. And data that only deleted subvolumes use is `O` there, which D shows as `E`.
- If several filesystems are mounted at the same place, the messages are about the last one, which hides the others.
- With `--compare`, the baseline is loaded before sampling starts, and the warnings (another filesystem, another kind of space) come for live sampling too.
- By default, there are as many workers as CPUs that btdu may use, and not as the computer has.
- D's workers get a signal after a deletion, and number their samples so that btdu can drop those from before it. In Rust, they get a byte on standard input, and answer it. (Replacing them by new ones was wrong: those choose places from the chunks that are left, so samples from before and after a deletion stood for different sizes.)
- A control character at the start or the end of a typed file name is left out.
- Ctrl+C while btdu asks for the name of a file cancels the export, and doesn't end btdu.
- The name of a file is complete when the user presses Enter. In D, what was typed before the question, or before Ctrl+D, already counts.
- Workers stay paused after Ctrl+Z and `fg`. `--wait-for-subprocesses` waits after an error too. A failed `--auto-mount` leaves the empty directory in `/tmp`, as a successful one does.
- D ends with "ncurses call failed" if a popup is larger than the terminal.

Two reviewers read all of the D code and looked for what the Rust program does differently. Besides mistakes, which are fixed, they found these:

- Resizing the window doesn't count as a key, so it doesn't cancel a question.
- All keys that arrive together count. In D, those after a key that opens a directory do nothing.
- Arrow keys do the same with Ctrl, Shift or Alt. D ignores those.
- Messages also disappear on their own while nothing else changes.
- P and I don't lock the interface if there are no samples.
- Escape works after 50 ms instead of 1 s. `ESCDELAY`, `TERM`, `LINES` and `COLUMNS` are ignored, Ctrl+S and Ctrl+\ don't do anything, and Enter on the numeric keypad works.
- What `--du` and `--export` print after the interface stays visible.
- btdu says "Fatal error: interrupted" if a signal or Ctrl+C ends the interface.
- `--help` is written to standard output. If nobody reads the output to the end, as with `| head`, that isn't an error.
- Long options need their hyphens (D takes `--maxsamples` too), and an empty path is an error.
- `--auto-mount` makes its directory in `$TMPDIR` or `/tmp`. D also looks at `TEMP` and other places.
- If btdu runs out of memory, it doesn't restore the terminal. Only a limit for the process or strict overcommit can cause that.
- Workers are started from `/proc/self/exe`, so replacing or deleting the program while it runs doesn't matter.

Add to this list before you accept another difference.

## Steps

| # | Step | D code | Status |
|---|---|---|---|
| 1 | Tools for comparing | | done |
| 2 | Crate, options, packages | `main.d` (options) | done |
| 3 | Pure functions | `common.d`, `ui/pathabbrev.d`, parts of `paths.d`, `sample.d`, `runstate.d` | done |
| 4 | Tree and groups | `alloc.d`, `paths.d`, `state.d` | done |
| 5 | Files and text output | `binexp.d`, `impexp.d` | done |
| 6 | Interface, on imports | `ui/curses.d`, `ui/browser.d` | done |
| 7 | Sampling | `proto.d`, `sample.d`, `subproc.d`, `runstate.d`, `mount.d`, `main.d` | done |
| 8 | Deletion | `ui/deletion.d` | done |
| 9 | Switch to Rust | | done |
| 10 | Fix the copied bugs | | |

### 1. Tools for comparing

In `port/`, which step 9 deleted; f1ffa745598c still has it. Each script says at the top how to use it.

- **The D program** is the reference: commit 195a9c92f1ea with `port/reference.patch`, which has the accepted differences. Make it with `git clone --shared . DIR && cd DIR && git checkout 195a9c92f1ea && git apply …/port/reference.patch && nix build`. If a later commit changes the D code, update the commit here and port the change (debd5d2cc3bc didn't need that, because it only changes builds with `debug(check)`). Compare with this release build, because a build with `dub` prints stack traces with addresses on errors.
- `gen.py` writes a random `.btdu` file, and `btdufile.py` reads and writes the format independently of both programs.
- `compare.py` runs both programs with 16 headless commands on each file. The order of children, of `seenAs`, and of the paths in a group doesn't count.
- `screens.py` runs both programs in tmux and compares text, colors and cursor after every key: written sequences, then random keys.
- `coverage.sh` shows which lines of the D code those two reach. The rest is mostly deletion and live sampling: 512 of 697 lines of `browser.d` ran, 391 of 530 of `paths.d`, 188 of 303 of `state.d`, 306 of 316 of `binexp.d`. For the sampling workers, change `sample.d` in the coverage build so that a worker returns normally after some samples, because a signal ends them, and a killed process doesn't write its counts.

### 2. Crate, options, packages

`Cargo.toml` in the top directory and the code in `src/`. All options of `main.d`, also the hidden ones (the package uses `--man`, and the VM test `--wait-for-subprocesses`), with the same conflicts between them. In `flake.nix`: `btdu-rs` as another package, `cargo test` and `clippy` as checks, the VM test for either program, and the three static builds.

Make the static builds with prebuilt targets from [fenix](https://github.com/nix-community/fenix) and `RUSTFLAGS="-C linker=rust-lld -C link-self-contained=yes -C target-feature=+crt-static"`: a prototype with all the crates below took 7 s for each of x86-64, aarch64, armv6l and i686, didn't need a C compiler for the target, and ran, under `qemu-arm -cpu arm1176` too **(ran)**. nixpkgs' own `pkgsStatic` would first have to build toolchains for the two ARM targets, which its binary cache doesn't have. The normal package uses the `rustc` from nixpkgs (1.89 in `flake.lock`).

### 3. Pure functions

Sizes and durations (parse and print), glob rules, the order and the printed form of paths, shortening of paths, random numbers and sample positions. Compare on at least 100,000 generated inputs for each: `port/probe.py` gives them to a small D program that imports btdu's modules (`port/probe.d`), and to the Rust test in `src/probe.rs`, which has the accepted differences. Step 9 deletes these too.

### 4. Tree and groups

`Arena`, names, `SubPath`, `GlobalPath`, nodes, groups, marks, and the operations: add samples, rebuild, evict, restart.

Test with random runs against brute force, as the unit test "Random deletions give the same tree as computing it from the remaining paths" in `subproc.d` does, but check represented, shared, exclusive and distributed samples, offsets, durations and marks, with and without `--expert`. The test is in `src/dataset/tests.rs`; the environment variables `FIRST` and `RUNS` choose the seeds, and 300,000 of them passed.

### 5. Files and text output

Read and write `.btdu`, write JSON, `--du`, the text output, and `--compare` without the interface. After this step `btdu --headless --import` is complete. Also let each program read what the other one wrote.

An export of `/` on aclank (1.44 million samples, 13.6 MB), D and Rust, with the same output:

| Output | D | Rust |
|---|---|---|
| text | 29.6 s, 129 MiB | 0.27 s, 92 MiB |
| text, `--expert` | 33.6 s, 160 MiB | 0.45 s, 122 MiB |
| `--du` | 30.3 s, 129 MiB | 0.37 s, 92 MiB |
| JSON | 43.1 s, 125 MiB | 1.00 s, 96 MiB |
| JSON, `--expert` | 52.0 s, 160 MiB | 1.59 s, 119 MiB |
| `.btdu` | 47.6 s, 168 MiB | 0.75 s, 133 MiB |
| `--compare --expert` | 96.3 s, 299 MiB | 0.96 s, 231 MiB |

D is slow because it looks at all items of a directory for each file that it adds. The Rust program has a hash index.

### 6. Interface, on imports

`Wand` on a grid of cells first, then the browser. The screens must match those of the D program, except for the accepted differences. Rules (P and I), marks, sorting, comparing, and every popup work on imports; starting to sample and deleting come in the next steps. Done when the written key sequences and 10,000 random keys match, and all of `browser.d` that doesn't need a live filesystem was reached.

What the comparisons don't reach in `browser.d` is deletion, `R`, and what only live sampling shows; keys during a rebuild, "No item selected" and "Nothing selected to copy" (unit tests in `src/browser/tests.rs`); and copying with `wl-copy`, Ctrl+Z, Ctrl+C, a lost terminal, and standard input or output that isn't the terminal (tried by hand).

For step 7: restore the terminal on SIGTERM and SIGINT, and end with status 1, as D does.

### 7. Sampling

The ioctls, the worker processes, `--auto-mount`, the limits, seeds, restarting, and the main loop. Keep worker processes. Compare in the VM: on a filesystem that nothing writes to, `-j1 --seed=S --max-samples=N` must give the same export in both programs, except the durations. Then run the VM test with the Rust program, without `test_deletion_from_import`. Before that, change the tests that import JSON to import `.btdu`, which the D program must pass too.

`port/vm.nix` runs `port/vm_compare.py`, which does this on each filesystem that the VM test leaves mounted at the end of a test, and also on mixed block groups, RAID0, RAID1, RAID5, RAID10, DUP, a device with slack, and after deleting a file and a subvolume that are still open: 3,000 samples in each of four modes, and the screens after some keys. `port/samples.py` compares two exports without the durations. Seven likely mistakes in the worker were found by a unit test or by comparing samples of `/` on aclank.

Samples per second, D and Rust:

| Where | D | Rust |
|---|---|---|
| `/` on aclank, 1 worker | 17,000 | 19,000 |
| `/` on aclank, 8 workers | 49,000 | 78,000 |
| VM, 7 groups, 2 workers | 79,000 | 90,000 |

In the VM, the main process of D needed 4.2 MiB, and that of Rust 2.8 MiB.

### 8. Deletion

Don't copy D's way of finding the files, because it can delete files that the user didn't mean (the tricky areas note lists how). Instead:

1. Refuse to import a name that is empty, `.` or `..`, or that contains `/`.
2. Turn the selected or marked items into paths relative to the root of the filesystem, each once, with the exclusions from all profiles. The thread gets only this list, and can't access the tree. An exclusion inside a subvolume prevents deleting that subvolume.
3. Before asking the user, look at the items on disk, and say in the question which ones are directories. An export doesn't tell whether a name was a file or a directory without sampled children.
4. Open the root once. Check that it is the top-level subvolume, and that its UUID is the expected one; an import without a UUID can't delete. Use only this descriptor from then on.
5. Look up the directory that contains an item with `openat2` and `RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS` and `RESOLVE_NO_XDEV`. This enters nested subvolumes, and refuses symlinks, `..` above the root, and mounts **(ran)**. Then remove the item by its name in that directory with `unlinkat`, which removes a symlink itself instead of what it points to. `openat2` needs Linux 5.6; on an older kernel, refuse to delete.
6. Stop if an item was a file in step 3 and is a directory now. Ask again for each subvolume, as D does.
7. Return the paths that were deleted, also after an error, and evict exactly those, under every profile.

Test most of this without root and without the VM: `/tmp` on this machine is btrfs (check with `stat -f`), where any user can create a subvolume, and can remove it with `rmdir` once it is empty **(ran)**. Test in the VM what needs root: deleting nested subvolumes, exclusions inside them, mounts below the root, and errors partway. Then the whole VM test must pass.

At the end, sample `/` on aclank with both programs and the same seeds, and compare memory, speed, and how far the sizes are apart. Files that change in between cause differences that aren't mistakes.

The result, while other programs kept the computer busy:

- One worker, 300,000 samples, `--expert`: 60,182 groups in the Rust program, of which 25 aren't in the D program's export, because files changed in the meantime. D needed 17 s and 81 MiB, Rust 16 s and 63 MiB.
- 8 workers, 20 s: D took 669,000 samples, Rust 1,689,000; with `--physical`, 1,702,000 and 2,921,000. Of 14,430 items with at least 50 samples, the sizes differed by 0.45 standard errors in the median, by 1.3 or less for 95%, and by 0.1% of the filesystem at most.

Then the comparison in the VM went through all of the integration tests: 58 filesystems, without a difference.

In the VM, `test_deletion_while_sampling` covers what needs root. The unit tests in `src/deletion/tests.rs` delete real files, and subvolumes if `/tmp` is on btrfs.

### 9. Switch to Rust

Make the Rust program the default package, and use it in the NixOS module and in CI. Once the comparisons pass, record the Rust program's output and screens for a small part of the test data, and keep them as tests, so that the tests don't need the D program. Delete `source/`, the dub files, `ci/patches/`, `port/`, and about 260 lines of static builds in `flake.nix`. Update README.md, ARCHITECTURE.md and AGENTS.md, and merge what is still true in these notes into ARCHITECTURE.md.

Keep the name `btdu`, the version, and the GPL 2 (only), because the port is a derived work. Don't push, tag or publish.

### 10. Fix the copied bugs

All that the tricky areas note lists and that still exist, one commit each, with a test. Also these, which the port of the interface found:

- A word that exactly fills a line and is followed by a space is hyphenated.
- The path in the title of the list is cut by bytes instead of columns.
- Paths start with `//` if the filesystem is mounted at `/`, also in the `du` export.
- Newlines in messages show as `?`.
- `abbreviate` counts characters instead of columns, so with wide characters the last word of a shortened path disappears.
- Enter in the list of marks goes to the directory of the item, but doesn't select the item.
- The text output leaves out items that only the baseline has.
- After an import with marks, the exclusive size of the marked files is 0. More generally, it counts only samples taken since a mark changed, because computing it from all groups was too slow in D. In Rust, compute it from all groups instead, if that is fast enough for each key.

- Wide characters that don't fit at the end of a line are lost or drawn outside of the window.
- "[and about 0 more items]", when there is nothing more.
- "Latest offsets" shows a place without a logical address as `<UNALLOCATED>`.
- Space in the list of marks jumps to the top if the item had an exception below it.
- The explanation of the error ENOTTY lacks a closing parenthesis, and "The contents of METADATA chunks is opaque" should have "are".
- With `--compare`, percentages are computed from rounded differences.
- If more files use an extent than fit into the 64 KiB buffer, the rest is ignored. `LOGICAL_INO_V2` takes a larger buffer.

From the review of the sampling code:

- With `--physical`, a position in a RAID0, RAID10, RAID5 or RAID6 chunk is assigned to the wrong stripe: the devices of a RAID0 chunk both get its even stripes, and never its odd ones.
- The kernel returns at most 4 KiB of paths of one file, and the rest of its hard links is ignored. The header of the result says how many were left out.
- An item of a tree that is larger than 3,992 bytes, such as a chunk with 123 stripes, ends btdu. `TREE_SEARCH_V2` takes a larger buffer.
- Each worker reads the chunks itself. If btrfs adds one in between, the workers divide different spaces, and only the size that the last one reports counts.
- `p`, Ctrl+L and Ctrl+Z don't close questions, which say that any other key cancels.
- R throws the samples away before it is known that sampling can start again.
- `--max-samples=0` exports 0 as the size of the filesystem.
- Opening a FIFO instead of a directory waits forever. So does copying a path if `wl-copy` hangs, or exporting to a FIFO or to a network filesystem that hangs. During that, neither Ctrl+C nor SIGTERM ends btdu (D ends).
- The messages about a wrong path to sample: which mount hides which is guessed from the paths (`statx` has the id of the mount); a path with a space isn't found in `/etc/fstab`; a proposed command replaces bytes that aren't UTF-8; without `/proc`, the message says that the top-level subvolume is mounted at "".
- `--auto-mount` mounts the filesystem so that it can be written to, at a path in `/tmp` that others can know, and exports have that path.
- Paused workers stay if btdu is killed with SIGKILL.
- A question about a subvolume can stay open for hours. If another subvolume has the same path by then, that one is deleted.
- "This will free ~…" for the selected item leaves out what the same files have under another profile, and "Deleted N items." also counts directories that stay because of an exception.
- If something else is mounted over a subvolume, the worker looks up inode numbers of the one in the other, and gets paths of other files. It should check the ID of the subvolume that it opened.
- After a deletion, an import can have two groups with the same paths, and the offsets of a directory can be missing.
- Names that differ only in control characters or in bytes that aren't UTF-8 look the same, also in the question before a deletion.
- U+17D8 is 3 columns wide in `unicode-width` and 1 in glibc, so remains of older screens can stay on its line.
- Some explanations are wrong for special cases: `<METADATA>` can have children in mixed block groups, the extent of an `<UNREACHABLE>` sample is partly in use, and the child of `<UNREACHABLE>` can be an error.

Then consider threads instead of worker processes: without a garbage collector, the main reason for processes is gone.

## Crates

| Crate | Use |
|---|---|
| `clap`, `clap_mangen` | options, man page |
| `nix` | the terminal, ioctls (own definitions), `openat2`, mount, `unshare`, signals, `poll` |
| `unicode-width` | columns of a character |
| `hashbrown` | hash set of group ids (`HashTable`) |
| `rand_mt` | the same random numbers as D |

Writing JSON takes our own string writer, because names aren't always UTF-8.

The plan was to use `ratatui-core` and `ratatui-crossterm`. `src/terminal.rs` replaces them with fewer lines than it would take to work around these: ratatui finds changed cells by the width of a whole string, which is wrong for some names; and crossterm, when it reads from `/dev/tty`, either ignores a timeout of 0 or misses keys that arrive together.

These and everything they depend on have licenses that fit the GPL 2, and accept Rust 1.88 **(ran)**. Don't ship a crate that is only under Apache 2.0, such as `insta`.

## Questions that came up during the port

None yet.
