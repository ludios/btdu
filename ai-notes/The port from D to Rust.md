# The port from D to Rust

btdu was ported on 2026-12-25 by Claude Opus 5.6. `ARCHITECTURE.md` explains the design that came out of it. This note has what isn't there: what the user decided, how the program differs from the D program, which problems stay, and what the measurements were.

Commit f1ffa745598c is the last one with the D code (`source/`), and with the tools that compared both programs (`port/`; each script says at the top how to use it). Its `ai-notes/` also have the plan, the research about other ports from D, and the traps in the D code, with line numbers.

## What the user decided

- btdu doesn't import JSON any more, also not for `--compare`. It still exports it.
- The D code is deleted, and the fork doesn't follow upstream any more.
- The build options in `Cargo.toml` (edition, lints and profiles) are those of `~/code/system/exastash`.
- The baseline of `--compare` has a tree of its own, and items that only the baseline has are shown without adding anything to the main tree.
- All other features stay.
- The man page, the help screen and the `homepage` of the package point to this fork (github.com/ludios/btdu), also for reports of bugs.

Don't use a crate that is only under Apache 2.0: that doesn't fit the GPL 2, which btdu can't change, because the port is a derived work.

## Testing on aclank

`root@aclank` is available for testing. It is a machine that the user and other sessions work on. Its root filesystem is btrfs on one device: 1.9 TB, 650 GB used, top-level subvolume mounted at `/`, `/nix/store` mounted read-only on top. So sampling `/` is a realistic test.

- As root, write only below one new directory in `/tmp`, and remove it afterwards.
- Only ever sample `/`. Test deletion, `--auto-mount`, and anything that writes, on filesystems that you make in image files in that directory, mounted below it. Detach the loop devices afterwards.
- Never press `d` or `D` in a btdu that shows `/`. Give such a run a mount namespace with a read-only `/`: `unshare -m sh -c 'mount -o remount,bind,ro / && btdu …'`. Check first that creating a file there fails.
- Exports of `/` have private file names. Leave them on aclank, and don't copy names into the repository, commit messages or prompts for other models.

## Bugs that the D program has, and this one doesn't

Upstream could fix these too. Nobody has reported them (2026-12-25). Also, commits a4995eb394bf to debd5d2cc3bc fixed the D code in this repository before the port, mostly the sizes that btdu shows after a deletion, and upstream doesn't have those fixes.

Wrong results:

- With `--physical`, a position in a RAID0, RAID10, RAID5 or RAID6 chunk is assigned to the wrong stripe: the devices of a RAID0 chunk both get its even stripes, and never its odd ones.
- If something else is mounted over a subvolume, the files of the one are looked up in the other, which gives paths of other files.
- Of a file with more than 4 KiB of paths, some hard links are ignored.
- The text output of `--compare` leaves out what isn't there any more since the baseline.
- With `--expert`, the exclusive size of the marked items counts only samples taken since a mark changed, and counts them again when a rule changes. Here it comes from all samples.
- The number of groups with one sample, which the coverage estimate uses, is wrong after a deletion makes groups equal.
- `distributedSamples` and `distributedDuration` have 7 digits in the JSON export.
- `*.log` doesn't match `x.log.log` in `--prefer` and `--ignore`, and a rule that starts with `**` never matches.
- After two deletions while paused, all later samples of a worker are ignored.

Deleting:

- A path is looked up again from `/` when it is deleted, so a symbolic link or a filesystem that has replaced a directory in it is followed. The same is true for a subvolume that has replaced another one while btdu asks.
- Names in an import can be `..` or contain `/`.
- An exception from the marks under one profile (such as `<RAID1>`) isn't one under another profile.
- If a directory has replaced a file since the scan, it is deleted with everything in it.
- A deletion that fails or is stopped partway changes nothing in the tree, and one that succeeds only changes the selected node, not those of the same file under other profiles.
- "This will free ~…" leaves out what the same files have under other profiles.
- Each deleted subvolume leaves a file descriptor open.

Crashes and hangs:

- A damaged `.btdu` file can crash btdu, or make it allocate as much memory as a wrong number says.
- A name that isn't UTF-8 can end btdu in the "Shares data with" table. A chunk with 123 stripes ends the worker, and `m` ends btdu with `--expert --compare` when it reaches the distributed size.
- Shift+R in an import throws the samples away before it is known that sampling can start.
- If btdu is killed with SIGKILL while it is paused, the workers stay.
- A FIFO instead of a path to sample makes btdu wait forever.

