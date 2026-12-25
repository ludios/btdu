btdu - sampling disk usage profiler for btrfs
=============================================

<p align="center">
  <img src="screenshot.png">
</p>

Some [btrfs](https://btrfs.wiki.kernel.org/) features may make it difficult to estimate what disk space is being used for:

- **Subvolumes** allow cheap copy-on-write snapshots of entire filesystem trees, with unmodified data being shared among snapshots
- **File and extent cloning** allow creating cheap copies of files or parts thereof, with extents being stored only once
- **Compression** transparently allows further reducing disk usage

For these reasons, classic disk usage analyzers such as [ncdu](https://dev.yorhel.nl/ncdu) cannot provide an accurate depiction of actual disk usage. (btrfs compression in particular is challenging to classic analyzers, and [special tools](https://github.com/kilobyte/compsize) must be used to query compressed usage.)

**btdu** is a sampling disk usage profiler for btrfs. It works according to the following algorithm:

1. Pick a random point on the disk in use
2. Find what is located at that point
3. Add the path to the results
4. Repeat the above steps indefinitely

Though it works by taking random samples, it is "eventually" accurate.

It differs from classic analyzers through the following properties:

- btdu starts showing results instantly. Though wildly inaccurate at first, they become progressively more accurate the longer btdu is allowed to run.
- btdu analyzes entire filesystems only. There is no way to analyze only a particular subdirectory or subvolume.
- btdu counts extents used by multiple files only once. (The shortest path is used when placing the sample in the tree for visualization.)
- By nature of its algorithm, btdu works correctly with compression and other btrfs filesystem features.
- Because it queries raw filesystem metadata, btdu requires root privileges to run.


Use cases
---------

- **Quickly summarize space usage**

  btdu needs to collect only 100 samples to achieve a ~1% resolution, which means it can identify space hogs very quickly. This is useful if the disk is full, and some space must be freed urgently to restore normal operation.

- **Estimate snapshot size**

  When an extent is in use by multiple files or snapshots, to decide where to place it in the browsable tree, btdu picks the path with the shortest length, or the lexicographically smaller path if the length is the same. An emergent effect of this property is that it can be used to estimate snapshot size, if your snapshots use a fixed-length lexicographically-ordered naming scheme (such as e.g. YYYY-MM-DD-HH-MM-SS): the size of snapshots displayed in btdu will thus indicate data that occurs in that snapshot or any later one, i.e. the amount of "new" data in that snapshot.

- **Estimate compressed data size**

  If you use btrfs data compression (whether to save space, improve performance, or conserve flash writes), btdu can be used to estimate how much real disk space compressed data uses.

- **Estimate unreachable extent size**

  A feature unique to btdu is the ability to estimate the amount of space used by unreachable parts of extents, i.e. data in extents containing older versions of file content which has since been overwritten. This btrfs "dark matter" can be an easily overlooked space hog, which can be eliminated by rewriting or defragmenting affected files.

- **Understand btrfs space usage**

  btdu shows explanations for hierarchy objects and common errors, which can help understand how btrfs uses disk space. The `--expert` mode enables the collection and display of [additional size metrics](CONCEPTS.md#size-metrics), providing more insight into the allocation of objects with non-trivial sharing. [Logical and physical sampling modes](CONCEPTS.md#logical-vs-physical-space) can help understand RAID space usage, especially when using multiple profiles.

- **Track disk usage changes over time**

  Using `--compare`, btdu can compare current disk usage against a previously exported baseline, showing what has grown or shrunk. This helps identify active space consumers (files or directories that are *accumulating* data) rather than just showing what currently uses the most space. Useful for finding runaway logs, growing caches, or verifying that cleanup operations had the intended effect.


This fork
---------

This is a port to Rust of [Vladimir Panteleev's btdu](https://github.com/CyberShadow/btdu), which is written in D. Packages of distributions, and [the releases there](https://github.com/CyberShadow/btdu/releases), are the original program. Please [report bugs](https://github.com/ludios/btdu/issues) in the port here, and not to upstream.

The differences that matter most:

- It loads and exports large files up to a hundred times faster, needs less memory, and takes more samples per second.
- It doesn't import JSON exports, only binary ones (`.btdu`). To look at an old JSON export, use the original program.
- Deleting is more careful: below the path of the filesystem, it never follows a symbolic link and never enters another filesystem, and the displayed sizes are right even if an error stops it.


Building
--------

### Using Nix

If you have [Nix](https://nixos.org/) installed with flakes enabled:

    nix build

The binary will be available at `./result/bin/btdu`. For a static binary, build `.#btdu-static-x86_64`, `.#btdu-static-aarch64` or `.#btdu-static-armv6l`.

### Using Cargo

With Rust 1.89 or later:

    cargo build --release

The binary will be available at `./target/release/btdu`. The only libraries that it needs are libc and libgcc_s. `btdu --man` prints the man page.


Usage
-----

Run btdu with root privileges as follows:

    # btdu /path/to/filesystem/root

Note: The indicated path must be to the top-level subvolume (otherwise btdu will be unable to open other subvolumes for inode resolution). If in doubt, mount the filesystem to a new mountpoint with `-o subvol=/,subvolid=5`.

Run `btdu --help` for more usage information.

### Interactive mode

By default, btdu launches a terminal user interface where you can browse the results interactively. btdu will keep collecting samples to improve accuracy until it is stopped by quitting or pausing (which you can do by pressing <kbd>p</kbd>).

### Headless mode

With the `--headless` switch, btdu runs without the interactive UI and prints a tree of the largest items to stdout:

    # btdu --headless --max-time=30s /mnt/btrfs
    /mnt/btrfs (~97.56 GB)
    ├── @home (~45.23 GB)
    │   ├── user (~30.12 GB)
    │   └── .cache (~12.34 GB)
    └── @root (~35.78 GB)

This is useful for quickly getting an overview without launching the full UI. Only nodes with at least 1% of the samples are shown; with `--compare`, also those that had at least 1% in the baseline.

In `--expert` mode, four size columns are displayed (represented, distributed, exclusive, shared):

    # btdu --headless --expert --max-time=30s /mnt/btrfs

In `--compare` mode, a delta column is displayed showing size changes:

    # btdu --headless --compare=baseline.btdu --max-time=30s /mnt/btrfs

For automated invocations or scripting, combine with `--export` to save results to a file that can later be viewed in the UI:

    # btdu --headless --export=results.btdu --max-time=10m /mnt/btrfs
    $ btdu --import results.btdu

### Sampling options

`--expert` collects additional metrics; `--physical` switches the addressing mode from logical to physical, causing btdu to measure physical disk space.

Use `--prefer=PATTERN` and `--ignore=PATTERN` to control which path represents shared extents. Patterns are absolute filesystem paths (supporting glob syntax: `*`, `**`, etc.) and must be under the sampled filesystem root. Example: `--prefer=/mnt/btrfs/data/.snapshots`. Interactively, you can do this by pressing <kbd>⇧ Shift</kbd><kbd>P</kbd> and <kbd>⇧ Shift</kbd><kbd>I</kbd> respectively.

`--max-samples`, `--max-time`, and `--min-resolution` control when btdu stops sampling (and, in headless mode, exits).

See [CONCEPTS.md](CONCEPTS.md) for more information about btdu / btrfs concepts, such as represented / exclusive / shared size.

### Deleting

You can delete the selected file or directory from the filesystem by pressing <kbd>d</kbd> then <kbd>⇧ Shift</kbd><kbd>Y</kbd>. This will recursively delete the file or directory shown as "Full path". While viewing an import, this deletes from the same filesystem, whose top-level subvolume must be mounted at the path recorded in the export. This doesn't work with old exports, which don't have the filesystem's UUID.

Before btdu deletes a subvolume, also one inside the directory that you chose, it asks again; any other answer than yes ends the deletion there. A subvolume that contains other subvolumes can only be deleted after those. btdu doesn't enter other filesystems that are mounted below. Deleting needs Linux 5.6 or newer.

When deleting files from btdu, the displayed statistics are updated to reflect the deletion accurately. What only the deleted files used is then shown as `<DELETED>`. If btdu goes on taking samples, it still takes them from all the space that was allocated when it started, and shows what is now free there as `<UNUSED>`. Deleting files externally during a btdu run will skew the displayed metrics. In both cases, press <kbd>⇧ Shift</kbd><kbd>R</kbd> to restart sampling and obtain fresh results.

### Marking

You can mark or unmark items under the cursor by pressing the space bar.

Press <kbd>⇧ Shift</kbd><kbd>M</kbd> to view all marks, and <kbd>⇧ Shift</kbd><kbd>D</kbd> then <kbd>⇧ Shift</kbd><kbd>Y</kbd> to delete all marked items.

Press <kbd>*</kbd> to invert marks on the current screen.

In [`--expert` mode](CONCEPTS.md#size-metrics), btdu will show the total exclusive size of (i.e. how much would be freed by deleting) the marked items in the top status bar.

Marks are saved in exported `.btdu` and `.json` files. In JSON, a boolean field named `"mark"` will be present on marked nodes.

### Import and export

Press <kbd>⇧ Shift</kbd><kbd>O</kbd> to save an export file during an interactive session; alternatively, pass `--export=FILENAME` to do so automatically on exit.

Binary exports can be loaded with `--import`. Then, specify a file name instead of the filesystem path to sample.

While viewing an import, press <kbd>⇧ Shift</kbd><kbd>R</kbd> to start live sampling of the same filesystem (it must be mounted at the path recorded in the export); the imported statistics are replaced by live samples.

btdu supports these export formats:

- **Binary** (`.btdu`): Compact, efficient format that preserves all sampling data losslessly. The binary format always contains complete data regardless of `--expert` mode; the `--expert` flag is specified at import time to control whether expert metrics are displayed (which uses more memory). This is the only format that btdu can load again.

- **JSON** (`.json`): Text-based format that can be processed by external tools and scripts. With `--expert`, the JSON output is larger as it captures additional sampling statistics. Without `--expert`, only basic metrics are included.

- **Text** (`.txt`): The same tree as in headless mode, for people.

- **du** (`.du`): What `du` would print, for any disk usage analyzer which can load that. `--du` prints this to stdout on exit.

The format is auto-detected from the file extension, or can be specified explicitly with `--export-format=binary`, `json`, `human` or `du`.

### Comparing

Use `--compare=BASELINE` to compare against a previously exported baseline (in binary format). btdu will show size deltas instead of absolute sizes, making it easy to see what has grown or shrunk.

For the most accurate comparisons, use deterministic sampling parameters: `-j1` (single process) and `--max-samples` (rather than `--max-time`). Use the same parameters when creating both exports being compared.

Compare live sampling against a baseline:

    # btdu -j1 --max-samples=10000 /mnt/btrfs --export=baseline.btdu --headless
    # ... time passes, changes are made ...
    # btdu -j1 --max-samples=10000 /mnt/btrfs --compare=baseline.btdu

Compare two exported snapshots:

    $ btdu --import new.btdu --compare=old.btdu

Don't compare with a `--physical` export that the original btdu made of a filesystem with the profile RAID0, RAID10, RAID5 or RAID6: it assigned many places on the disks to the wrong files.

Press <kbd>c</kbd> to sort by delta (largest changes first), and <kbd>s</kbd> to sort by absolute current size.

License
-------

`btdu` is available under the [GNU GPL v2](https://www.gnu.org/licenses/old-licenses/gpl-2.0.en.html). (The license is inherited from btrfs-progs.)


See Also
--------

* [btsdu](https://github.com/rkapl/btsdu), the Btrfs Snapshot Disk Usage Analyzer
