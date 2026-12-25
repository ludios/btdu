#!/usr/bin/env python3
"""Compares functions of the Rust port with the D program's, on random inputs.

usage: probe.py DIR [COUNT [SEED]]

Builds probe.d in DIR, gives it COUNT inputs of each kind, and lets the Rust test `probe` check its
results. For patterns, where the D code has bugs, this script works out the right result too.
"""
import os, random, re, subprocess, sys
from pathlib import Path

here  = Path(__file__).resolve().parent
out   = Path(sys.argv[1]).resolve()
count = int(sys.argv[2]) if len(sys.argv) > 2 else 100_000
rng   = random.Random(int(sys.argv[3]) if len(sys.argv) > 3 else 1)


def hexed(text):
    return (text.encode() if isinstance(text, str) else text).hex()


def word(alphabet, low, high):
    return "".join(rng.choices(alphabet, k=rng.randint(low, high)))


def number():
    """A number with a random order of magnitude."""
    return rng.getrandbits(rng.randint(1, 62)) + 1


NAMES = ["a", "b", "ab", "a-b", "a b", "a.b", "abc", "é", "\0X", "\0TREE_5", "\0TREE_12", "x" * 23, "x" * 24]


def path():
    parts = ["/".join(rng.choices(NAMES, k=rng.choice([0, 1, 1, 2, 2, 3]))) for _ in range(rng.choice([1, 1, 2, 3]))]
    return "/" + ":".join(parts)


CLASSES = {
    "alpha": "a-zA-Z", "digit": "0-9", "alnum": "a-zA-Z0-9", "upper": "A-Z", "lower": "a-z", "space": r"\t-\r\ ",
    "blank": r"\t\ ", "punct": r"!-.:-@\[-`{-~", "xdigit": "0-9a-fA-F", "cntrl": r"\x00-\x1f\x7f", "graph": "!-.0-~", "print": r"\ -.0-~",
}


def glob(depth=0):
    """A pattern for one name, and a regular expression that means the same."""
    pattern, regex = "", ""
    for _ in range(rng.randint(0 if depth else 1, 4)):
        match rng.randint(0, 9):
            case 0 | 1:
                pattern, regex = pattern + "*", regex + "[^/]*"
            case 2:
                pattern, regex = pattern + "?", regex + "[^/]"
            case 3:
                negated = rng.random() < 0.3
                # A bracket at the start doesn't end the set
                inside, inside_regex = ("]", r"\]") if rng.random() < 0.2 else ("", "")
                for _ in range(rng.randint(1, 3)):
                    match rng.randint(0, 3):
                        case 0:
                            low, high = sorted(rng.choices("abcxyz", k=2))
                            inside, inside_regex = inside + f"{low}-{high}", inside_regex + f"{re.escape(low)}-{re.escape(high)}"
                        case 1:
                            name = rng.choice(list(CLASSES))
                            inside, inside_regex = inside + f"[:{name}:]", inside_regex + CLASSES[name]
                        case 2:
                            c = rng.choice("\\]a-*!")
                            inside, inside_regex = inside + "\\" + c, inside_regex + re.escape(c)
                        case _:
                            c = rng.choice("abx.")
                            inside, inside_regex = inside + c, inside_regex + re.escape(c)
                pattern += "[" + "!" * negated + inside + "]"
                regex   += "[" + "^/" * negated + inside_regex + "]"
            case 4 if depth < 2:
                options = [glob(depth + 1) for _ in range(rng.randint(1, 3))]
                pattern += "{" + ",".join(p for p, _ in options) + "}"
                regex   += "(?:" + "|".join(r for _, r in options) + ")"
            case 5:
                c = rng.choice("*?[]{}\\ab")
                pattern, regex = pattern + "\\" + c, regex + re.escape(c)
            case _:
                c = rng.choice("abab.-é")
                pattern, regex = pattern + c, regex + re.escape(c)
    return pattern, regex


def rule():
    """A pattern for a path relative to the root of the filesystem, and a regular expression for
    paths in which each name has a slash before it."""
    patterns, regex = [], ""
    for _ in range(rng.randint(1, 3)):
        if rng.random() < 0.2:
            patterns, regex = patterns + ["**"], regex + "(?:/[^/]+)*"
            continue
        pattern, one = glob()
        if pattern in ("", ".", "..") or set(pattern) == {"*"}:
            continue
        patterns, regex = patterns + [pattern], regex + f"/{one}(?=/|$)"
    return "/".join(patterns), regex


def rule_matches(regex, names):
    return bool(re.match(regex.encode() + b"(?=/|$)", "".join("/" + name for name in names).encode()))


def names_for_rules(pattern):
    """Names which are likely to match."""
    names = []
    for part in pattern.split("/"):
        name = re.sub(r"\[[^]]*\]+|\{|\}|\\|,", lambda _: rng.choice(["a", "", "b", "x"]), part)
        name = re.sub(r"\*+", lambda _: word("ab.-", 0, 3), name).replace("?", rng.choice("ab.")).replace("[", "").replace("]", "")
        names.append(name or "a")
    if rng.random() < 0.3:
        names.append("ab")
    if rng.random() < 0.2:
        names.pop(0)
    if rng.random() < 0.1:
        names.insert(0, "a")
    return [n for n in names if n not in (".", "..")]


