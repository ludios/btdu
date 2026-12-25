#!/usr/bin/env python3
"""Compares the screens of two btdu programs, key by key, on imported .btdu files.

usage: screens.py REFERENCE NEW [FIRST_SEED COUNT [KEYS_PER_SESSION]]
       screens.py REFERENCE NEW --keys FILE.btdu [WIDTHxHEIGHT] [--compare=BASE ...] -- KEY...

The first form plays the sequences in SCRIPTS, and then COUNT sessions of random keys. A session ends at the first
screen (text, colors, whether the cursor is visible) that differs, or with a comparison of the files that were
exported. The second form plays the given keys, for example to repeat a failure. For that, the files of sessions that
differ are kept.
Both programs run in a private tmux server, in an empty directory, without access to a clipboard.
Exits with status 1 if anything differs.
"""
import concurrent.futures
import os
import pathlib
import random
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

import compare

HERE = pathlib.Path(__file__).parent
SIZES = [(80, 24), (120, 40), (52, 13), (200, 60), (100, 30), (40, 17), (81, 24)]

# What the programs use of "Select Graphic Rendition"; another number is an error
STYLES = {"1": "b", "2": "d", "7": "r"}

# Names are tmux's. The number is how often random sessions use the key.
KEYS = {
    "Down": 14, "Up": 7, "Right": 12, "Left": 6, "j": 2, "k": 2, "l": 2, "h": 2, "<": 1, "Enter": 3,
    "PageDown": 3, "PageUp": 2, "Home": 2, "End": 2, "i": 8, "Tab": 2, "?": 2, "F1": 1, "Escape": 4, "q": 1,
    "n": 2, "s": 2, "T": 2, "c": 2, "m": 5, "t": 2, "g": 3, "Space": 7, "*": 2, "M": 4, "P": 3, "I": 3,
    "d": 3, "D": 2, "Y": 2, "y": 2, "p": 1, "R": 1, "C-l": 1, "x": 1, "O": 1,
}
# Keys that the Rust program doesn't have yet, and R, because the error that it shows has other words
MISSING = os.environ.get("MISSING", "d D Y R").split()
KEYS = {key: weight for key, weight in KEYS.items() if key not in MISSING}

# Sequences that random keys rarely make. "=60x20" resizes the terminal; "'text" types it.
SCRIPTS = [
    "Right Right i ? PageDown PageDown End Home Down q i Escape q",
    "Right Right Right Space Down Space Down Space M Down Space Down Enter i i Left Left M d Escape Left q",
    "Right Right Right i P I P Left Down P Down I i Left Left",
    "=60x20 Right Right =200x50 Down i =40x10 Down Down =120x40 i =20x5 =100x30",
    "O q O x j 'out.json Enter O b 'out.btdu Enter O 'd 'out.du Enter O h 'out.txt Enter O j 'out.json Enter 'n",
    "Right Right Right End Home n n s s T T c c t m m m m g g g g g Tab Down Tab",
    "* M * M Left Space M D n D Y Escape q",
    "Space M Space Space Space Space Space Space Space Space Space Space P I y Space * i Enter Escape Left M",
    "O j 'a Enter O b 'a Enter n O b 'a Enter y O j C-d O h '/none/a Enter x O 'd Enter C-l",
]


def tmux(server, *args):
    return subprocess.run(["tmux", "-L", server, *args], capture_output=True, check=True).stdout


