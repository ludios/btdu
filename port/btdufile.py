"""Reads and writes .btdu files, independently of the D and the Rust program.

Follows the visit* functions in source/btdu/binexp.d. All names are bytes.
"""
import dataclasses
import struct

MAGIC = b"BTDU\0BIN"
U64 = 1 << 64
NONE = U64 - 1  # index -1
EXPERT = 1
PHYSICAL = 2


@dataclasses.dataclass
class Group:
    root: int                     # index into browser_roots
    paths: list                   # (index into roots or NONE, index into sub_paths or NONE)
    samples: int
    duration: int
    offsets: list                 # 3 of (logical, devID, physical)
    last_seen: list               # 3 integers
    representative: int           # index into paths


@dataclasses.dataclass
class File:
    version: int = 2
    flags: int = 0
    fsid: bytes = bytes(16)
    total_size: int = 0
    fs_path: bytes = b""
    strings: list = dataclasses.field(default_factory=list)
    sub_paths: list = dataclasses.field(default_factory=list)      # (string, parent or NONE)
    roots: list = dataclasses.field(default_factory=list)          # (rootID, parent or NONE, sub path or NONE)
    browser_roots: list = dataclasses.field(default_factory=list)  # (parent or NONE, string)
    groups: list = dataclasses.field(default_factory=list)
    marks: list = dataclasses.field(default_factory=list)          # (browser root, bool)


def varint(value):
    value %= U64
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def signed(value):
    """Zigzag; `value` wraps to 64 bits."""
    value %= U64
    if value >= U64 // 2:
        value -= U64
    return varint(((value << 1) ^ (value >> 63)) % U64)


def deltas(rows):
    """Encode each field as the difference to the same field in the row before."""
    out = bytearray()
    previous = None
    for row in rows:
        previous = previous or [0] * len(row)
        for value, before in zip(row, previous):
            out += signed(value - before)
        previous = row
    return bytes(out)


def write(f):
    """Returns: the bytes of the file."""
    out = bytearray(MAGIC + struct.pack("<II", f.version, f.flags))
    if f.version >= 2:
        out += f.fsid
    out += varint(f.total_size)
    out += varint(len(f.fs_path)) + f.fs_path
    out += varint(len(f.strings))
    for s in f.strings:
        out += varint(len(s)) + s
    for table in (f.sub_paths, f.roots, f.browser_roots):
        out += varint(len(table)) + deltas(table)
    out += varint(len(f.groups))
    for g in f.groups:
        out += varint(g.root) + varint(len(g.paths)) + deltas(g.paths)
        out += varint(g.samples) + varint(g.duration)
        out += deltas(g.offsets) + deltas([[x] for x in g.last_seen]) + varint(g.representative)
    out += varint(len(f.marks))
    for index, marked in f.marks:
        out += varint(index) + bytes([marked])
    return bytes(out)


class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def take(self, n):
        if self.pos + n > len(self.data):
            raise ValueError("truncated")
        self.pos += n
        return self.data[self.pos - n:self.pos]

    def varint(self):
        result = shift = 0
        while True:
            byte = self.take(1)[0]
            result |= (byte & 0x7F) << shift
            if byte < 0x80:
                return result % U64
            shift += 7

    def signed(self):
        value = self.varint()
        return (value >> 1) ^ -(value & 1)

    def bytes(self):
        return self.take(self.varint())

    def deltas(self, count, width):
        rows = []
        row = [0] * width
        for _ in range(count):
            row = [(x + self.signed()) % U64 for x in row]
            rows.append(tuple(row))
        return rows


def read(data):
    """Returns: the File in `data`. Fails if anything follows it."""
    r = Reader(data)
    if r.take(8) != MAGIC:
        raise ValueError("wrong magic")
    f = File()
    f.version, f.flags = struct.unpack("<II", r.take(8))
    if f.version >= 2:
        f.fsid = r.take(16)
    f.total_size = r.varint()
    f.fs_path = r.bytes()
    f.strings = [r.bytes() for _ in range(r.varint())]
    f.sub_paths = r.deltas(r.varint(), 2)
    f.roots = r.deltas(r.varint(), 3)
    f.browser_roots = r.deltas(r.varint(), 2)
    for _ in range(r.varint()):
        root = r.varint()
        paths = r.deltas(r.varint(), 2)
        samples = r.varint()
        duration = r.varint()
        offsets = r.deltas(3, 3)
        last_seen = [row[0] for row in r.deltas(3, 1)]
        f.groups.append(Group(root, paths, samples, duration, offsets, last_seen, r.varint()))
    f.marks = [(r.varint(), r.take(1)[0] != 0) for _ in range(r.varint())]
    if r.pos != len(data):
        raise ValueError(f"{len(data) - r.pos} bytes after the end")
    return f


def normal_form(f):
    """The contents of a File without its indices, and without the order of what has no order.

    Returns: (content, names of sub paths that nothing in the file uses).
    """
    def follow(table, index, parent_field, name):
        parts = []
        while index != NONE:
            parts.append(name(table[index]))
            index = table[index][parent_field]
        return tuple(reversed(parts))

    used = set()

    def sub_path(index):
        i = index
        while i != NONE:
            used.add(i)
            i = f.sub_paths[i][1]
        return follow(f.sub_paths, index, 1, lambda row: f.strings[row[0]])

    def root(index):
        return follow(f.roots, index, 1, lambda row: sub_path(row[2]))

    def browser_root(index):
        return follow(f.browser_roots, index, 0, lambda row: f.strings[row[1]])

    groups = []
    for g in f.groups:
        paths = [(root(parent), sub_path(sub)) for parent, sub in g.paths]
        groups.append((browser_root(g.root), sorted(paths), paths[g.representative],
                       g.samples, g.duration, g.offsets, g.last_seen))
    content = {
        "version": f.version, "flags": f.flags, "fsid": f.fsid, "total_size": f.total_size, "fs_path": f.fs_path,
        "roots": sorted((row[0], root(i)) for i, row in enumerate(f.roots)),
        "groups": groups,
        "marks": sorted((browser_root(i), marked) for i, marked in f.marks),
    }
    return content, [f.strings[row[0]] for i, row in enumerate(f.sub_paths) if i not in used]
