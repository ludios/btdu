#!/usr/bin/env python3
"""Compares what two btdu programs print and export for the same .btdu files.

usage: compare.py REFERENCE NEW [FIRST_SEED COUNT [FILE.btdu ...]]

Makes COUNT files with gen.py, adds the given files, and runs every command in COMMANDS on each with both programs.
Also lets each program read the .btdu file that the other one wrote. Prints the first differences, and how many
comparisons it made. Exits with status 1 if anything differs.
"""
import concurrent.futures
import itertools
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
from btdufile import MAGIC, normal_form, read

HERE = pathlib.Path(__file__).parent

# IN: the file; BASE: another file for --compare; OUT: where to export to, compared by its extension
COMMANDS = [
    ["IN"],
    ["--expert", "IN"],
    ["--du", "IN"],
    ["--export=OUT.json", "IN"],
    ["--export=OUT.json", "--expert", "IN"],
    ["--export=OUT.json", "--export-seen-as", "IN"],
    ["--export=OUT.json", "--export-seen-as", "--expert", "IN"],
    ["--export=OUT.btdu", "IN"],
    ["--export=OUT.btdu", "--expert", "IN"],
    ["--export=OUT.du", "IN"],
    ["--export=OUT.txt", "IN"],
    ["--export=-", "--export-format=json", "IN"],
    ["--compare=BASE", "IN"],
    ["--compare=BASE", "--expert", "IN"],
    ["--compare=BASE", "--export=OUT.json", "IN"],
    ["--compare=BASE", "--export=OUT.btdu", "IN"],
]


def normal_json(data):
    """The tree in a JSON export, without the order of children and `seenAs`. Numbers keep their spelling."""
    def node(n):
        if "children" in n:
            n["children"] = sorted((node(child) for child in n["children"]), key=lambda c: c["name"])
        return n
    result = json.loads(data.decode("utf-8", "surrogateescape"), parse_int=str, parse_float=str)
    node(result["root"])
    return json.dumps(result, sort_keys=True, indent=1).split("\n")