Interface:

- P and I can't undo a rule for a name like `foo[1]`.
- Paths start with `//` if the filesystem is mounted at `/`.
- Lines and paths are measured in bytes or characters instead of columns, so wide characters are cut or drawn at the wrong place. Messages of several lines show `?` instead of the line ends.
- `p`, Ctrl+L and Ctrl+Z don't close a question, which says that any other key cancels.
- PageUp and PageDown skip two lines of a text, because the markers that there is more cover them.
- Enter in the list of marks doesn't select the item, and Space there jumps to the top.
- The help for a wrong path to sample guesses which mount it is in, doesn't find paths with spaces in `/etc/fstab`, and proposes wrong commands for names that aren't UTF-8.

## Other differences from the D program

Files and options:

- A file to import that isn't a `.btdu` file, is damaged, or has a name that no file can have, is an error.
- `.btdu` exports contain only names that the data uses. D's can contain names from the baseline, or from before a restart. They keep the ids of subvolumes that contain one with a lower id, where D writes -1.
- JSON and `du` exports don't contain items that only the baseline has.
- The order of `seenAs`, and of the paths in a group. If two different paths print the same, `seenAs` has the sum of their counts.
- The layout of `--help` and of the man page, and the wording of errors. All options are checked before anything else happens.
- Sizes and durations in options are plain decimal numbers (D also takes hexadecimal ones, `inf`, exponents, and negative parts of a duration). A size is rounded to whole bytes, a duration to nanoseconds.
- Switches don't take a value (`--headless=false`), long options need their hyphens, `--max-samples=0` and an empty path are errors.
- An export in the `human` format without samples makes an empty file.
- The text output shows `?` for control characters in names. D prints them, so that a name can change the title or the colors of the terminal.
- `--help` is written to standard output. If nobody reads the output to the end, as with `| head`, that isn't an error.

Sampling:

- The same seeds give the same positions. A few of them are in another sector of the disk map, because D computes the sector with 80-bit numbers. For the same reason, the last digit of a size exactly halfway between two printed values can differ.
- By default, there are as many workers as CPUs that btdu may use, and not as the computer has.
- With `--compare`, the baseline is loaded before sampling starts, and the warnings (another filesystem, another kind of space) come for live sampling too.
- D's workers get a signal after a deletion, and number their samples so that btdu can drop those from before it. Here, they get a byte on standard input, and answer it. Replacing them by new ones was wrong: those choose places from the chunks that are left, so samples from before and after a deletion stood for different sizes.
- Workers are started from `/proc/self/exe`, so replacing or deleting the program while it runs doesn't matter. They stay paused after Ctrl+Z and `fg`.
- `--auto-mount` makes its directory in `$TMPDIR` or `/tmp`. D also looks at `TEMP` and other places.

Deleting:

- What can't be deleted safely is refused when the user presses `d` or `D`, instead of after the question. The question shows directories with a slash at the end, and Shift+Y only counts if the whole question is on the screen.
- If a subvolume contains other subvolumes, the error says that they must be deleted first.
- A snapshot has an empty directory where the original has a nested subvolume. It is removed like any other directory. D asks about it as if it were a subvolume, and then fails.
- With `--expert`, if btdu doesn't have samples of what the deletion would free, the question says that instead of "This will free ~…".
- A file that something else deletes in the meantime counts as deleted, and doesn't stop the deletion.
- `--exit-on-limit` waits until the deletion has ended.
- Deleting from an import needs the UUID of the filesystem in it.

Interface:

- With `--compare`: an item with children in either file is a directory. Items that only the baseline has can't be marked or deleted, and show "(no samples)" as their new size. The distributed metric can be chosen. Changes of sizes are rounded to whole bytes, so that a rounding error doesn't show as many percent.
- A file that btdu also saw as a directory counts the samples of both.
- On the disk map, a cell with data where btdu only found groups that it already knew has the lightest shade. D draws the darkest one, because its subtraction wraps around. Data that only deleted subvolumes use is `O` there, which D shows as `E`.
- Resizing the window doesn't count as a key, so it doesn't cancel a question. All keys that arrive together count. Arrow keys do the same with Ctrl, Shift or Alt.
- Escape works after 50 ms instead of 1 s. `ESCDELAY`, `TERM`, `LINES` and `COLUMNS` are ignored, Ctrl+S and Ctrl+\ don't do anything, and Enter on the numeric keypad works.
- Ctrl+C while btdu asks for the name of a file cancels the export, and doesn't end btdu. The name is complete when the user presses Enter.
- Messages also disappear on their own while nothing else changes. What btdu prints after the interface stays visible.
- The selection stays while the help or the details are shown, and items that sort as equal keep their order.

