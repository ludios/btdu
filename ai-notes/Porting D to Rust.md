# Porting D to Rust

Research from 2026-12-25: what other people's D → Rust ports and agent-driven Rust ports teach us, and what that means for btdu. Third-party claims are what their authors wrote; nobody here reproduced them.

**Nobody seems to have published a reusable prompt or skill for D → Rust.** Only single ports have agent files, listed below. The searches covered GitHub repositories, code and commits, plus the web. The ready-made skills cover C, C++, Go, Java, Python and TypeScript. The C++ ones and Bun's Zig guide are the closest to D.

## D → Rust ports

| Project | Result | Lesson |
|---|---|---|
| [laurent79/onedrive-rs](https://github.com/laurent79/onedrive-rs/blob/4b9b6042252f891aa57cedb3f833deef6107061d/CLAUDE.md) (from abraunegg/onedrive, ~43k lines of D; Claude Opus 5.5) | Its author reports a working client; a redesign, not a transliteration | The best D example. Its CLAUDE.md (in French) has a section "Faits extraits du client D": facts with D file and line, the exact SQL schema, and each deliberate difference. Rule: always check what the D client does before inventing a special case. It kept D's database schema, then checked the port with a dry run on a copy of a real D database: the port didn't find anything to do. |
| [kacperj/Parsec47](https://github.com/kacperj/Parsec47/commits/b9c06eef38197cb6db67cf94ca72c7d9a1171de0) (game) | Finished in about 3 months; the D is gone | Incremental, over `extern "C"`: first modernize the D and its build, then port leaf modules (sound, pad), then state, then rendering, then the entry point. Its CLAUDE.md from [during the port](https://github.com/kacperj/Parsec47/blob/b2c0e79903be088ce916b29c38705f4c1df5d2ed/CLAUDE.md) covers only the mixed build. The boundary left marks: `#[no_mangle] extern "C"` on internal functions, and parsers kept as `*mut c_void`. |
| [llxlr/silq-rs](https://github.com/llxlr/silq-rs/blob/d743527e7298def8cbe078dbe88e66a985edc81b/.claude/CLAUDE.md) (compiler, ~55k lines of D; Claude) | Mostly a shell | A warning. The first commit reported "10/10 tests passing" with 5,657 lines of Rust. Its own notes later say that the interpreter handles 17 of 35 expression kinds, and that type inference and reversal are missing or stubs. The tests were new ones, not comparisons with the D program. |
| [mwarning/titanion-rust](https://github.com/mwarning/titanion-rust) (game, 2017, by hand) | Abandoned | Translated line by line; "add lots of lifetime parameters", then stopped by the borrow checker. Decide who owns what before translating code full of pointers. |

Not conversions, so less useful: tilix-rust/tilix, yatoub/Rutile and IllyaYalovyy/rttx (new GTK4 terminals modelled on Tilix), Inochi2D/inox2d. arnodb/torus_trooper_rs is a rewrite by hand without agent files.

## Best material from other languages

- **Bun, Zig → Rust** (535k lines). Its docs and prompts are no longer on `main`:
	- [docs/PORTING.md](https://github.com/oven-sh/bun/blob/eeb4d9fdf6e9a7bdd45388d7f3a03dcf570839ad/docs/PORTING.md): ground rules, then tables of idiom → idiom. `docs/LIFETIMES.tsv` beside it gives each pointer field an ownership class, a Rust type, and evidence.
	- [.claude/workflows/](https://github.com/oven-sh/bun/tree/23427dbc12fdcff30c23a96a3d6a66d62fdc091d/.claude/workflows): the real prompts. Start with `phase-a-port`, `lifetime-classify`, `phase-e-proper-port` (a good list of banned shortcuts) and `phase-h-main-parity` (finds upstream fixes that the port lacks).
	- [Author's post](https://bun.com/blog/bun-in-rust) and an [independent critique](https://gist.github.com/michaellady/7d552137fb1e37ab9bf637e450016c25) (`LESSONS_LEARNED.md`, `ZIG_RUST_DIVERGENCE_AUDIT.md`).
- [FaridMahmudlu/port-to-rust](https://github.com/FaridMahmudlu/port-to-rust/tree/c5fc3cd7e4a55a794cf9c05a49d0028ad8f6e04b/skills/port-to-rust): read `references/semantic-pitfalls.md` and `references/testing-equivalence.md`. Has a script that compares two programs' output.
- [rewrite-rs/skills](https://github.com/rewrite-rs/skills/tree/3401e9684565e101c8da6c196f66c01160f77c9a/skills/porting/port-to-rust): read `PARITY-CONTRACT.md` and `ANTIPATTERNS.md`.

Rules worth taking from them:

1. Write down what must stay the same and which differences are acceptable, before writing Rust.
2. The original program is the oracle. Expected values come from running it, never from reading it. Bun's last phase only had to pass the existing test suite, and the critique lists that as a gap.
3. Decide ownership for each pointer field first, as data with evidence, not file by file during translation.
4. Don't fix bugs or improve behavior in a porting commit. List them for later.
5. The reviewer gets the D, the Rust and the rules, but not the implementer's reasoning, and assumes that the code is wrong.
6. Ban shortcuts by name (`todo!()`, stubs, swallowed errors, long comments that excuse a workaround), and check for them with `rg`. A rule that no tool checks fades during a long port.
7. Report how many inputs were compared, not only "pass". Inject a few likely bugs to prove that the comparison catches them.

Where they disagree:

- **Mirror the original's structure?** Bun and port-to-rust say yes, for side-by-side review; rewrite-rs says that a mirrored structure is a design failure. Suggestion for btdu: mirror the leaf modules, and redesign `paths.d` and `state.d` up front.
- **How many comparison inputs?** port-to-rust wants millions (in its author's benchmark, the original test suites caught 18 of 56 injected bugs, and comparison caught all 56); rewrite-rs says that tens are enough. Suggestion for btdu: generated inputs for pure code (`binexp.d`, `parseSize`, `humanSize`, globs), and tens of real exports for the whole program.

## btdu: how to compare the two programs

Importing a saved export doesn't need root or btrfs. Build the D version once from a pinned commit, and run both programs over the same exports. Compare stdout, stderr and the exit status as well as the files. Real exports contain private file names, so commit only synthetic ones. What each command tests:

- `btdu --import --headless --export=OUT.json IN`: the tree and its sums. Add `--expert` for a `.btdu` input.
- `btdu --import --headless --export=OUT.btdu IN.btdu`: the binary writer. A JSON import can't be exported as `.btdu`. Also let the D program read what Rust wrote; otherwise a writer and reader that share a mistake pass.
- `btdu --import --headless [--compare=BASE] IN`, without `--export` or `--du`: the text output, the only headless one that shows differences from the baseline. `--export=OUT.txt` writes the same to a file. With `--export=OUT.json`, a port with broken differences passes.
- `btdu --import --headless --compare=BASE.btdu --export=OUT.btdu IN.btdu`, with a file name that only `BASE.btdu` has: `OUT.btdu` must not contain that name. This command never lists a directory, so also check in a unit test that listing one with `--compare` doesn't change the JSON export. D fails both, and the port differs on purpose: see [Data model for the Rust port.md](Data%20model%20for%20the%20Rust%20port.md), which has all such differences in how data is stored.
- `--export-seen-as`: only with a `.btdu` input that has shared extents, because a JSON import drops `seenAs`.
- `--du`, also with `BTDU_BLOCK_SIZE=1`.
- Old formats: a version 1 `.btdu` file, and JSON without `physical` and `fsid`.

Live sampling can be compared too, in the VM: on a filesystem that nothing is writing to, `-j1 --seed=S --max-samples=N` should take the same samples in both programs, and only the durations should differ. (From reading the code; `test_binary_round_trip_accuracy` already compares the sample counts of two live runs. The "20-40%" variance in the comment in `test_seed_reproducibility` is out of date since 3190289d94d7, which made `--max-samples` exact.) [Tricky areas for a Rust port.md](Tricky%20areas%20for%20a%20Rust%20port.md) has the expected seeds and positions, and what to ignore when comparing exports. `ci/tests/test_script.py` can test the Rust version too, if `flake.nix` passes that to the VM instead of `btduDebug`; its seed test would pass even if `--seed` did nothing.

## btdu: D behavior that a port can silently change

Checked in this repository's source:

- **Random samples.** `Random` is MT19937 with a `uint` seed. `uniform(0, totalSize)` draws two 32-bit values (the high half first), takes the remainder, and retries if the value is in the incomplete last bucket (Phobos v2.111.0, `std/random.d`). `runstate.d` draws one seed per worker. To keep the meaning of `--seed`, reimplement exactly this; the `rand` crate's range sampling differs.
- **`real` is 80-bit on x86-64, and Rust doesn't have that type.** (The static builds already differ among themselves: it is 128-bit on AArch64 and 64-bit on armv6l.) Used in `state.d`, `impexp.d`, `common.d`, `runstate.d` and `browser.d`. With `f64`, sizes halfway between two printed values can round the other way (`humanSize(1_002_500)` gives `1.003 MB` with `real`, and would give `1.002 MB`; the unittests don't have such a size), `--du` differs for large totals (2^53+1 bytes in one sample gives one block less), `--min-resolution=4.1M` becomes slightly less than 4100000, and small differences between huge totals vanish in `--compare`. `u128` avoids most of this, but not the first: `real` rounds such sizes up only half of the time, so accept a different last digit there. In `sampleIndexToSector`, exact arithmetic moves a few extreme positions to the sector before; accept that.
- **Unstable sort.** Phobos `sort` is unstable by default. The two `children.sort!` calls in `impexp.d` don't break ties, so equal sizes can come out in another order. Add a tie-break by name, or list this as an acceptable difference. `compareItems` in `browser.d` breaks ties by name, which still leaves ties in the view of marked items, where the items come from different directories.
- **Asserts.** The packages that users run (`nix build`, and the static builds) are release builds, which removes D's asserts, except `assert(false)` and `assert(0)`: those still stop the program, so they become `unreachable!()`, never `debug_assert!`. Choose `assert!` or `debug_assert!` for the others: 65 outside the unittests. `debug(check)` could become a cargo feature.
- **File names are bytes.** The D uses `const(char)[]` without validating UTF-8 when it reads them. Use `Vec<u8>` / `&[u8]`, not `String`. Pin down with a test what the JSON export does with invalid UTF-8.
- **Messages borrow from the read buffer.** `deserialize` in `proto.d` returns slices into `buf`, so the Rust messages need a lifetime, or must copy. `serialize` also writes structs as raw memory, including padding, and `deserialize` reads fields at unaligned addresses, because names of any length can come before them. Both are undefined behavior if done the same way in Rust. Both ends are the same binary, so the wire format may change.
- **The tree is raw pointers** (`parent`, `firstChild`, `nextSibling`, `SharingGroup*`) into allocators. The port uses typed `u32` ids into `Vec`s instead: see [Data model for the Rust port.md](Data%20model%20for%20the%20Rust%20port.md).
- **`-1` in a `ulong` doesn't always mean "none".** `Offset.logical` uses -1 for unallocated space and -2 for device slack (`proto.d`), and exports store those numbers. Use an enum there, and `Option` where -1 only means "none".
- **`InlineString!23`** is a 24-byte union: up to 23 bytes inline, otherwise a slice. Memory per node matters here, so assert `size_of` for the node types at compile time.

General D knowledge, not checked against this code:

- Integer addition, subtraction and multiplication wrap in every build; Rust panics on overflow in debug builds. Mixed signed and unsigned comparisons convert silently (`-1 > 0u`).
- `~=` may or may not move an array, so two slices may or may not still share memory afterwards.
- Floats start as NaN, not 0. `%s` on a float prints like `%g`, unlike Rust's `{}`.
- Float → integer casts saturate in Rust but not in D.
- Module-level variables are thread-local unless marked `shared` or `__gshared`.

`ARCHITECTURE.md` gives the garbage collector as the main reason for subprocesses instead of threads. The port removes that reason, but not the second one: exiting at once while an ioctl is stuck. Keep the subprocesses during the port, and reconsider them afterwards.

## Prompt to start from

Adapted from Bun's `phase-a-port` and `phase-e-proper-port`; not tried yet.

	Port source/btdu/PATH.d to Rust.
	1. Read `ai-notes/Porting D to Rust.md`, then all of PATH.d and its unittests. Follow the decisions in `ai-notes/Data model for the Rust port.md`; if one is missing, do what the D program does, and write the question into `ai-notes/Plan for the Rust port.md`.
	2. List the observable behavior first, including errors, ordering, ties, empty input and non-UTF-8 names. Cite D file:line for each.
	3. Port the unittests, then the code. Observable behavior stays the same, bugs included, except for the differences that the notes accept: list bugs, don't fix them.
	4. Forbidden: todo!(), stubs, swallowed errors, `unsafe` to satisfy the borrow checker, `clone()` that is there only to make it compile, and String for file names. If a workaround needs a paragraph to justify it, the code is wrong.
	5. Compare with the D program. Report the number of inputs compared, the number of differences, and everything you didn't port.

	Reviewer (gets the D, the Rust and these notes, but not the implementer's explanation):
	Assume that the port is wrong. For each finding, cite the D line, the Rust line, and an input for which they differ, or a measurement if the problem is memory or speed. Also look for D code that has no counterpart in the Rust.