def normal_tree(data):
    """The text output, with rows of equal size in the same directory sorted by name. A row is
    (depth, branch, sizes, label). The branch, which shows whether more rows follow, keeps its place. The D program
    draws it wrong with --compare, where it counts rows that it doesn't print."""
    header, rows = [], []
    for line in data.decode("utf-8", "surrogateescape").removesuffix("\n").split("\n"):
        width = re.match(r"( ?~? *[+-]?[0-9.]+ [ A-Z]{0,2}B   )*", line).end()
        found = re.compile("((?:│   |    )*)([├└])── ").match(line, width)
        if found:
            branch = "" if line[1] in "+-" else found[2]
            rows.append([len(found[1]) // 4, branch, line[:width], line[found.end():]])
        elif rows:  # a name with a line break
            rows[-1][3] += "\n" + line
        else:
            header.append(line)

    def size(row):
        """Returns: what decides the order of a row, without the sign of a change."""
        first_column = row[2][:12] or row[3].rpartition(" (~")[2]
        return first_column.replace("-", "+")

    def children(rows):
        """Returns: the normal form of the rows in one directory."""
        starts = [i for i, row in enumerate(rows) if row[0] == rows[0][0]] + [len(rows)]
        items = [(rows[a], children(rows[a + 1:b])) for a, b in zip(starts, starts[1:])]
        branches = [row[1] for row, below in items]
        items = [item for key, group in itertools.groupby(items, lambda item: size(item[0]))
                 for item in sorted(group, key=lambda item: item[0][3])]
        return [line for branch, (row, below) in zip(branches, items) for line in [(row[0], branch, *row[2:]), *below]]

    return header + children(rows)


def normal_file(data):
    """Returns: the file as a list of lines to compare."""
    if data.startswith(b"{"):
        return normal_json(data)
    if data.startswith(MAGIC):
        content, unused = normal_form(read(data))
        # The order of groups is the order of the import
        return [f"{key}: {value}" for key, value in content.items() if key != "groups"] + \
            [f"group: {group}" for group in content["groups"]]
    if "── ".encode() in data:
        return normal_tree(data)
    return data.split(b"\n")


def run(program, command, files, directory):
    """Run one command. Returns: a dict of everything to compare, as lists of lines."""
    args = [arg.replace("OUT", f"{directory}/OUT") for arg in command]
    args = [arg.replace("IN", files["IN"]) if arg == "IN" else arg.replace("=BASE", "=" + files["BASE"]) for arg in args]
    env = {k: v for k, v in os.environ.items() if not k.endswith(("BLOCK_SIZE", "BLOCKSIZE"))}
    env["BTDU_BLOCK_SIZE"] = str(files["block_size"])
    p = subprocess.run([program, "--headless", "--import", *args], capture_output=True, env=env, timeout=60)
    result = {
        "status": [p.returncode],
        "stderr": p.stderr.replace(str(directory).encode(), b"DIR").split(b"\n"),
        "stdout": normal_json(p.stdout) if "--export-format=json" in command and p.returncode == 0
                  else p.stdout.split(b"\n") if "--du" in command else normal_tree(p.stdout),
    }
    for path in sorted(pathlib.Path(directory).iterdir()):
        result[path.name] = normal_file(path.read_bytes())
    return result


def difference(a, b):
    """Returns: a description of the first difference, or None."""
    for key in sorted(a.keys() | b.keys()):
        x, y = a.get(key), b.get(key)
        if x == y:
            continue
        if x is None or y is None:
            return f"{key}: only one program wrote it"
        for i in range(max(len(x), len(y))):
            left = x[i] if i < len(x) else "(end)"
            right = y[i] if i < len(y) else "(end)"
            if left != right:
                return f"{key}, line {i + 1}:\n    reference: {str(left)[:600]}\n    new:       {str(right)[:600]}"
    return None


def compare_command(programs, files, command):
    """See job()."""
    with tempfile.TemporaryDirectory(prefix="btdu-compare.") as d:
        results = []
        for i, program in enumerate(programs):
            directory = pathlib.Path(d, str(i))
            directory.mkdir()
            results.append(run(program, command, files, directory))
            if results[i]["status"] != [0]:
                return f"{program} failed: {results[i]}"
        found = difference(*results)
        if found is None and any(arg.startswith("--export=OUT.btdu") for arg in command) and "OUT.btdu" in results[0]:
            # Let each program read what the other one wrote
            crossed = []
            for i, program in enumerate(programs):
                other = pathlib.Path(d, str(1 - i), "OUT.btdu")
                directory = pathlib.Path(d, f"crossed{i}")
                directory.mkdir()
                crossed.append(run(program, ["--export=OUT.json", "--expert", "IN"], files | {"IN": str(other)}, directory))
                if crossed[i]["status"] != [0]:
                    return f"{program} can't read the other's export: {crossed[i]}"
            found = difference(*crossed)
            found = found and "after reading the other's export: " + found
        return found


def job(programs, files, command):
    """Compares one command. Both programs must succeed.

    Args:
        programs: the paths of the two programs.
        files: what stands for IN and BASE in `command`, and the block size for du.
        command: an item of COMMANDS.
    Returns: a description of the first difference, or None.
    """
    try:
        return compare_command(programs, files, command)
    except Exception as e:  # such as a ValueError because a program wrote a file that can't be read
        return f"{type(e).__name__}: {e}"


def main(reference, new, first=1, count=60, *extra):
    first, count = int(first), int(count)
    with tempfile.TemporaryDirectory(prefix="btdu-compare.") as d, \
            concurrent.futures.ThreadPoolExecutor(max(4, os.cpu_count() // 2)) as pool:
        jobs = []

        def generate(seed):
            """Make an input and a baseline for it. Returns: the files of one case."""
            options = [f"groups={[1, 12, 90, 700][seed % 4]}", f"marks={seed % 3 * 4}", f"physical={seed % 5 // 4}"]
            if seed % 7 == 3:
                options.append("version=1")
            if seed % 11 == 5:
                options.append(f"size={[2**61 - 7, 1, 4096, 10**15][seed % 4]}")
            paths = {"IN": f"{d}/{seed}.btdu", "BASE": f"{d}/{seed}-base.btdu"}
            subprocess.run([sys.executable, HERE / "gen.py", str(seed), paths["IN"], *options], check=True)
            if seed % 9 == 2:
                options.append("physical=1")  # only one of the two files, for the warning about that
            subprocess.run([sys.executable, HERE / "gen.py", str(seed + 10**6), paths["BASE"], *options,
                            f"baseline_of={seed}"], check=True)
            return paths | {"block_size": [1024, 1, 512, 4096][seed % 4], "name": f"seed {seed} ({' '.join(options)})"}

        cases = list(pool.map(generate, range(first, first + count)))
        cases += [{"IN": f, "BASE": extra[i - 1], "block_size": 1024, "name": f} for i, f in enumerate(extra)]
        for case in cases:
            for command in COMMANDS:
                jobs.append((case, command, pool.submit(job, (reference, new), case, command)))
        failures = {}
        for case, command, future in jobs:
            found = future.result()
            if found:
                failures.setdefault(" ".join(command), []).append((case["name"], found))
    for command, found in failures.items():
        print(f"{len(found)} of {len(cases)} differ: {command}\n  {found[0][0]}: {found[0][1]}")
    print(f"{len(jobs)} commands compared on {len(cases)} files, {sum(map(len, failures.values()))} differ")
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
