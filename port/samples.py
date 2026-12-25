"""usage: samples.py A.btdu B.btdu

Compares two exports of samples that were taken with the same seed and one worker, without the
durations. Prints only numbers and kinds of data, not the names of files, and exits with 1 if there
are differences.
"""
import collections
import sys

import btdufile


def read(path):
    """Returns: the content of a file without the groups, and how often each group is there."""
    with open(path, "rb") as f:
        content, _ = btdufile.normal_form(btdufile.read(f.read()))
    groups = collections.Counter((root, tuple(paths), representative, samples, str(offsets), str(seen))
                                 for root, paths, representative, samples, duration, offsets, seen in content.pop("groups"))
    return content, groups


def main():
    (a, a_groups), (b, b_groups) = map(read, sys.argv[1:])
    different = [key for key in a if a[key] != b[key]]
    only_a = (a_groups - b_groups).total()
    only_b = (b_groups - a_groups).total()
    for key in different:
        print("different:", key)
    if only_a or only_b:
        print(f"{only_a} of {a_groups.total()} and {only_b} of {b_groups.total()} groups aren't in the other export")
    groups = list(b_groups.elements())
    kinds = collections.Counter(b"/".join(root).replace(b"\0", b"").decode() for root, *_ in groups)
    errors = collections.Counter(b"/".join(name.replace(b"\0", b"<") for name in path[:3]).decode(errors="replace")
                                 for _, paths, *_ in groups for _, path in paths if path and path[0][:1] == b"\0")
    print(f"{sum(samples for _, _, _, samples, *_ in groups)} samples in {len(groups)} groups:", dict(kinds), dict(errors))
    sys.exit(bool(different or only_a or only_b))


main()
