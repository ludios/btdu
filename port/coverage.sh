#!/bin/sh
# Shows which lines of the D code the comparisons run.
# usage: coverage.sh DIR    DIR gets the build, the counts, and source/*.lst with the sums
set -e
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1" && cd "$1" && dir=$PWD
[ -x repo/btdu ] || {
	git clone -q --shared "$here/.." repo
	git -C repo apply "$here/reference.patch"
	(cd repo && nix develop "$here/.." -c dub build --build=cov > ../build.log 2>&1)
}
rm -rf counts && mkdir counts
# The runtime's own way of adding up counts crashes, so give each process a directory
cat > btdu <<END
#!/bin/sh
counts=\$(mktemp -d $dir/counts/XXXXXX)
$dir/repo/btdu "--DRT-covopt=srcpath:$dir/repo dstpath:\$counts" "\$@"
status=\$?
find \$counts -type f ! -name 'source-btdu-*' -delete
exit \$status
END
chmod +x btdu
python3 "$here/compare.py" ./btdu ./btdu 1 "${COUNT:-24}" &
QUIT=1 python3 "$here/screens.py" ./btdu ./btdu 1 "${COUNT:-24}" &
wait
python3 - <<'END'
import collections, os, pathlib, re
sums = collections.defaultdict(lambda: None)
for f in pathlib.Path("counts").glob("*/source-btdu-*.lst"):
    lines = f.read_text(errors="replace").splitlines()
    if not lines:  # the process was killed
        continue
    counts = [int(m[1]) if (m := re.match(r"\s*(\d+)\|", line)) else None for line in lines]
    name = re.sub(r".*source-btdu-", "", f.stem)
    if sums[name] is None or len(sums[name][0]) != len(counts):
        if sums[name] is not None: continue
        sums[name] = [counts, lines]
    else:
        sums[name][0] = [None if a is None else a + (b or 0) for a, b in zip(sums[name][0], counts)]
os.makedirs("source", exist_ok=True)
for name, (counts, lines) in sorted(sums.items()):
    code = [c for c in counts if c is not None]
    print(f"{name}: {sum(c > 0 for c in code)} of {len(code)} lines ran")
    with open(f"source/{name}.lst", "w") as out:
        for c, line in zip(counts, lines):
            out.write(f"{'' if c is None else c:>9}|{line.partition('|')[2]}\n")
END
