{
  description = "metor-ci: a minimal, composable CI job runner";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-25.11";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = {
    nixpkgs,
    crane,
    rust-overlay,
    flake-utils,
    ...
  }:
    flake-utils.lib.eachDefaultSystem (system: let
      pkgs = import nixpkgs {
        inherit system;
        overlays = [rust-overlay.overlays.default];
      };
      rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
      src = craneLib.cleanCargoSource ./.;
      commonArgs = {
        inherit src;
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      # Must match the `wasm-bindgen` crate in Cargo.lock exactly, or `just web` fails.
      wasm-bindgen-cli = pkgs.buildWasmBindgenCli rec {
        src = pkgs.fetchCrate {
          pname = "wasm-bindgen-cli";
          version = "0.2.130";
          hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
        };
        cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
          inherit src;
          inherit (src) pname version;
          hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
        };
      };
    in {
      checks = {
        clippy = craneLib.cargoClippy (commonArgs
          // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
          });
        # DB-backed tests (prefixed db_) need Postgres and run via `just test` in the devshell.
        test = craneLib.cargoNextest (commonArgs
          // {
            inherit cargoArtifacts;
            cargoNextestExtraArgs = "--workspace -E 'not test(/^db_/)'";
          });
      };

      devShells.default = pkgs.mkShell {
        name = "metor-ci";
        packages = with pkgs; [
          rustToolchain
          postgresql_17
          just
          cargo-nextest
          # `just web`: the GUI bundle (D66).
          wasm-bindgen-cli
          binaryen
          brotli
        ];
        DATABASE_URL = "postgres://metor@127.0.0.1:54329/metor_ci";
      };
    });
}
