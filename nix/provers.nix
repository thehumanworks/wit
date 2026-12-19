# The upstream binaries use the same pins as the non-Nix verification scripts.
# Neither proof runs a toolchain manager or downloads anything in the sandbox.
{ pkgs, rust-bin }:
let
  inherit (pkgs) lib stdenv;
  system = stdenv.hostPlatform.system;
  linux = stdenv.hostPlatform.isLinux;
  pins = lib.importJSON ../scripts/verus.json;
  rust = rust-bin.stable.${pins.rust};
  target =
    {
      x86_64-linux = "x86-linux";
      aarch64-linux = "arm64-linux";
      x86_64-darwin = "x86-macos";
      aarch64-darwin = "arm64-macos";
    }
    .${system};

  leanVersion = lib.removePrefix "leanprover/lean4:v" (
    lib.trim (builtins.readFile ../formal/lean-toolchain)
  );
  leanTarget =
    (if linux then "linux" else "darwin") + lib.optionalString stdenv.hostPlatform.isAarch64 "_aarch64";
  leanHashes = {
    x86_64-linux = "47bf4bbd78f70c2e9670598ab7124d92b6efb7330ff33e5fbb4030f6fd72e4e4";
    aarch64-linux = "fdb974c2cdb4627e090d5d4007b913e09d13c4868720fb5594e22808b3de9e37";
    x86_64-darwin = "c2fee70250444e46c1106a27bddfef948d1e563eef431eaac05bb946b2f73d3a";
    aarch64-darwin = "65f22a4f047738ec742667b3247e836a86ebf06eabc12655c3dee00637e37866";
  };
in
{
  toolchain = rust.default.override {
    extensions = [
      "rust-src"
      "rust-analyzer"
      "clippy"
      "rustfmt"
    ];
    targets = [ "wasm32-unknown-unknown" ];
  };

  verus = stdenv.mkDerivation {
    pname = "wit-verus";
    version = pins.version;
    src = pkgs.fetchurl {
      url = "https://github.com/verus-lang/verus/releases/download/release/${pins.version}/verus-${pins.version}-${target}.zip";
      sha256 = pins.sha256.${target};
    };
    nativeBuildInputs = [
      pkgs.unzip
      pkgs.makeWrapper
    ]
    ++ lib.optional linux pkgs.autoPatchelfHook;
    buildInputs = [
      stdenv.cc.cc.lib
      rust.minimal
    ];
    dontStrip = true;
    # The distribution's 'verus' launcher goes through rustup. Run its
    # verifier directly with the matching rustc libraries, sysroot and Z3.
    installPhase = ''
      mkdir -p "$out/bin" "$out/libexec"
      cp rust_verify z3 version.json lib* vstd.vir "$out/libexec/"
      makeWrapper "$out/libexec/rust_verify" "$out/bin/verus" \
        --add-flags "--sysroot ${rust.minimal}" \
        --prefix PATH : "${rust.minimal}/bin" \
        --set VERUS_Z3_PATH "$out/libexec/z3" \
        --prefix DYLD_LIBRARY_PATH : "${rust.minimal}/lib"
    '';
  };

  lean = stdenv.mkDerivation {
    pname = "wit-lean";
    version = leanVersion;
    src = pkgs.fetchurl {
      url = "https://github.com/leanprover/lean4/releases/download/v${leanVersion}/lean-${leanVersion}-${leanTarget}.tar.zst";
      sha256 = leanHashes.${system};
    };
    nativeBuildInputs = [ pkgs.zstd ] ++ lib.optional linux pkgs.autoPatchelfHook;
    dontStrip = true;
    # Only the interpreter and Lake are needed for this library of proofs.
    installPhase = ''
      mkdir -p "$out/bin" "$out/lib"
      mv bin/lean bin/lake "$out/bin/"
      mv lib/lean "$out/lib/"
    '';
  };
}
