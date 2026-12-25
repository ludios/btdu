"""usage: samples.py A.btdu B.btdu

Compares two exports of samples that were taken with the same seed and one worker, without the
durations. Prints only numbers and kinds of data, not the names of files, and exits with 1 if there
are differences.
"""
import collections
import sys

import btdufile


def read(path):
    """Returns: the content of a file, with the groups by root and paths, and the names of the roots."""
    with open(path, "rb") as f:
        content, _ = btdufile.normal_form(btdufile.read(f.read()))
    groups = {(root, tuple(paths)): (representative, samples, offsets, seen)
              for root, paths, representative, samples, duration, offsets, seen in content.pop("groups")}
    return content, groups


def main():
    (a, a_groups), (b, b_groups) = map(read, sys.argv[1:])
    different = [key for key in a if a[key] != b[key]]
    keys = [key for key in a_groups.keys() | b_groups.keys() if a_groups.get(key) != b_groups.get(key)]
    for key in different:
        print("different:", key)
    if keys:
        print(f"{len(keys)} of {len(a_groups)} and {len(b_groups)} groups are different")
    kinds = collections.Counter(b"/".join(root).replace(b"\0", b"").decode() for root, _ in b_groups)
    errors = collections.Counter(b"/".join(name.replace(b"\0", b"<") for name in path[:3]).decode()
                                 for _, paths in b_groups for _, path in paths if path and path[0][:1] == b"\0")
    print(f"{sum(group[1] for group in b_groups.values())} samples in {len(b_groups)} groups:", dict(kinds), dict(errors))
    sys.exit(bool(different or keys))


main()
