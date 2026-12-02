{ pkgs ? import <nixpkgs> { } }:

{
  rust-tool = pkgs.pkgsStatic.rustPlatform.buildRustPackage {
    pname = "rust-tool";
    version = "0.1.0";
    src = ./.;
    cargoLock.lockFile = ./Cargo.lock;
    cargoBuildFlags = [ "--package" "rust-tool-cli" "--bin" "rust-tool" ];
    auditable = false;
    doCheck = false;
    dontCargoUseSystemLibs = true;
  };
}