## Problems that stay

- **More than 64 KiB of owners of one place:** the rest is ignored, as in D. That is thousands of files that share one extent, and those that are found are enough to show where the space is. The kernel would allow 16 MiB, but btdu looks up the paths of each owner, which would make such samples very slow.
- **Each worker reads the chunks itself.** If btrfs adds a chunk in between, the workers divide slightly different spaces. The window is some milliseconds at the start.
- **The space to sample stays the same after a deletion**, also if btrfs frees chunks. Samples there become `<UNUSED>` until the user restarts, or belong to the files that btrfs puts there next. Reading the chunks again would mix samples that stand for different sizes.
- **Samples that a worker takes during a deletion** can become errors, because the files go away under it.
- **After deleting from an import**, two groups can have the same paths, and "Latest offsets" of a directory can lack some. The sizes are right.
- **`wl-copy`, or an export to a FIFO or a network filesystem, can hang btdu.** Ctrl+\ ends btdu during an export, and `wl-copy` can be killed. A timeout would need another thread for something that hardly happens.
- **`--auto-mount` mounts the filesystem so that it can be written to**, at a path that others can know. Deleting needs the first, and only btdu's own mount namespace has the mount.
- **Shift+R in an import only keeps the samples if the check before the question fails.** If the filesystem goes away while btdu asks, or a worker can't start, btdu ends with an error. The import is still in its file.
- **The exclusive size of the marked items in the status bar** is that of the items as marked, so it leaves out what the same files have under other profiles. "This will free ~…" counts all profiles.
- **`--physical` doesn't know about raid-stripe-trees**, an experimental feature of btrfs that puts stripes at other places.
- **Names that differ only in control characters or in bytes that aren't UTF-8 look the same**, also in the question before a deletion.
- **U+17D8 is 3 columns wide in `unicode-width` and 1 in most terminals.**
- If btdu runs out of memory, it doesn't restore the terminal. Only a limit for the process or strict overcommit can cause that.

## Measurements

These are of commits up to f1ffa745598c. The later ones changed how samples are taken only a little, and a run on aclank with 8 workers was as fast as before.

An export of `/` on aclank (1.44 million samples, 13.6 MB), D and Rust, with the same output, apart from the order of items that sort as equal. D is slow because it looks at all items of a directory for each file that it adds. The Rust program has a hash index.

| Output | D | Rust |
|---|---|---|
| text | 29.6 s, 129 MiB | 0.27 s, 92 MiB |
| text, `--expert` | 33.6 s, 160 MiB | 0.45 s, 122 MiB |
| JSON, `--expert` | 52.0 s, 160 MiB | 1.59 s, 119 MiB |
| `.btdu` | 47.6 s, 168 MiB | 0.75 s, 133 MiB |
| `--compare --expert` | 96.3 s, 299 MiB | 0.96 s, 231 MiB |

Samples per second, D and Rust:

| Where | D | Rust |
|---|---|---|
| `/` on aclank, 1 worker | 17,000 | 19,000 |
| `/` on aclank, 8 workers | 49,000 | 78,000 |
| VM, 7 groups, 2 workers | 79,000 | 90,000 |

Both programs took the same samples on 58 filesystems in the VM. On `/` on aclank, of 14,430 items with at least 50 samples, the sizes differed by 0.45 standard errors in the median, and by 1.3 or less for 95%.

`src/dataset/tests.rs` compares random runs with brute force. The environment variables `FIRST` and `RUNS` choose the seeds, and 300,000 of them passed.

## Why not ratatui

The plan was to use `ratatui-core` and `ratatui-crossterm`. `src/terminal.rs` replaces them with fewer lines than it would take to work around these: ratatui finds changed cells by the width of a whole string, which is wrong for some names; and crossterm, when it reads from `/dev/tty`, either ignores a timeout of 0 or misses keys that arrive together.
