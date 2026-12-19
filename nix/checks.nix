{ pkgs, tools }:
let
  inherit (pkgs) lib;
  source =
    paths:
    lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions paths;
    };
  proof =
    name: inputs: paths: command:
    pkgs.runCommand "wit-${name}"
      {
        nativeBuildInputs = [ pkgs.nodejs_22 ] ++ inputs;
      }
      ''
        export HOME="$TMPDIR"
        cp -R ${source paths} work
        chmod -R u+w work
        cd work
        ${command}
        touch "$out"
      '';
in
{
  policy =
    pkgs.runCommand "wit-verification-policy"
      {
        nativeBuildInputs = [
          pkgs.git
          pkgs.python3
        ];
      }
      ''
        cp -R ${
          source [
            ../.githooks
            ../.github/verification-ruleset.json
            ../.github/workflows/ci.yml
            ../.github/workflows/release.yml
            ../scripts/lean-inputs.json
            ../scripts/install-hooks.sh
            ../scripts/verify.py
            ../scripts/test_verify.py
          ]
        } work
        cd work
        python3 -B scripts/test_verify.py
        touch "$out"
      '';

  # Filter inputs so changing an unrelated SDK or page does not invalidate
  # either proof. Each uses the very same guard as CI and pre-commit.
  verus =
    proof "verus"
      [ tools.verus ]
      [
        ../crates/wit-contracts/src
        ../crates/wit-contracts/README.md
        ../scripts/check_verus.sh
        ../scripts/check_verus.mjs
        ../scripts/verus.json
      ]
      "VERUS_BIN=${tools.verus}/bin/verus bash scripts/check_verus.sh";

  lean = proof "lean" [ tools.lean pkgs.perl ] (map (path: ../. + "/${path}") (
    lib.importJSON ../scripts/lean-inputs.json
  )) "bash scripts/check_formal.sh";

  # Code Mode's process tests exercise debug-only behavior. Keep this
  # workspace test build independent of the optimized installable package.
  tests =
    (pkgs.makeRustPlatform {
      cargo = tools.toolchain;
      rustc = tools.toolchain;
    }).buildRustPackage
      {
        pname = "wit-workspace-tests";
        version = (lib.importTOML ../crates/wit/Cargo.toml).package.version;
        src = source [
          ../Cargo.toml
          ../Cargo.lock
          ../crates
          ../README.md
          ../AGENTS.md
        ];
        cargoLock.lockFile = ../Cargo.lock;
        nativeBuildInputs = [
          pkgs.cmake
          pkgs.perl
          pkgs.git
        ];
        dontUseCmakeConfigure = true;
        dontBuild = true;
        doCheck = true;
        buildType = "debug";
        cargoTestFlags = [
          "--locked"
          "--workspace"
        ];
        env = {
          CARGO_PROFILE_TEST_DEBUG = "0";
          # The HTTP clients load roots at construction, even when wiremock
          # handles every request over loopback. Sandboxes have no host bundle.
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          # Container init processes do not always reap adopted children. Keep
          # the cancellation probes strict by running each test under a reaper.
          "CARGO_TARGET_${
            lib.toUpper (builtins.replaceStrings [ "-" ] [ "_" ] pkgs.stdenv.hostPlatform.rust.rustcTarget)
          }_RUNNER" =
            "${pkgs.tini}/bin/tini -s --";
        };
        __darwinAllowLocalNetworking = true;
        preCheck = ''
          export HOME="$TMPDIR"
          export GIT_CONFIG_GLOBAL=/dev/null
        '';
        installPhase = "touch $out";
      };
}
