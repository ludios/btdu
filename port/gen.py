#!/usr/bin/env python3
"""Writes a random .btdu file that looks like an export of a sampled filesystem.

usage: gen.py SEED OUT.btdu [groups=N] [version=1] [physical=1] [size=BYTES] [marks=N] [baseline_of=SEED]

The same arguments always give the same file. With `baseline_of`, the file has the directory tree
of that seed, but other samples, for --compare.
"""
import random
import sys
from btdufile import *

NAMES = [
    b"src", b"docs", b"lib", b"a", b"b", b"c", b"a b", b"-dash", b"_", b".git", b"node_modules", b"README.md",
    b"big.iso", b"x" * 23, b"y" * 24, b"z" * 90, b"foo[1]", b"star*", b"{x,y}", b"back\\slash", b"tab\there",
    b"esc\x1b[31m", b"nl\nx", b"<b>&amp;", b'quo"te', "ünïcode".encode(), "日本語".encode(), "e\u0301".encode(),
    "\U0001f600.txt".encode(), b"bad\xff\xfeutf8", b"\xc3", b"a-b", b"deleted", b"~", b"1", b"2", b"10",
    b"a-very-long-directory-name-that-does-not-fit", b"another-very-long-directory-name-that-does-not-fit",
]
ERRORS = [[b"\0UNUSED"], [b"\0ERROR", b"ino paths", b"EACCES"], [b"\0ERROR", b"open", b"ENOENT", b"mnt", b"x"],
          [b"\0ERROR", b"Unresolvable root"]]


class Builder:
    """Collects the tables of a File."""

    def __init__(self):
        self.strings = set()
        self.sub_paths = []
        self.sub_path_ids = {}
        self.browser_roots = [(NONE, b"")]
        self.browser_root_ids = {(): 0}
        self.strings.add(b"")

    def sub_path(self, parts):
        """Returns: the index of the sub path with these names."""
        if not parts:
            return NONE
        parts = tuple(parts)
        if parts not in self.sub_path_ids:
            parent = self.sub_path(parts[:-1])
            self.strings.add(parts[-1])
            self.sub_path_ids[parts] = len(self.sub_paths)
            self.sub_paths.append((parts[-1], parent))
        return self.sub_path_ids[parts]

    def browser_root(self, parts):
        parts = tuple(parts)
        if parts not in self.browser_root_ids:
            parent = self.browser_root(parts[:-1])
            self.strings.add(parts[-1])
            self.browser_root_ids[parts] = len(self.browser_roots)
            self.browser_roots.append((parent, parts[-1]))
        return self.browser_root_ids[parts]


def random_tree(rng, files, depth):
    """Returns: a list of paths (tuples of names) of files, without a file that is also a directory."""
    if depth == 0 or files < 3 or rng.random() < 0.1:
        return [(name,) for name in rng.sample(NAMES, min(files, len(NAMES)))]
    result = []
    for name in rng.sample(NAMES, min(files, rng.randint(1, 9))):
        count = max(1, int(rng.expovariate(1) * files / 4))
        if rng.random() < 0.35:
            result.append((name,))
        else:
            result += [(name,) + path for path in random_tree(rng, count, depth - 1)]
    return result


