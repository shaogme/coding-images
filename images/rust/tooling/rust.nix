let
  lock = builtins.fromJSON (builtins.readFile ./rust-tools.lock.json);
  sources = import ./npins;
  rustPkgs = import <nixpkgs> {
    overlays = [ (import sources.rust-overlay) ];
  };
  stableLock = lock.toolchains.stable;
  nightlyLock = lock.toolchains.nightly;
  stableVersion = stableLock.version;
  nightlyVersion = builtins.substring 8 10 nightlyLock.version;

  mkToolchain = channel: extraTargets:
    let
      entry = if channel == "stable" then stableLock else nightlyLock;
      release = if channel == "stable" then stableVersion else nightlyVersion;
      rustChannel = builtins.getAttr channel rustPkgs.rust-bin;
      releaseSet = builtins.getAttr release rustChannel;
    in
    releaseSet.default.override {
      extensions = entry.components;
      targets = rustPkgs.lib.unique (entry.targets ++ extraTargets);
    };

  mkToolchains = extraTargets:
    let
      stable = mkToolchain "stable" extraTargets;
      nightly = mkToolchain "nightly" extraTargets;
    in
    rustPkgs.runCommand "coding-rust-toolchains" { } ''
      mkdir -p "$out/bin" "$out/toolchains"
      ln -s ${stable} "$out/toolchains/stable"
      ln -s ${nightly} "$out/toolchains/nightly"
      for tool in cargo rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver miri cargo-miri; do
        if [ ! -x "${stable}/bin/$tool" ] && [ ! -x "${nightly}/bin/$tool" ]; then
          continue
        fi
        default=stable
        case "$tool" in
          miri|cargo-miri) default=nightly ;;
        esac
        cat > "$out/bin/$tool" <<'EOF_WRAPPER'
#!/bin/sh
selected="''${RUSTUP_TOOLCHAIN:-@DEFAULT@}"
if [ "$#" -gt 0 ]; then
  case "$1" in
    +stable) selected=stable; shift ;;
    +nightly) selected=nightly; shift ;;
  esac
fi
case "$selected" in
  stable) toolchain="@STABLE@" ;;
  nightly) toolchain="@NIGHTLY@" ;;
  *) echo "unsupported Rust toolchain: $selected" >&2; exit 2 ;;
esac
export RUSTUP_TOOLCHAIN="$selected"
exec "$toolchain/bin/@TOOL@" "$@"
EOF_WRAPPER
        sed -i \
          -e "s|@DEFAULT@|$default|g" \
          -e "s|@STABLE@|${stable}|g" \
          -e "s|@NIGHTLY@|${nightly}|g" \
          -e "s|@TOOL@|$tool|g" \
          "$out/bin/$tool"
        chmod 0755 "$out/bin/$tool"
      done
    '';

  buildRustTool = name:
    let
      tool = lock.tools.${name};
      src = sources.${tool.sourcePin}.outPath;
      compiler = mkToolchain "stable" [ ];
    in
    rustPkgs.rustPlatform.buildRustPackage {
      pname = name;
      version = tool.version;
      inherit src;
      rustc = compiler;
      cargo = compiler;
      cargoLock = { lockFile = "${src}/Cargo.lock"; };
      cargoBuildFlags = [ "-p" tool.package ];
      cargoInstallFlags = [ "-p" tool.package ];
      auditable = false;
      doCheck = false;
      nativeBuildInputs = [ rustPkgs.pkg-config ];
      buildInputs = [ rustPkgs.openssl rustPkgs.zlib ];
    };
in
{
  toolchains = mkToolchains [ ];
  wasmToolchains = mkToolchains [ "wasm32-unknown-unknown" ];
  cargoBinstall = buildRustTool "cargo-binstall";
  sccache = buildRustTool "sccache";
}