def normal_lines(captured):
    """The lines of a screen, without differences that nobody can see: where the escape sequences are, whether a blank
    is bold or dim, and blanks at the end of a line. Also without the accent in "e\\u0301", which the D program loses when
    a part of a path starts with it, and without the messages about files, which have other words. {b}, {d} and {r} mean
    bold, dim and reversed text, {} normal text."""
    lines = []
    style = set()
    for line in captured.replace("\u0301", "").split("\n"):
        cells = []
        for part in re.findall(r"\x1b\[[0-9;]*m|.", line):
            if part[0] == "\x1b":
                for code in part[2:-1].split(";"):
                    if code in ("", "0"):
                        style = set()
                    else:
                        style = style | {STYLES[code]}
            else:
                cells.append((part, "".join(sorted(style & {"r"} if part == " " else style))))
        while cells and cells[-1] == (" ", ""):
            cells.pop()
        out = ""
        last = ""
        for character, attributes in cells:
            if attributes != last:
                out += "{" + attributes + "}"
                last = attributes
            out += character
        lines.append(re.sub("^(Export failed): .*", r"\1", out))
    return lines


class Screen:
    """One btdu in a tmux session."""

    def __init__(self, server, name, command, size, directory):
        self.server = server
        self.name = name
        env = ["env", "-i", "PATH=" + os.environ["PATH"], "TERM=tmux-256color", "LANG=C.UTF-8", "HOME=" + directory,
               "ESCDELAY=20"]  # ncurses would wait for a second after Escape
        inside = shlex.join(env + command) + "; echo EXIT:$?; exec sleep 1000"
        tmux(server, "new-session", "-d", "-s", name, "-x", str(size[0]), "-y", str(size[1]), "-c", directory, inside)

    def send(self, key):
        if key.startswith("="):
            width, height = key[1:].split("x")
            tmux(self.server, "resize-window", "-t", self.name, "-x", width, "-y", height)
        elif key.startswith("'"):
            tmux(self.server, "send-keys", "-t", self.name, "-l", key[1:])
        else:
            tmux(self.server, "send-keys", "-t", self.name, key)

    def capture(self):
        """Returns: the lines with their attributes, and a line about the cursor."""
        out = tmux(self.server, "capture-pane", "-e", "-p", "-t", self.name, ";",
                   "display", "-p", "-t", self.name, "cursor #{cursor_flag}")
        return normal_lines(out.decode(errors="replace"))


def wait_until_equal(screens, first_wait, patience):
    """Returns: the captures, once they are equal and not empty, or `patience` seconds have passed."""
    time.sleep(first_wait)
    end = time.monotonic() + patience
    while True:
        captures = [s.capture() for s in screens]
        if captures[0] == captures[1] and any(captures[0][:-2]) or time.monotonic() > end:
            return captures
        time.sleep(0.05)


def play(server, name, programs, args, size, keys, patience=1.0):
    """Returns: (a description of the first difference or None, how many screens were compared, the last screen)."""
    with tempfile.TemporaryDirectory(prefix="btdu-screens.") as d:
        screens = []
        for i, program in enumerate(programs):
            directory = f"{d}/{i}"
            os.mkdir(directory)
            screens.append(Screen(server, f"{name}-{i}", [program, "--import", *args], size, directory))
        try:
            count = 0
            for i in range(len(keys) + 1):
                if i:
                    for s in screens:
                        s.send(keys[i - 1])
                # Both programs wait for the rest of a key after Escape
                first_wait = 0.4 if i == 0 else 0.12 if keys[i - 1] == "Escape" else 0.05
                captures = wait_until_equal(screens, first_wait, patience if i else 10)
                count += 1
                if captures[0] != captures[1]:
                    lines = [f"  line {n + 1}\n    reference: {a!r}\n    new:       {b!r}"
                             for n, (a, b) in enumerate(zip(*captures)) if a != b]
                    where = f"after key {i} of {len(keys)} ({keys[i - 1]})" if i else "on the first screen"
                    return "\n".join([
                        f"{where}, {len(lines)} lines differ", *lines[:3],
                        f"  repeat with: --keys {args[-1]} {size[0]}x{size[1]} {' '.join(args[:-1])} -- {shlex.join(keys[:i])}",
                    ]), count, captures
                if "EXIT:" in "".join(captures[0]):
                    break
            # Maybe both programs still showed the screens before the last key
            time.sleep(0.3)
            if screens[0].capture() != screens[1].capture():
                return f"after the last of the keys {shlex.join(keys)}", count, [s.capture() for s in screens]
            files = [{p.name: compare.normal_file(p.read_bytes()) for p in pathlib.Path(d, str(i)).iterdir()}
                     for i in range(2)]
            if files[0] != files[1]:
                return f"exports differ: {compare.difference(*files)}\n  the keys: {shlex.join(keys)}", count, captures
            return None, count, captures
        finally:
            if "QUIT" in os.environ:  # end btdu normally; see coverage.sh
                for key in ["n", "Escape", "Escape", "Escape", "q", "q", "q"]:
                    for s in screens:
                        s.send(key)
                time.sleep(1)
            for s in screens:
                tmux(server, "kill-session", "-t", s.name)