def main(seed, out, groups=300, version=2, physical=0, size=None, marks=0, baseline_of=None):
    tree_rng = random.Random(f"tree {baseline_of if baseline_of is not None else seed}")
    rng = random.Random(f"samples {seed}")
    b = Builder()
    f = File(version=version, flags=PHYSICAL * physical, fs_path=b"/mnt/btdu test")
    f.fsid = bytes(16) if version == 1 else bytes(tree_rng.randrange(256) for _ in range(16))
    f.total_size = size if size is not None else tree_rng.choice([10**9, 50 * 2**30, 7 * 10**12, 123456789012])

    # Subvolumes: (rootID, parent, sub path), and the files in each
    f.roots = [(5, NONE, NONE), (1, NONE, b.sub_path([b"\0ROOT_TREE"]))]
    files = {0: random_tree(tree_rng, 60, 5)}
    for i in range(tree_rng.randint(0, 4)):
        parent = tree_rng.choice([x for x in files])
        where = [name for name in tree_rng.sample(NAMES, tree_rng.randint(1, 2))]
        where[-1] += b" subvolume %d" % i
        if any(tuple(where)[:len(path)] == path for path in files[parent]):
            continue
        f.roots.append((256 + i, parent, b.sub_path(where)))
        # A snapshot has the files of another subvolume
        files[len(f.roots) - 1] = (
            list(files[parent]) if tree_rng.random() < 0.5 else random_tree(tree_rng, 30, 4))
    f.roots.append((300, NONE, b.sub_path([b"\0TREE_300"])))
    files[len(f.roots) - 1] = random_tree(tree_rng, 5, 2)
    everything = [(root, path) for root in files for path in files[root]]
    snapshots = {}
    for root, path in everything:
        snapshots.setdefault(path, []).append((root, path))

    profiles = tree_rng.choice([[b"\0SINGLE"], [b"\0DUP", b"\0SINGLE"], [b"\0RAID1", b"\0SINGLE"], [b"\0RAID10"]])
    seen = 0

    def offset(logical=None):
        if logical is None:
            logical = rng.randrange(f.total_size)
        return (logical, rng.randint(1, 3), rng.randrange(f.total_size)) if physical else (logical, NONE, NONE)

    def add(root, paths, samples, logical=None):
        nonlocal seen
        kept = min(samples, 3)
        offsets = [(NONE, NONE, NONE)] * (3 - kept) + [offset(logical) for _ in range(kept)]
        last_seen = [0] * (3 - kept) + [seen + 1 + i for i in range(kept)]
        seen += samples
        f.groups.append(Group(b.browser_root(root), paths, samples, rng.randrange(1, 10**7) * samples,
                              offsets, last_seen, rng.randrange(len(paths)) if rng.random() < 0.1 else 0))

    none = [(NONE, NONE)]
    if physical:
        add([b"\0UNALLOCATED"], none, rng.randint(1, groups), NONE)
        if rng.random() < 0.5:
            add([b"\0SLACK"], none, rng.randint(1, 9), NONE - 1)
    for profile in profiles:
        add([profile, b"\0METADATA"], none, rng.randint(1, 1 + groups // 10))
        if rng.random() < 0.5:
            add([profile, b"\0SYSTEM"], none, 1)
    for _ in range(groups):
        profile = [rng.choice(profiles), b"\0DATA"]
        kind = rng.random()
        if kind < 0.02:
            add(profile + [b"\0NO_INODE"], none, rng.randint(1, 5))
        elif kind < 0.06:
            add(profile, [(NONE, b.sub_path(rng.choice(ERRORS)))], rng.randint(1, 9))
        elif kind < 0.08:
            root = rng.choice(list(files))
            add(profile, [(root, b.sub_path([b"\0NO_PATH"]))], 1)
        else:
            # Extents that are shared between snapshots, between random files, and within a file
            root, path = rng.choice(everything)
            members = list(snapshots[path]) if rng.random() < 0.7 else [(root, path)]
            while rng.random() < 0.3:
                members.append(rng.choice(everything))
            if rng.random() < 0.05:
                members *= 2
            paths = [(r, b.sub_path(p)) for r, p in members]
            if rng.random() < 0.05:
                profile = profile + [b"\0UNREACHABLE"]
            add(profile, paths, max(1, int(rng.paretovariate(0.8))) % 5000)

    for _ in range(marks):
        g = rng.choice(f.groups)
        parts = []
        i = g.root
        while i != 0:
            i, name = b.browser_roots[i]
            parts.insert(0, name)
        for r, sub in g.paths[:1]:
            names = []
            while True:
                while sub != NONE:
                    name, sub = b.sub_paths[sub]
                    names.insert(0, name)
                if r == NONE:
                    break
                r, sub = f.roots[r][1], f.roots[r][2]
            parts += names
        f.marks.append((b.browser_root(parts[:rng.randint(1, len(parts))]), rng.random() < 0.8))
    f.marks = list(dict(f.marks).items())

    f.strings = sorted(b.strings)
    index = {s: i for i, s in enumerate(f.strings)}
    f.sub_paths = [(index[name], parent) for name, parent in b.sub_paths]
    f.browser_roots = [(parent, index[name]) for parent, name in b.browser_roots]
    data = write(f)
    assert write(read(data)) == data
    with open(out, "wb") as file:
        file.write(data)


if __name__ == "__main__":
    options = dict(arg.split("=") for arg in sys.argv[3:])
    main(int(sys.argv[1]), sys.argv[2], **{key: int(value) for key, value in options.items()})
