## Overview

btdu takes samples in worker processes, by default one for each CPU that it may use. Each worker has a random seed of its own, chooses places in the space, asks btrfs who uses them, and writes what it finds to its standard output. The main process reads that, and arranges the samples in a tree. After it has deleted something, it asks the workers, with a byte on their standard input, to forget which subvolumes there are.

## Source layout

The program:

- `main.rs`: does what the options ask for.
- `options.rs`: the command line, and the man page.
- `interface.rs`: the main loop with the interactive interface.
- `browser.rs`: what the user looks at, and what each key does. `browser/draw.rs` draws it, `browser/explain.rs` has the explanations of special items, and `browser/targets.rs` finds what to delete.

Taking samples:

- `sampler.rs`: starts the workers, reads what they send, and knows the limits.
- `worker.rs`: what a worker process does.
- `protocol.rs`: the messages from a worker to the main process.
- `btrfs.rs`: the ioctls.
- `mount.rs`: checks of the filesystem to sample, and `--auto-mount`.
- `random.rs`: random numbers.

The data:

- `dataset.rs`: the groups of samples and the tree.
- `comparison.rs`: a dataset together with the baseline of `--compare`.
- `names.rs`, `paths.rs`, `path_set.rs`: names, paths, and sets of paths.
- `samples.rs`: numbers of samples, durations and offsets.
- `rules.rs`: `--prefer` and `--ignore`.
- `estimate.rs`: how exact the results are.
- `disk_map.rs`: the map of the disk.
- `arena.rs`: storage that hands out ids.

Files:

- `binary.rs`: the `.btdu` format, which can be imported again. `encoding.rs` has the numbers and strings in it.
- `json.rs`: the JSON export.
- `text.rs`: the export for people, and the one in the format of du(1).

The terminal:

- `terminal.rs`: the terminal, keys and the clipboard.
- `wand.rs`: draws text on a grid of characters.
- `abbreviate.rs`: shortens paths in a list.
- `units.rs`: prints and parses sizes and durations.
- `signals.rs`: signals that the main loop handles.

Deleting: `deletion.rs`.

The integration test, `ci/tests/test_script.py`, runs btdu on real filesystems in a virtual machine. `recorded/` has the output and the screens for an example, which `recorded.rs` compares with the current ones.

## Design decisions

Here are a few potential questions about decisions made when writing btdu, which have possibly non-obvious answers.

### Why copy ncdu's UI?

Many users who would like to use btdu have probably already used ncdu. Mimicking a familiar user interface allows the users to be immediately productive in the new software. Since btdu aims to be a tool which solves problems, as opposed to creating them, removing the obstacle of learning a new user interface was seen as a non-negligible benefit.

### Why processes and not threads?

To collect data, btdu issues ioctls to the kernel. They can take seconds, and nothing can interrupt them. A process that has a thread in such an ioctl doesn't end before the ioctl does, so after quitting, the user would have to wait for the shell. A worker process can be left alone instead: it ends when it can.

It also makes it simple to pause the workers (SIGSTOP), and to replace them when the user restarts the sampling.

### Why are the samples in groups?

btdu counts data that several files share only once, so it has to choose the file that represents it. The user can change that choice at any time with rules, and deleting the file changes it too. So a sample isn't added to the tree directly. All samples of data that is used at the same paths, and equally often at each of them, form a group, and what the tree says about a file is computed from the groups that lead to it. When a rule changes, the tree is computed again. When files are deleted, only the groups that had them are changed, and those that have the same paths after that become one. (In an import, two groups can then have the same paths, because btdu keeps an index to find equal groups only for live samples.)

The total of a directory is stored as soon as it has several items, because adding it up again for each screen would be slow. A node without a stored total adds up what is below it.

The memory of a node is never freed. A deletion only takes the node out of the tree, and a restart keeps all nodes, with their marks, and only removes the groups.

### Why ids and not references?

Nodes, groups and paths refer to each other in both directions, and there are millions of them. They are in vectors, and refer to each other by their position, in 4 bytes. The type of an id says which vector and which dataset it belongs to, so that an id of the baseline can't be used on the main dataset by mistake.

The interface doesn't remember ids but paths, and looks them up again when the data has changed.

### How does btdu avoid deleting the wrong files?

What the interface shows can be old, or come from a file that somebody else made. So:

- The names of files in an import can't be `..`, empty, or contain a `/`.
- btdu opens the top-level subvolume once, checks that it is the filesystem that the samples are from, and finds everything else from there. Below it, btdu never follows a symbolic link and never enters another filesystem that is mounted there. (This is what `openat2` is for.)
- It looks at the disk before it asks the user, to say what is a directory. If a file has become a directory after that, it stops.
- It asks again for each subvolume, because deleting one takes all of its files at once. After the answer, it checks that the same subvolume is still there, and deletes it at once. In the moment between these two, something else could still replace it, because the kernel takes a name for what to delete.
- What is gone is taken out of the data, also if an error stopped the deletion.