def sibling_paths():
    """Three long paths that share some of their parts."""
    parts = [word("abcdefgh", 1, 9) + rng.choice(["", " ", "-", "_", "é", "日本"]) + word("abc-_ ", 0, 5) for _ in range(rng.randint(1, 7))]
    result = []
    for _ in range(3):
        mine = [word("abcdefgh -_", 1, 9) if rng.random() < 0.3 else part for part in parts]
        if rng.random() < 0.2:
            mine.insert(rng.randint(0, len(mine)), word("xyz", 1, 5))
        result.append("/" + "/".join(mine))
    return result


def inputs():
    """Yields fields for probe.d, and what the right result is if that is known."""
    for _ in range(count):
        yield ["size", rng.randint(0, 2000), rng.choice([number(), 2 * 10**12, 0]), rng.randint(1, 100_000)], None
        yield ["size", 1, rng.choice([1, 10, 100, 999, 1000]) * 10 ** rng.randint(0, 15), 1], None
        yield ["duration", rng.choice([number(), rng.randint(0, 10**9), 60 * 10**9]), rng.randint(1, 1000)], None
        size = rng.choice(["{}", "{}.{}", ".{}", "{}.", "x{}"]).format(rng.randint(0, 9999), rng.randint(0, 99))
        yield ["parse_size", hexed(size + rng.choice(["", "k", "M", "GB", "tib", "PiB", "B", "ib", "x", "kk", " k", "Q"]) + rng.choice(["", " "]))], None
        words = [f"{rng.choice([rng.randint(0, 99), round(rng.random() * 50, 2)])}{rng.choice(['', ' '])}"
                 + rng.choice("ns nsec hns us µsec ms msecs s seconds Sec m mins minute h hours d day w weeks - x".split() + [""])
                 for _ in range(rng.randint(0, 3))]
        yield ["parse_duration", hexed(rng.choice([" ", ", ", " and "]).join(words))], None
        yield ["normalize", hexed(rng.choice(["./", "/", "//"]) + "/".join(rng.choices(["a", "b", "..", "..", ".", "", "c.d"], k=rng.randint(0, 7))))], None
        pattern, regex = rule()
        names = names_for_rules(pattern)
        yield ["rule", hexed(pattern), hexed("/".join(names))], str(rule_matches(regex, names)).lower()
        rules = ",".join(rng.choice("pi") + hexed("/".join(rng.choices(["a", "b", "ab", "*", "a*", "?b"], k=rng.randint(1, 2)))) for _ in range(rng.choice([0, 0, 1, 2])))
        yield ["choose", rules, ",".join(hexed(path()) for _ in range(rng.randint(1, 5)))], None
        yield ["compare", hexed(path()), hexed(path())], None
        yield ["print", hexed(path())], None
        current, above, below = sibling_paths()
        yield ["abbreviate", hexed(current), rng.choice(["-", hexed(above)]), rng.choice(["-", hexed(below), hexed(below)]), rng.randint(0, len(current) + 3)], None
        total = rng.choice([number(), 2**60 + 1, 2**63 + 1, 2**51, 2**51 - 1, 10**12])
        yield ["sector", total, rng.choice([0, total - 1, rng.randrange(total)])], None
        yield ["positions", rng.getrandbits(32), total], None
        # How many items have 0, 1, 2, ... samples
        most = rng.choice([3, 30, 100, 100, 1000]) if rng.random() < 0.3 else 30
        with_samples = [rng.choice([0, rng.randint(0, 3), rng.randint(0, most), rng.randint(0, most)]) for _ in range(6)] + [0] * rng.choice([0, 0, 50, 95]) + [rng.randint(0, 9)]
        total = rng.randint(1, 100)
        yield ["undiscovered", ",".join(map(str, with_samples)), rng.randint(0, total), total], None


out.mkdir(parents=True, exist_ok=True)
rows = list(inputs())
with open(out / "inputs", "w") as f:
    f.writelines("\t".join(map(str, fields)) + "\n" for fields, _ in rows)

flags = subprocess.run("nix develop -c dub describe --data=import-paths,versions --data-list".split(), cwd=here.parent, stdout=subprocess.PIPE, text=True, check=True).stdout.split()
subprocess.run(["nix", "develop", str(here.parent), "-c", "dmd", "-O", "-i", "-i=-deimos", f"-of={out}/probe", f"-od={out}", str(here / "probe.d"),
                *(f"-I{f}" if f.startswith("/") else f"-version={f}" for f in flags), "-L-lncursesw", "-L-lz"], check=True)
with open(out / "inputs") as stdin, open(out / "d", "w") as stdout, open(out / "stderr", "w") as stderr:
    subprocess.run([str(out / "probe")], stdin=stdin, stdout=stdout, stderr=stderr, check=True)
results = (out / "d").read_text().splitlines()
assert len(results) == len(rows), (len(results), len(rows))
with open(out / "results", "w") as f:
    f.writelines("\t".join([*map(str, fields), result, right or "-"]) + "\n" for (fields, right), result in zip(rows, results))
sys.exit(subprocess.run(["cargo", "test", "--release", "probe", "--", "--ignored", "--nocapture"], cwd=here.parent, env=os.environ | {"PROBE_RESULTS": str(out / "results")}).returncode)
