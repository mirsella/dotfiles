{
  description = "mirsella dotfiles";

  inputs = {
    context7-account-broker = {
      url = "github:mirsella/context7-account-broker/b7348ddba410c1878a530796d597ff2ee1059103";
      flake = false;
    };
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    bootvine = {
      url = "git+https://codeberg.org/wvhulle/bootvine?ref=refs/tags/v0.1.3";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nix-cachyos-kernel.url = "github:xddxdd/nix-cachyos-kernel/release";
    neovim-nightly-overlay.url = "github:nix-community/neovim-nightly-overlay";
    home-manager = {
      url = "github:nix-community/home-manager/master";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    plasma-manager = {
      url = "github:nix-community/plasma-manager";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "home-manager";
    };
    sops-nix = {
      url = "github:Mic92/sops-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    lanzaboote = {
      url = "github:nix-community/lanzaboote/v1.1.0";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.url = "github:oxalica/rust-overlay/892c035d7c2ff75acd5da10424a47ab454e1f3dc";
    };
    # Hex's upstream Nix packaging, built from the dev branch. flake = false so
    # its own nixpkgs does not enter the lock; we build it with this nixpkgs.
    hex = {
      url = "github:anomalyco/hex/dev";
      flake = false;
    };
    hermes-agent = {
      url = "github:NousResearch/hermes-agent/v0.23.6";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "home-manager";
    };
    # The nightly build overrides this with metadata for its unlocked release.
    hermes-release-stamp.follows = "hermes-agent";
    # Workstation-local input; the portable flake does not require this checkout.
    sleev-offline = {
      url = "git+file:///home/mirsella/.t3/projects/sleev?dir=nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { self, nixpkgs, home-manager, sops-nix, ... }@inputs:
    let
      # Packages sourced from flake inputs. Expose the same set through the
      # overlay and packages.x86_64-linux so both stay in sync.
      inputPackages = final: {
        context7-account-broker = final.callPackage "${inputs.context7-account-broker}/nix/package.nix" { };
        # Arch's ICDs refer to host libraries that a Nix executable cannot
        # resolve. Supply matching Mesa drivers, while respecting an explicit
        # driver override.
        hex = (final.callPackage "${inputs.hex}/nix/package.nix" { }).overrideAttrs (previous: {
          # The Voice Filter and its Hex Microphone virtual input are
          # Audience::Dev upstream, so an unstamped build compiles them off
          # even though the source is the dev branch. Stamp the same channel
          # the dev releases use.
          HEX_BUILD_CHANNEL = "dev";
          # A few tests flip process-global state (Labs switches, the model
          # download slot). Upstream runs them in parallel and they race in
          # the Nix sandbox, so run the suite serially instead of skipping
          # them.
          checkFlags = (previous.checkFlags or [ ]) ++ [ "--test-threads=1" ];
          postFixup = previous.postFixup + ''
            wrapProgram "$out/bin/hex" --set-default VK_DRIVER_FILES "${final.mesa}/share/vulkan/icd.d"
          '';
        });
      };
      overlays = [
        inputs.neovim-nightly-overlay.overlays.default
        inputs.rust-overlay.overlays.default
        # Older nixos-unstable packages websockify with a test that newer
        # jwcrypto rejects. Carry upstream's fix until the locked channel has it;
        # newer channels already apply the same patch.
        (final: prev: {
          python3 = prev.python3.override {
            packageOverrides = _: pyPrev: {
              websockify = pyPrev.websockify.overridePythonAttrs (old: {
                patches = (old.patches or []) ++ prev.lib.optionals (!prev.lib.any
                  (patch: prev.lib.hasSuffix "replace-test-symmetric-key.patch" (toString patch))
                  (old.patches or [])) [
                  (prev.fetchpatch {
                    name = "replace-test-symmetric-key.patch";
                    url = "https://github.com/novnc/websockify/commit/f1e281d2c446380a0a8af7575a92b23ad65c6d4d.patch";
                    hash = "sha256-l+j+baTDSEXhOajUKxaT21ET1iEnpiBHwysYnTt3ghk=";
                  })
                ];
              });
            };
          };
          python3Packages = final.python3.pkgs;
        })
        (final: _: (import ./pkgs final) // inputPackages final)
      ];
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        inherit overlays;
        config.allowUnfreePredicate = package: nixpkgs.lib.getName package == "sleev";
      };
      customPackages = (import ./pkgs pkgs) // inputPackages pkgs;
      # nix-update follows each package's own versioning: npm lockfiles are regenerated,
      # stable releases use the stable version, and VCS packages track their branch.
      stableVersionPackages = [ "electron-fuses" "helium" "hermes-dec" "kache" "zen-browser" "opencode" "codexbar-cli" "codexbar-plasmoid" ];
      # These build from this checkout or pin their own sources; nix-update
      # cannot derive a release version for them. llama-vulkan is a symlinkJoin
      # around an override, so nix-update cannot see its llama.cpp source.
      # Hex tracks the flake input `hex`, which `nix flake update` advances.
      # Slack stays on the reviewed fork commit until upstream supports uploads.
      localPackages = [
        "agent-tools"
        "claude-credit-router"
        "context7-account-broker"
        "hex"
        "host-tools"
        "idle-watchdog"
        "llama-vulkan"
        "onlyoffice-languagetool"
        "opencode-extensions"
        "slack-mcp-server"
        "sleev"
      ];
      # camofox-browser's lock carries security overrides and postPatch pins that
      # nix-update's pre-patch --generate-lockfile would discard.
      updateVersionFlag = name:
        if name == "camofox-browser" || builtins.elem name stableVersionPackages then
          "--version stable"
        else if builtins.pathExists (./pkgs + "/${name}/package-lock.json") then
          "--version stable --generate-lockfile"
        else
          "--version branch";
      updateCommands = builtins.concatStringsSep "\n" (
        builtins.map
          (name: "nix-update --flake ${updateVersionFlag name} ${nixpkgs.lib.escapeShellArg name}")
          (nixpkgs.lib.subtractLists localPackages (builtins.attrNames customPackages))
      );
      updatePackages = pkgs.writeShellApplication {
        name = "update-packages";
        runtimeInputs = [ pkgs.nix pkgs.nix-update pkgs.python3 ];
        text = ''
          if [[ ! -f flake.nix || ! -d pkgs ]]; then
            echo "Run from the dotfiles repository root" >&2
            exit 1
          fi

          nix flake update
          ${updateCommands}
          python3 ${./scripts/update-immich.py}
          nix flake check --no-build --no-update-lock-file
        '';
      };
      hostDirs = nixpkgs.lib.mapAttrs (name: _: ./hosts + "/${name}") (
        nixpkgs.lib.filterAttrs (_: type: type == "directory") (builtins.readDir ./hosts)
      );
      homeModules = builtins.mapAttrs (_: directory: directory + "/home.nix") (
        nixpkgs.lib.filterAttrs
          (_: directory: builtins.pathExists (directory + "/home.nix")) hostDirs
      );
      hostModules = builtins.mapAttrs (hostName: directory: {
        # Keep the pinned Bootvine module when nixpkgs also ships one.
        disabledModules = [ "services/system/bootvine.nix" ];
        imports = [
          ./modules/nixos/common.nix
          inputs.bootvine.nixosModules.default
          directory
          (directory + "/hardware-configuration.nix")
          home-manager.nixosModules.home-manager
          sops-nix.nixosModules.sops
          inputs.lanzaboote.nixosModules.lanzaboote
        ] ++ nixpkgs.lib.optional (hostName == "predator") inputs.hermes-agent.nixosModules.default;
        _module.args.inputs = inputs;
        networking.hostName = hostName;
        nixpkgs.overlays = overlays;
        home-manager.sharedModules = [
          inputs.sops-nix.homeManagerModules.sops
          inputs.plasma-manager.homeModules.plasma-manager
        ];
        home-manager.users.mirsella.imports = nixpkgs.lib.optional
          (builtins.hasAttr hostName homeModules) homeModules.${hostName};
      }) hostDirs;
    in
    {
      packages.x86_64-linux = customPackages // {
        update-packages = updatePackages;
        workstation-memory-config = pkgs.callPackage ./arch/memory.nix { };
        ci = pkgs.linkFarm "dotfiles-ci" (
          nixpkgs.lib.mapAttrsToList
            (name: path: { name = "check-${name}"; inherit path; })
            self.checks.x86_64-linux
          ++ [
            { name = "host-tools"; path = pkgs.host-tools; }
            { name = "camofox-browser"; path = pkgs.camofox-browser; }
            { name = "leanrea"; path = pkgs.leanrea; }
            { name = "electron-fuses"; path = pkgs.electron-fuses; }
          ]
        );
      };

      nixosModules = hostModules;
      nixosConfigurations = builtins.mapAttrs (_: module: nixpkgs.lib.nixosSystem {
        modules = [ module ];
      }) hostModules;

      homeConfigurations = builtins.mapAttrs (hostName: module:
        home-manager.lib.homeManagerConfiguration {
          inherit pkgs;
          extraSpecialArgs = {
            inherit hostName inputs;
            isNixOS = false;
          };
          modules = [
            ./modules/home/common.nix
            module
            sops-nix.homeManagerModules.sops
            inputs.plasma-manager.homeModules.plasma-manager
            {
              targets.genericLinux.enable = true;
              targets.genericLinux.gpu.enable = false;
            }
          ];
        }
      ) homeModules;

      checks.x86_64-linux = builtins.mapAttrs (name: test:
        builtins.deepSeq (import test self)
          (pkgs.runCommand "${name}-invariants" { } ''touch "$out"'')
      ) {
        hosts = ./tests/hosts.nix;
        memory = ./tests/memory.nix;
        predator = ./tests/predator.nix;
      } // {
        codexbar-plasmoid = pkgs.codexbar-plasmoid;
        claude-credit-router = pkgs.claude-credit-router;
        opencode-extensions = pkgs.opencode-extensions;
        leanrea-decompile = pkgs.runCommandCC "leanrea-decompile-test" {
          nativeBuildInputs = [ pkgs.leanrea pkgs.binutils pkgs.hermes-dec ];
        } ''
          export HOME="$PWD/home"
          mkdir "$HOME"
          cc -x c -O0 -no-pie -o 'test binary' - <<'EOF'
          int leanrea_sample(int n) { return n * 3 + 7; }
          int main(void) { return leanrea_sample(4); }
          EOF
          leanrea-decompile 'test binary' leanrea_sample > by-name.c
          grep -F 'return param_1 * 3 + 7;' by-name.c
          address=$(nm 'test binary' | awk '$3 == "leanrea_sample" { print $1 }')
          leanrea-decompile 'test binary' "0x$address" > by-address.c
          cmp by-name.c by-address.c
          if leanrea-decompile 'test binary' missing_function > missing.c 2> missing.log; then
            echo 'an unknown function unexpectedly succeeded' >&2
            exit 1
          fi
          test ! -s missing.c
          grep -F 'No function found for missing_function' missing.log
          hbc-decompiler --help
          touch "$out"
        '';
        hermes-browser-policy = let
          hermes = self.nixosConfigurations.predator.config.services.hermes-agent;
        in pkgs.runCommand "hermes-browser-policy-tests" {
          nativeBuildInputs = [ hermes.package.hermesVenv ];
          HERMES_BUNDLED_PLUGINS = "${hermes.package}/share/hermes-agent/plugins";
        } ''
          PYTHONDONTWRITEBYTECODE=1 python3 ${./tests/hermes-browser-policy.py} ${builtins.head hermes.extraPlugins}
          touch "$out"
        '';
        # Format with this pinned rustfmt: a newer local one can reformat code
        # that this version already accepts, so a clean local check is not proof.
        host-tools-fmt = pkgs.runCommand "host-tools-fmt" {
          nativeBuildInputs = [ pkgs.rustfmt pkgs.findutils ];
        } ''
          rustfmt --check --edition 2024 $(find ${./pkgs/host-tools/src} -name '*.rs')
          touch "$out"
        '';
        claude-managed-mcp = pkgs.runCommand "claude-managed-mcp-tests" {
          nativeBuildInputs = [ pkgs.python3 ];
        } ''
          python3 ${./tests/claude-managed-mcp.py} ${pkgs.jaq}/bin/jaq ${./modules/home/claude-managed-mcp.jq}
          touch "$out"
        '';
        data-unlock = pkgs.runCommand "data-unlock-tests" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./tests/data-unlock.py} ${pkgs.systemd} < ${pkgs.writeText "predator-crypttab" self.nixosConfigurations.predator.config.environment.etc.crypttab.text}
          touch "$out"
        '';
        arch-maintenance = pkgs.runCommand "arch-maintenance-tests" {
          nativeBuildInputs = [ pkgs.python3 ];
          src = nixpkgs.lib.fileset.toSource {
            root = ./.;
            fileset = nixpkgs.lib.fileset.unions [
              ./tests/arch-maintenance.py
              ./arch/maintenance/apply.py
            ];
          };
        } ''
          PYTHONDONTWRITEBYTECODE=1 python3 "$src/tests/arch-maintenance.py"
          touch "$out"
        '';
      };
      formatter.x86_64-linux = pkgs.writeShellApplication {
        name = "fmt";
        runtimeInputs = [ pkgs.rustfmt pkgs.findutils ];
        text = ''
          find pkgs/host-tools/src pkgs/claude-credit-router/src pkgs/claude-credit-router/tests -name '*.rs' -print0 | xargs -0 rustfmt --edition 2024
        '';
      };
      devShells.x86_64-linux.default = pkgs.mkShell {
        packages = with pkgs; [ cargo clippy dbus openssl pkg-config python3 rustc rustfmt sqlite ];
        shellHook = ''
          # Workstation Cargo settings use nightly-only flags and backends.
          export CARGO_HOME="''${XDG_CACHE_HOME:-$HOME/.cache}/dotfiles/host-tools-cargo"
          echo "Use the flake toolchain: 'nix fmt' to format, 'cargo test --manifest-path pkgs/host-tools/Cargo.toml' to test."
        '';
      };
    };
}
