{
  description = "wit: read, search, and navigate GitHub repositories from the CLI and MCP";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # 26.11 dropped Intel Darwin. Keep its last supported package set isolated.
    nixpkgs-intel-darwin.url = "github:NixOS/nixpkgs/nixpkgs-26.05-darwin";
    # Dev shell toolchain: stable Rust with the wasm32 target the
    # wit-snapshot / docs / URL API checks build for.
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-intel-darwin,
      rust-overlay,
    }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      pkgsFor =
        system:
        (if system == "x86_64-darwin" then nixpkgs-intel-darwin else nixpkgs).legacyPackages.${system};
      forAllSystems = f: lib.genAttrs systems (system: f (pkgsFor system));
      toolsFor =
        pkgs:
        import ./nix/provers.nix {
          inherit pkgs;
          rust-bin = rust-overlay.lib.mkRustBin { } pkgs;
        };
      modules = import ./nix/modules.nix { inherit self; };
    in
    {
      overlays.default = final: _prev: {
        wit = final.callPackage ./nix/package.nix { };
      };

      packages = forAllSystems (pkgs: rec {
        wit = pkgs.callPackage ./nix/package.nix { };
        default = wit;
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.wit;
          meta.description = "Run the wit CLI";
        };
        wit-mcp = {
          type = "app";
          program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.wit}/bin/wit-mcp";
          meta.description = "Run the wit MCP server";
        };
      });

      nixosModules.default = modules.nixos;
      homeManagerModules.default = modules.homeManager;

      devShells = forAllSystems (
        pkgs:
        let
          tools = toolsFor pkgs;
          # The benchmark validator checks this version against harness-config.json.
          python = pkgs.python3.withPackages (ps: [
            (ps.jsonschema.overridePythonAttrs (_: {
              version = "4.25.1";
              src = pkgs.fetchPypi {
                pname = "jsonschema";
                version = "4.25.1";
                sha256 = "e4a9655ce0da0c0b67a085847e00a3a51449e1157f4f75e9fb5aa545e122eb85";
              };
            }))
          ]);
        in
        {
          default = pkgs.mkShell {
            packages = [
              tools.toolchain
              tools.verus
              tools.lean
              python
              pkgs.cmake
              pkgs.perl
              pkgs.git
              pkgs.ripgrep
              pkgs.curl
              pkgs.unzip
              pkgs.zip
              pkgs.nodejs_22
              pkgs.typescript
              pkgs.nixfmt
            ]
            ++ lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.tini;
            RUST_SRC_PATH = "${tools.toolchain}/lib/rustlib/src/rust/library";
            WIT_DEV_SHELL = "1";
            VERUS_BIN = "${tools.verus}/bin/verus";
            shellHook = ''
              # A minimal checkout may lack a host CA bundle. Keep the
              # developer's trust settings whenever they point to a real file.
              if [ ! -s "''${SSL_CERT_FILE:-}" ]; then
                if [ -s "''${NIX_SSL_CERT_FILE:-}" ]; then
                  export SSL_CERT_FILE="$NIX_SSL_CERT_FILE"
                else
                  export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
                fi
              fi
              if root="$(git rev-parse --show-toplevel 2>/dev/null)" && [ -f "$root/scripts/install-hooks.sh" ]; then
                bash "$root/scripts/install-hooks.sh" || exit 1
              fi
            '';
          };
        }
      );

      checks = forAllSystems (
        pkgs:
        {
          wit = self.packages.${pkgs.stdenv.hostPlatform.system}.wit;
          devShell = self.devShells.${pkgs.stdenv.hostPlatform.system}.default;
        }
        // import ./nix/checks.nix {
          inherit pkgs;
          tools = toolsFor pkgs;
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
