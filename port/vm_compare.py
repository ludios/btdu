# The end of the test script that vm.nix makes from ci/tests/test_script.py

import difflib

compared = []


def compare_programs():
    """Compare both programs on the btrfs filesystem whose top-level subvolume is mounted now, if there is one."""
    path = machine.execute("findmnt -nro TARGET -t btrfs -O subvolid=5 | grep '^/mnt/' | head -1")[1].strip()
    if not path:
        return
    machine.succeed("sync")
    options_list = ["", "--expert", "--physical", "--physical --expert"]
    for seed, options in enumerate(options_list):
        for attempt in range(3):
            # With one worker, the seed decides which samples are taken
            for name, program in PROGRAMS.items():
                machine.succeed(f"timeout 60 {program} --headless --wait-for-subprocesses -j1 --seed={seed} {options} "
                                f"--max-samples=3000 --export=/tmp/{name}.btdu {path} >&2")
            status, output = machine.execute(f"{COMPARE} /tmp/d.btdu /tmp/rust.btdu")
            if status == 0:
                break
            # btrfs can still be busy with something, such as a deleted subvolume
            print(f"  attempt {attempt}: {output}")
            time.sleep(2)
        assert status == 0, f"different samples in {path} with {options!r}: {output}"
        print(f"  same samples with {options!r}: {output.strip()}")

    for options in ("", "--expert --physical"):
        for attempt in range(3):
            sessions = {name: play(program, f"-j1 {options} --max-samples=2000 {path}") for name, program in PROGRAMS.items()}
            if sessions["d"] == sessions["rust"]:
                break
            time.sleep(2)
        for key, a, b in zip(["(start)", *KEYS], sessions["d"], sessions["rust"]):
            assert a == b, f"different screens after {key} with {options!r}:\n" + "\n".join(
                difflib.unified_diff(a.split("\n"), b.split("\n"), "D", "Rust", lineterm=""))
    print("  same screens")
    compared.append(path)


KEYS = ["i", "Down", "q", "Enter", "Enter", "i", "End", "q", "s", "Enter", "Left", "O", "q"]


def play(program, options):
    """Start a program that samples up to a limit, and press KEYS.

    Returns:
        The screens, without some known differences
    """
    machine.execute(f"tmux kill-session -t {SESSION}")
    machine.succeed(f"tmux new-session -d -s {SESSION} -x 130 -y 45 '{program} {options}'")
    wait_for_text("[PAUSED]")
    screens = []
    for key in [None, *KEYS]:
        if key:
            press(key)
        time.sleep(0.3)
        screen = machine.succeed(f"tmux capture-pane -p -t {SESSION}")
        screen = re.sub(r"query duration: [0-9.]+ seconds", "query duration: X", screen)
        # The D program draws the darkest shade, and not the lightest, for data where only known groups were sampled
        screen = screen.replace("░", "█")
        screens.append(screen)
    machine.succeed(f"tmux kill-session -t {SESSION}")
    return screens


def compare_more():
    """Compare on filesystems that the other tests don't make, or that they unmount themselves."""
    for options in ("--mixed /dev/vdb", "-b 512M /dev/vdb", "-d raid0 -m raid1 /dev/vdb /dev/vdc",
                    "-d raid1 -m raid1 /dev/vdb /dev/vdc", "-d raid5 -m raid1 /dev/vdb /dev/vdc", "-d raid10 -m raid10 /dev/vdb /dev/vdc",
                    "-d dup /dev/vdb"):
        cleanup_btrfs()
        print(f"mkfs.btrfs {options}...")
        machine.succeed(f"mkfs.btrfs -f {options}")
        machine.succeed("mount --mkdir /dev/vdb /mnt/btrfs")
        create_test_files()
        create_subvolumes_and_snapshots()
        machine.succeed("btrfs subvolume create /mnt/btrfs/snapshot1/nested",
                        "cp --reflink=always /mnt/btrfs/dir2/file3.dat /mnt/btrfs/snapshot1/nested/clone",
                        "ln /mnt/btrfs/dir1/file1.dat /mnt/btrfs/dir1/hardlink",
                        # Only a part of the extent is still in use
                        "dd if=/dev/urandom of=/mnt/btrfs/dir1/file1.dat bs=1M count=5 seek=3 conv=notrunc",
                        "sync")
        compare_programs()

    print("a deleted file and a deleted subvolume that are still open...")
    machine.succeed("systemd-run --unit=holder sh -c 'exec sleep 600 < /mnt/btrfs/dir2/file3.dat 3< /mnt/btrfs/subvol1/data.dat'")
    time.sleep(1)
    machine.succeed("rm /mnt/btrfs/dir2/file3.dat /mnt/btrfs/snapshot1/nested/clone",
                    "btrfs subvolume delete /mnt/btrfs/subvol1", "sync")
    compare_programs()
    machine.succeed("systemctl stop holder")


def measure():
    """Print how many samples both programs take in 10 seconds, and how much memory the main process needs."""
    for name, program in [*PROGRAMS.items()] * 2:
        output = machine.succeed(f"{TIME} -f '%M KiB' {program} --headless -j2 --max-time=10s /mnt/btrfs 2>&1 >/dev/null")
        print(f"  {name}:", " ".join(output.split()))


main()
compare_more()
measure()
print(f"compared {len(compared)} filesystems")