def main(reference, new, *rest):
    programs = [os.path.abspath(reference), os.path.abspath(new)]
    server = f"btdu-screens-{os.getpid()}"
    try:
        tmux(server, "-f", "/dev/null", "new-session", "-d", "-s", "keep", "sleep 100000")
        tmux(server, "set", "-g", "escape-time", "0")
        if rest and rest[0] == "--keys":
            split = rest.index("--")
            options, keys = list(rest[2:split]), list(rest[split + 1:])
            size = tuple(map(int, options.pop(0).split("x"))) if options and options[0][0].isdigit() else (80, 24)
            found, count, captures = play(server, "one", programs, options + [os.path.abspath(rest[1])], size, keys, patience=4)
            for capture in captures if found else captures[:1]:
                print("\n".join(capture))
            print(found or f"{count} screens are the same")
            return bool(found)

        first, count, length = (int(x) for x in (*rest, *("1", "40", "60")[len(rest):]))
        with tempfile.TemporaryDirectory(prefix="btdu-screens-files.") as d, \
                concurrent.futures.ThreadPoolExecutor(12) as pool:
            def session(seed, script):
                rng = random.Random(f"keys {seed}")
                file, base = f"{d}/{seed}.btdu", f"{d}/{seed}-base.btdu"
                options = [f"groups={rng.choice([2, 30, 400])}", f"marks={rng.choice([0, 6])}",
                           f"physical={int(rng.random() < 0.3)}"]
                subprocess.run([sys.executable, HERE / "gen.py", str(seed), file, *options], check=True)
                args = ["--expert"] * (rng.random() < 0.4)
                if rng.random() < 0.3:
                    subprocess.run([sys.executable, HERE / "gen.py", str(seed + 10**6), base, *options,
                                    f"baseline_of={seed}"], check=True)
                    args.append("--compare=" + base)
                size = rng.choice(SIZES)
                keys = script.split() if script else \
                    ["Right"] * rng.randint(0, 4) + rng.choices(list(KEYS), KEYS.values(), k=length)
                found, screens, _ = play(server, f"s{seed}", programs, [*args, file], size, keys)
                if found:
                    # Rule out that a program was only slow
                    found, _, _ = play(server, f"r{seed}", programs, [*args, file], size, keys, patience=4)
                if found:
                    kept = f"{tempfile.gettempdir()}/btdu-screens-kept"
                    shutil.copytree(d, kept, dirs_exist_ok=True, ignore=lambda _, names: [n for n in names if str(seed) not in n])
                    found = f"seed {seed} ({' '.join(options)}): {found}".replace(d, kept)
                return found, screens

            jobs = [pool.submit(session, 1000 + i, script) for i, script in enumerate(SCRIPTS)
                    if not set(MISSING) & set(script.split())]
            jobs += [pool.submit(session, 10000 + seed, None) for seed in range(first, first + count)]
            results = [j.result() for j in jobs]
        failures = [found for found, _ in results if found]
        for found in failures[:8]:
            print(found)
        print(f"{sum(n for _, n in results)} screens compared in {len(jobs)} sessions, {len(failures)} sessions differ")
        return bool(failures)
    finally:
        subprocess.run(["tmux", "-L", server, "kill-server"], capture_output=True)


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
