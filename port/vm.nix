# Compares the samples and the screens of the D and the Rust program on all filesystems that
# ci/tests/test_script.py makes, and on some more. `flake` is the flake of this repository, and
# `reference` that of the D program with reference.patch. To build and run it (see also AGENTS.md):
#   nix build --impure -o /tmp/DIR/driver --expr 'import ./port/vm.nix {
#     flake = builtins.getFlake "git+file:///THIS/REPOSITORY";
#     reference = builtins.getFlake "git+file:///THE/D/PROGRAM"; }'
#   cd /tmp/DIR && XDG_RUNTIME_DIR=/tmp/DIR ./driver/bin/nixos-test-driver
{ flake, reference, system ? "x86_64-linux" }:

let
  pkgs = flake.inputs.nixpkgs.legacyPackages.${system};
  btdu = flake.packages.${system}.btdu-rs;
  old = reference.packages.${system}.btdu;
in
(pkgs.testers.nixosTest {
  name = "btdu-compare";
  nodes.machine = {
    boot.supportedFilesystems = [ "btrfs" ];
    environment.systemPackages = [ btdu pkgs.tmux ];
    virtualisation = { emptyDiskImages = [ 1024 1024 ]; memorySize = 2048; cores = 4; };
  };
  skipTypeCheck = true;
  skipLint = true;
  testScript = ''
    SKIPPED_TESTS = [ "test_deletion_from_import" ]
    PROGRAMS = { "d": "${old}/bin/btdu", "rust": "${btdu}/bin/btdu" }
    COMPARE = "${pkgs.python3}/bin/python3 ${./.}/samples.py"
    TIME = "${pkgs.time}/bin/time"
  '' + builtins.replaceStrings
    [ "        test_func()\n"                                "\nmain()\n" ]
    [ "        test_func()\n        compare_programs()\n" ("\n" + builtins.readFile ./vm_compare.py) ]
    (builtins.readFile ../ci/tests/test_script.py);
}).driver
