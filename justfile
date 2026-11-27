export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://metor@127.0.0.1:54329/metor_ci")
pgdata := justfile_directory() / ".dev/pg"

default:
    @just --list

# Start the local dev Postgres (port 54329), creating it on first use.
db-up:
    test -d {{pgdata}} || initdb -D {{pgdata}} -U metor --auth=trust
    pg_ctl -D {{pgdata}} status >/dev/null || pg_ctl -D {{pgdata}} -l {{pgdata}}/log -w start -o "-p 54329 -k {{pgdata}} -c listen_addresses=127.0.0.1"
    createdb -h 127.0.0.1 -p 54329 -U metor metor_ci 2>/dev/null || true

db-down:
    -pg_ctl -D {{pgdata}} stop

db-reset: db-down
    rm -rf {{pgdata}}
    just db-up migrate

migrate *args="up":
    cargo run -q -p metor-ci-server --bin metor-ci-migrate -- {{args}}

test *args:
    cargo nextest run --workspace {{args}}

# Append new codes to codes.lock and regenerate docs/errors.md.
gen-errors:
    UPDATE_CODES=1 cargo test -p metor-ci-types --lib codes::

check:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo check -p metor-ci-types -p metor-ci-client --target wasm32-unknown-unknown

# Build the web GUI bundle into dist/ (D66).
web:
    #!/usr/bin/env bash
    # wasm-bindgen output with content-hashed names, optimized with wasm-opt and precompressed
    # when those tools are available. `crates/metor-ci-web/index.html` names the bundle as
    # __METOR_CI_WEB_JS__ and __METOR_CI_WEB_WASM__; `crates/metor-ci-web/assets/` (fonts,
    # icon) is copied as is.
    set -euo pipefail
    web=crates/metor-ci-web
    if [ ! -d "$web" ]; then
        echo "error: $web does not exist yet (plan 08); there is no GUI to build" >&2
        exit 1
    fi
    target=${CARGO_TARGET_DIR:-target}
    cargo build -p metor-ci-web --target wasm32-unknown-unknown --release
    rm -rf dist && mkdir -p dist
    out=$(mktemp -d)
    wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name metor-ci-web \
        "$target/wasm32-unknown-unknown/release/metor-ci-web.wasm"
    if command -v wasm-opt >/dev/null; then
        wasm-opt -Oz -o "$out/metor-ci-web_bg.wasm" "$out/metor-ci-web_bg.wasm"
    else
        echo "warning: wasm-opt not found; the wasm stays unoptimized" >&2
    fi
    hash() { sha256sum "$1" | cut -c1-16; }
    wasm="metor-ci-web-$(hash "$out/metor-ci-web_bg.wasm").wasm"
    js="metor-ci-web-$(hash "$out/metor-ci-web.js").js"
    cp "$out/metor-ci-web_bg.wasm" "dist/$wasm"
    cp "$out/metor-ci-web.js" "dist/$js"
    if [ -d "$web/assets" ]; then cp -r "$web/assets/." dist/; fi
    sed -e "s|__METOR_CI_WEB_JS__|/$js|g" -e "s|__METOR_CI_WEB_WASM__|/$wasm|g" \
        "$web/index.html" > dist/index.html
    for f in "dist/$wasm" "dist/$js"; do
        gzip -k -9 "$f"
        if command -v brotli >/dev/null; then brotli -k -q 11 "$f"; fi
    done
    rm -rf "$out"
    echo "built dist/ ($js, $wasm)"

# Build the server binary with the web GUI embedded.
build-web: web
    cargo build -p metor-ci --features web
