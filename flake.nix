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
      inherit (pkgs) lib;
      rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
      # Everything cargo reads: sources plus include_str! files, fixtures, snapshots, the GUI's
      # index.html and codes.lock. Docs, plans and the example stay out so editing them doesn't
      # rebuild anything.
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./Cargo.toml
          ./Cargo.lock
          ./rust-toolchain.toml
          ./.config
          ./justfile
          ./crates
        ];
      };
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

      # The web GUI bundle (`just web`): the same recipe, with the wasm build cached by crane.
      webArgs =
        commonArgs
        // {
          pname = "metor-ci-web";
          cargoExtraArgs = "-p metor-ci-web";
          CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
          CARGO_PROFILE = "wasm-release";
          doCheck = false;
        };
      metor-ci-web = craneLib.buildPackage (webArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly webArgs;
          nativeBuildInputs = with pkgs; [just wasm-bindgen-cli binaryen brotli];
          # The sandbox has no /usr/bin/env for the recipe's shebang.
          buildPhaseCargoCommand = ''
            substituteInPlace justfile --replace-fail '#!/usr/bin/env bash' '#!${pkgs.bash}/bin/bash'
            just web
          '';
          installPhaseCommand = "cp -r dist $out";
          doNotPostBuildInstallCargoBinaries = true;
        });

      # The single binary with the GUI embedded.
      binArgs =
        commonArgs
        // {
          pname = "metor-ci";
          cargoExtraArgs = "-p metor-ci --features web";
          doCheck = false;
        };
      metor-ci = craneLib.buildPackage (binArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly binArgs;
          METOR_CI_WEB_DIST = metor-ci-web;
        });

      images = import ./nix/images.nix {inherit pkgs metor-ci;};
    in {
      packages = {
        inherit metor-ci metor-ci-web;
        default = metor-ci;
        server-image = images.server;
        runner-image = images.runner;
        cloudflared-image = images.cloudflared;
        minio-image = images.minio;
      };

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
          # `just s3-up`: the artifact store for dev and tests (D204).
          minio
          minio-client
          just
          cargo-nextest
          # `just web`: the GUI bundle (D66).
          wasm-bindgen-cli
          binaryen
          brotli
        ];
        DATABASE_URL = "postgres://metor@127.0.0.1:54329/metor_ci";
        # The S3 store `just s3-up` starts, for the tests that need one. Not the AWS_* names, so
        # a developer's own credentials aren't shadowed.
        TEST_S3_ENDPOINT = "http://127.0.0.1:54330";
        TEST_S3_ACCESS_KEY = "metor";
        TEST_S3_SECRET_KEY = "metor-dev-secret";
      };
    });
}
