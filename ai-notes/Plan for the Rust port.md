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
- The order of `seenAs`, and of the paths in a group.
- The last digit of a size that is exactly halfway between two printed values, and the sector (`sampleIndexToSector`) of a few extreme positions, both caused by 80-bit `real`. The positions themselves must be the same.
- The order of rows with equal sizes in the text output, where D's sort is unstable. Break ties by name.
- With `--compare`, the text output draws `└──` before the last row of a directory. D counts items that only the baseline has, but doesn't print them.
- The warning about physical space compares the two files. D warns whenever the baseline has physical samples.
- The wording of errors about files. A damaged `.btdu` file, or one with a name that no file can have, is always an error, and never uses much memory; D can crash, or allocate as much as a wrong number says.
- An export to a file in the `human` or `du` format makes an empty file if there are no samples.
- `.btdu` exports keep the ids of subvolumes that contain one with a lower id. D writes -1 for them.
- The layout of `--help` and of the man page, and the wording of errors about wrong options. The options themselves and their descriptions stay. All of them are checked before anything else happens: D notices a wrong `--min-resolution` only when it knows the size of the filesystem, and an unknown extension after `--export` only at the end.
- Sizes and durations in options are plain decimal numbers (D also takes hexadecimal ones, `inf`, exponents, and negative parts of a duration). A size is rounded to whole bytes, and an error if it is 2^64 or more. A duration is rounded to nanoseconds, where D rounds each part down to 100 ns.
- Switches don't take a value (D accepts `--headless=false`).
- Patterns after `--prefer` and `--ignore`, where doing it right takes less code: `*.log` matches `x.log.log`, `**` at the start of a pattern works (in D, such a rule never matches), and a set with an unknown or unclosed class, such as `[[:foo:]]`, ends at its first `]`.
- Bugs that can't happen with the new data model:
	- A file that btdu also saw as a directory counts the samples of both. The D program's release build ignores what is in the directory.
	- The number of groups with one sample stays right when a deletion makes groups equal.
	- A deletion takes the deleted paths out of the tree under every profile, not only under the selected one.
- Deletion is stricter: see step 8.

Add to this list before you accept another difference.

## Steps

| # | Step | D code | Status |
|---|---|---|---|
| 1 | Tools for comparing | | done |
| 2 | Crate, options, packages | `main.d` (options) | done, except the VM test, which needs step 7 |
| 3 | Pure functions | `common.d`, `ui/pathabbrev.d`, parts of `paths.d`, `sample.d`, `runstate.d` | done |
| 4 | Tree and groups | `alloc.d`, `paths.d`, `state.d` | done |
| 5 | Files and text output | `binexp.d`, `impexp.d` | done, except the large export |
| 6 | Interface, on imports | `ui/curses.d`, `ui/browser.d` | |
| 7 | Sampling | `proto.d`, `sample.d`, `subproc.d`, `runstate.d`, `mount.d`, `main.d` | |
| 8 | Deletion | `ui/deletion.d` | |
| 9 | Switch to Rust | | |
| 10 | Fix the copied bugs | | |

### 1. Tools for comparing

In `port/`, which step 9 deletes. Each script says at the top how to use it.

- **The D program** is the reference, built with `nix build` from commit 195a9c92f1ea. If a later commit changes the D code, update the commit here and port the change. Compare with this release build, because a build with `dub` prints stack traces with addresses on errors.
- `gen.py` writes a random `.btdu` file, and `btdufile.py` reads and writes the format independently of both programs.
- `compare.py` runs both programs with 16 headless commands on each file. The order of children, of `seenAs`, and of the paths in a group doesn't count.
- `screens.py` runs both programs in tmux and compares text, colors and cursor after every key: 7 written sequences, then random keys. With D against D, 2,403 screens in 47 sessions were the same, in 14 seconds.
- `coverage.sh` shows which lines of the D code those two reach. The rest is mostly deletion and live sampling: 512 of 697 lines of `browser.d` ran, 391 of 530 of `paths.d`, 188 of 303 of `state.d`, 306 of 316 of `binexp.d`. For the sampling workers, change `sample.d` in the coverage build so that a worker returns normally after some samples, because a signal ends them, and a killed process doesn't write its counts.

Still to do, in step 5: a large export of `/` on aclank, to measure memory and speed.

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

### 6. Interface, on imports

`Wand` on a grid of cells first, then the browser. The screens must match those of the D program, except for the accepted differences. Rules (P and I), marks, sorting, comparing, and every popup work on imports; starting to sample and deleting come in the next steps. Done when the written key sequences and 10,000 random keys match, and all of `browser.d` that doesn't need a live filesystem was reached.

### 7. Sampling

The ioctls, the worker processes, `--auto-mount`, the limits, seeds, restarting, and the main loop. Keep worker processes. Compare in the VM: on a filesystem that nothing writes to, `-j1 --seed=S --max-samples=N` must give the same export in both programs, except the durations. Then run the VM test with the Rust program, without `test_deletion_from_import`. Before that, change the tests that import JSON to import `.btdu`, which the D program must pass too.

Measure samples per second and memory of both programs there.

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

### 9. Switch to Rust

Make the Rust program the default package, and use it in the NixOS module and in CI. Once the comparisons pass, record the Rust program's output and screens for a small part of the test data, and keep them as tests, so that the tests don't need the D program. Delete `source/`, the dub files, `ci/patches/`, `port/`, and about 260 lines of static builds in `flake.nix`. Update README.md, ARCHITECTURE.md and AGENTS.md, and merge what is still true in these notes into ARCHITECTURE.md.

Keep the name `btdu`, the version, and the GPL 2 (only), because the port is a derived work. Don't push, tag or publish.

### 10. Fix the copied bugs

All that the tricky areas note lists and that still exist, one commit each, with a test. Then consider threads instead of worker processes: without a garbage collector, the main reason for processes is gone.

## Crates

| Crate | Use |
|---|---|
| `clap`, `clap_mangen` | options, man page |
| `nix` | ioctls (own definitions), `openat2`, mount, `unshare`, signals, `poll` |
| `ratatui-core`, `ratatui-crossterm` | grid of cells, drawing only what changed, keys. Without ratatui's widgets |
| `unicode-width` | columns of a character |
| `hashbrown` | hash set of group ids (`HashTable`) |
| `rand_mt` | the same random numbers as D |

Writing JSON takes our own string writer, because names aren't always UTF-8.

These and everything they depend on have licenses that fit the GPL 2, and accept Rust 1.88 **(ran)**. Don't ship a crate that is only under Apache 2.0, such as `insta`.

## Questions that came up during the port

None yet.