### Why random samples and not some even / predictable order?

Given the use of multiple subprocesses which collect data in parallel, there's two general approaches that this could be done:

1. Divide the volume into some predefined sections, one per subprocess, and dedicate each section to a subprocess. The subprocess then autonomously picks samples within its section using whatever deterministic algorithm.

2. Have the main process decide on the order of samples to query, and dispatch these samples in order to subprocesses as they report that they are idle and ready to do more work.

The problem with the first approach is that the time it takes to resolve a sample varies. Consider the simple hypothetical scenario where the first half of the disk is twice as fast as the second half of the disk. Then, with two subprocesses, the subprocess responsible for the first half of the disk could collect 200 samples in the time that the other subprocess would collect only 100. If the samples were treated equally, this would thus create the false impression that the first half of the disk contains two thirds of the data, instead of just half.

Though btdu could do this and compensate by scaling the weight of the samples by the time it took to resolve them, this introduces two orders of inaccuracy and causes the results to be further skewed by temporary effects such as disk cache.

The second approach listed above does avoid this problem. However, its implementation requires more elaborate communication with subprocesses - currently, the only thing that subprocesses read from the parent process is the request to forget the subvolumes after a deletion.

### How does using a random uniform distribution avoid the problem caused by variable sample resolution duration above?

Let's consider a hypothetical extreme scenario where samples in the first half of the disk take 1 millisecond to resolve, but 10 milliseconds in the second half. For illustration, we'll use 1000 worker processes.

What will happen is that, even though the total number of samples collected in the first half will initially be higher, every time as workers assigned to the first half quickly finish their work, half of them will get assigned to the second half. Thus, all workers will quickly get "clammed up" and assigned to the slow second half. This process repeats as the workers in the second half finish resolving. Most importantly, the difference in the total number of samples remains the same, even as the total number of samples grows:

| Elapsed ms | Busy workers,<br>1st half | Busy workers,<br>2nd half | Total samples,<br>1st half | Total samples,<br>2nd half |
| ---------- | ------------------------- | ------------------------- | -------------------------- | -------------------------- |
| 0 | 500 | 500 | 0 | 0 |
| 1 | 250 | 750 | 500 | 0 |
| 2 | 125 | 875 | 750 | 0 |
| 3 | 63 | 938 | 875 | 0 |
| 4 | 31 | 969 | 938 | 0 |
| 5 | 16 | 984 | 969 | 0 |
| 6 | 8 | 992 | 984 | 0 |
| 7 | 4 | 996 | 992 | 0 |
| 8 | 2 | 998 | 996 | 0 |
| 9 | 1 | 999 | 998 | 0 |
| 10 | 250 | 750 | 999 | 500 |
| 11 | 250 | 750 | 1250 | 750 |
| 12 | 188 | 812 | 1500 | 875 |
| 13 | 125 | 875 | 1687 | 938 |
| 14 | 78 | 922 | 1812 | 969 |
| 15 | 47 | 953 | 1891 | 984 |
| 16 | 27 | 973 | 1937 | 992 |
| 17 | 16 | 984 | 1965 | 996 |
| 18 | 9 | 991 | 1980 | 998 |
| 19 | 5 | 995 | 1989 | 999 |
| 20 | 128 | 872 | 1994 | 1250 |
| 21 | 189 | 811 | 2122 | 1500 |
| 22 | 188 | 812 | 2311 | 1687 |
| 23 | 157 | 843 | 2499 | 1812 |
| 24 | 117 | 883 | 2656 | 1891 |
| 25 | 82 | 918 | 2773 | 1937 |
| ... | ... | ... | ... | ... |
| 100 | 94 | 906 | 9482 | 8671 |
| ... | ... | ... | ... | ... |
| 500 | 91 | 909 | 45826 | 45008 |
| ... | ... | ... | ... | ... |
| 1000 | 91 | 909 | 91281 | 90463 |

As you can see, the ratio for the total number of samples still converges towards 50%.

### Why use the same random seed by default?

Using a fixed seed instead of an unique (unpredictable) seed enables the following workflow:

- Run btdu to collect initial information about disk usage.
- Quit btdu, and delete the biggest space hog (e.g. a batch of old snapshots).
- Re-run btdu to acquire fresh results.

Because the metadata that btdu accessed will now be in the operating system's cache, the second invocation is likely to be much faster, and it will quickly "fast-forward" to the point where the first invocation stopped.
