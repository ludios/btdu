{
  description = "btdu - sampling disk usage profiler for btrfs";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    # Rust's standard library for the targets of the static builds
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-analyzer-src.follows = "";
    };
  };

  outputs = { self, nixpkgs, flake-utils, fenix }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;

        common = {
          version = (lib.importTOML ./Cargo.toml).package.version;
          # Without the documentation and the test in the VM, so that changing them doesn't rebuild btdu
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./recorded ./src ];
          };
          meta = {
            description = "Sampling disk usage profiler for btrfs";
            homepage = "https://github.com/CyberShadow/btdu";
            license = lib.licenses.gpl2Only;
            platforms = lib.platforms.linux;
            mainProgram = "btdu";
          };
        };

        # Building this also runs the unit tests
        btdu = pkgs.rustPlatform.buildRustPackage (common // {
          pname = "btdu";
          cargoLock.lockFile = ./Cargo.lock;
          postInstall = ''
            $out/bin/btdu --man > btdu.1
            install -Dm644 btdu.1 -t $out/share/man/man1
          '';
        });

        # Panics if a calculation overflows or a `debug_assert!` fails
        btduChecked = btdu.overrideAttrs {
          pname = "btdu-checked";
          CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS = "true";
          CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS = "true";
          # For the names of the functions and the lines in a backtrace
          CARGO_PROFILE_RELEASE_DEBUG = "line-tables-only";
          dontStrip = true;
        };

        clippy = btdu.overrideAttrs (old: {
          pname = "btdu-clippy";
          nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.clippy ];
          buildPhase = "cargo clippy --offline --all-targets -- --deny warnings";
          doCheck = false;
          installPhase = "touch $out";
          postInstall = "";
        });

        # Builds btdu for a target of Rust. It is linked statically with the musl that comes with
        # Rust, so this doesn't need a C compiler for the target.
        mkStatic = target:
          let
            toolchain = with fenix.packages.${system}; combine [
              stable.cargo
              stable.rustc
              targets.${target}.stable.rust-std
            ];
          in pkgs.stdenv.mkDerivation (common // {
            pname = "btdu-${target}";
            cargoDeps = pkgs.rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
            nativeBuildInputs = [ toolchain pkgs.rustPlatform.cargoSetupHook ];
            RUSTFLAGS = "-C linker=rust-lld -C link-self-contained=yes -C target-feature=+crt-static -C strip=symbols";
            buildPhase = "cargo build --offline --release --target ${target}";
            installPhase = "install -Dm755 target/${target}/release/btdu -t $out/bin";
          });
      in
      {
        packages = {
          default = btdu;
          inherit btdu;
          btdu-static-x86_64  = mkStatic "x86_64-unknown-linux-musl";
          btdu-static-aarch64 = mkStatic "aarch64-unknown-linux-musl";
          btdu-static-armv6l  = mkStatic "arm-unknown-linux-musleabihf";
        };

        # What `cargo build`, `cargo test` and `cargo clippy` need
        devShells.default = pkgs.mkShell {
          inputsFrom = [ btdu ];
          packages = [ pkgs.clippy ];
        };

        checks = {
          unittests = btdu;
          inherit clippy;
          integration = pkgs.callPackage ./ci/tests/nixos-test.nix { btdu = btduChecked; };
        } // lib.optionalAttrs (system == "x86_64-linux") {
          unittests-32bit = (mkStatic "i686-unknown-linux-musl").overrideAttrs {
            buildPhase = "cargo test --offline --target i686-unknown-linux-musl";
            installPhase = "touch $out";
          };
        };
      }
    ) // {
      # NixOS module for periodic, unattended btdu scans.
      #
      # Each configured filesystem gets a systemd service + timer which runs
      # btdu headlessly and saves a timestamped binary export (.btdu) to
      # `outputDir`.  This builds up a history of disk usage snapshots, which
      # is useful for tracking how disk usage changes over time: any two
      # exports can later be compared to see what has grown or shrunk, e.g.
      #
      #   btdu --compare /var/lib/btdu/root-2026-09-19_00-00-00.btdu \
      #        --import  /var/lib/btdu/root-2026-09-26_00-00-00.btdu
      #
      # This helps find active space consumers (runaway logs, growing caches,
      # etc.) rather than just what currently uses the most space, and to
      # check that cleanups had the intended effect.  Having a baseline
      # recorded *before* the disk fills up is what makes this possible.
      #
      # Scans use deterministic sampling parameters (-j1, --max-samples) so
      # that exports are comparable with each other; see "Comparing" in
      # README.md.
      #
      # Usage (in your system flake):
      #
      #   inputs.btdu.url = "git+file:///path/to/this/repository";
      #   ...
      #   nixosSystem {
      #     modules = [
      #       btdu.nixosModules.default
      #       {
      #         services.btdu = {
      #           enable = true;
      #           filesystems.root.mountpoint = "/mnt/btrfs-root";
      #         };
      #       }
      #     ];
      #   }
      nixosModules.default = { config, lib, pkgs, ... }:
        with lib;

        let
          cfg = config.services.btdu;

          # Sampling parameters which must be identical across scans of the
          # same filesystem for the results to be comparable.
          samplingArgs = fsCfg: [
            "--max-samples=${toString fsCfg.maxSamples}"
            "-j1"
          ] ++ optional fsCfg.physical "--physical";

          # Generate a systemd service for a single filesystem
          mkBtduService = name: fsCfg: {
            description = "btdu disk usage scan for ${name}";

            # Pull in and order after the mount unit for the scanned path, so that a
            # timer firing before the filesystem is mounted (e.g. a Persistent=true
            # catch-up run right after boot) does not scan the bare mountpoint.
            unitConfig.RequiresMountsFor = [ fsCfg.mountpoint ];

            serviceConfig = {
              Type = "simple";
              ExecStart = pkgs.writeShellScript "btdu-${name}" ''
                set -euo pipefail

                date_str=$(${pkgs.coreutils}/bin/date -u +%Y-%m-%d_%H-%M-%S)
                output_file=${escapeShellArg "${cfg.outputDir}/${name}"}-$date_str.btdu

                ${pkgs.coreutils}/bin/mkdir -p ${escapeShellArg cfg.outputDir}

                exec ${cfg.package}/bin/btdu \
                  --headless \
                  --export="$output_file" \
                  ${escapeShellArgs (samplingArgs fsCfg)} \
                  ${escapeShellArg fsCfg.mountpoint}
              '';

              # Only signal the main btdu process, not subprocesses.
              # Subprocesses may be stuck in btrfs ioctls (unkillable) but are harmless.
              KillMode = "process";
            };
          };

          # Generate a systemd timer for a single filesystem
          mkBtduTimer = name: fsCfg: {
            description = "btdu disk usage scan timer for ${name}";
            wantedBy = [ "timers.target" ];

            timerConfig = {
              OnCalendar = cfg.timerOnCalendar;
              Persistent = true;
              RandomizedDelaySec = "5min";
            };
          };

        in {
          options.services.btdu = {
            enable = mkEnableOption "periodic btdu disk usage scanning";

            package = mkOption {
              type = types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              defaultText = literalExpression "btdu.packages.\${pkgs.stdenv.hostPlatform.system}.default";
              description = "The btdu package to use. Defaults to the package from this flake.";
            };

            outputDir = mkOption {
              type = types.path;
              default = "/var/lib/btdu";
              description = "Directory where btdu export files are stored.";
            };

            timerOnCalendar = mkOption {
              type = types.str;
              default = "*-*-* 00:00:00 UTC";
              description = "Systemd calendar expression for when to run the scans.";
            };

            filesystems = mkOption {
              type = types.attrsOf (types.submodule {
                options = {
                  mountpoint = mkOption {
                    type = types.str;
                    description = "Path to the btrfs mountpoint (must be mounted with subvol=/ or subvolid=5).";
                  };

                  maxSamples = mkOption {
                    type = types.ints.positive;
                    default = 100000;
                    description = ''
                      Maximum number of samples to collect.
                      Keep this constant across scans so that exports remain comparable.
                    '';
                  };

                  physical = mkOption {
                    type = types.bool;
                    default = false;
                    description = ''
                      Sample physical instead of logical disk space (--physical).
                      Keep this constant across scans so that exports remain comparable.
                    '';
                  };
                };
              });
              default = {};
              example = literalExpression ''
                {
                  root = {
                    mountpoint = "/mnt/btrfs-root";
                    maxSamples = 1000000;
                    physical = true;
                  };
                  data = {
                    mountpoint = "/mnt/data";
                    maxSamples = 500000;
                  };
                }
              '';
              description = "Btrfs filesystems to scan. Each gets its own systemd service and timer.";
            };
          };

          config = mkIf (cfg.enable && cfg.filesystems != {}) {
            systemd.tmpfiles.settings.btdu.${cfg.outputDir}.d = {
              mode = "0750";
              user = "root";
              group = "root";
            };

            # Describes the configured scans, so that tools can locate the
            # exports and sample live filesystems comparably to them.
            environment.etc."btdu/filesystems.json".text = builtins.toJSON {
              inherit (cfg) outputDir;
              btdu = "${cfg.package}/bin/btdu";
              filesystems = mapAttrs (name: fsCfg: {
                inherit (fsCfg) mountpoint;
                samplingArgs = samplingArgs fsCfg;
              }) cfg.filesystems;
            };

            systemd.services = mapAttrs' (name: fsCfg:
              nameValuePair "btdu-${name}" (mkBtduService name fsCfg)
            ) cfg.filesystems;

            systemd.timers = mapAttrs' (name: fsCfg:
              nameValuePair "btdu-${name}" (mkBtduTimer name fsCfg)
            ) cfg.filesystems;
          };
        };
    };
}
