export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://metor@127.0.0.1:54329/metor_ci")
pgdata := justfile_directory() / ".dev/pg"
s3data := justfile_directory() / ".dev/minio"

default:
    @just --list

# Start the local dev Postgres (port 54329), creating it on first use.
db-up:
    test -d {{pgdata}} || initdb -D {{pgdata}} -U metor --auth=trust
    pg_ctl -D {{pgdata}} status >/dev/null || pg_ctl -D {{pgdata}} -l {{pgdata}}/log -w start -o "-p 54329 -k {{pgdata}} -c listen_addresses=127.0.0.1" || { tail -n 20 {{pgdata}}/log; exit 1; }
    createdb -h 127.0.0.1 -p 54329 -U metor metor_ci 2>/dev/null || true

db-down:
    -pg_ctl -D {{pgdata}} stop

db-reset: db-down
    rm -rf {{pgdata}}
    just db-up migrate

# The artifact store for dev and tests (D204): MinIO on 127.0.0.1:54330 with the `metor-ci`
# bucket, signed in with the dev shell's TEST_S3_* credentials. MinIO allows every CORS origin
# unless MINIO_API_CORS_ALLOW_ORIGIN says otherwise, so the GUI can fetch from it.
s3-up:
    #!/usr/bin/env bash
    set -euo pipefail
    export MC_HOST_dev="http://$TEST_S3_ACCESS_KEY:$TEST_S3_SECRET_KEY@127.0.0.1:54330"
    if ! mc ready dev --retry=false >/dev/null 2>&1; then
        mkdir -p {{s3data}}
        MINIO_ROOT_USER="$TEST_S3_ACCESS_KEY" MINIO_ROOT_PASSWORD="$TEST_S3_SECRET_KEY" \
            nohup minio server {{s3data}}/data --address 127.0.0.1:54330 \
            --console-address 127.0.0.1:54331 >{{s3data}}/log 2>&1 &
        echo $! >{{s3data}}/pid
        timeout 30 mc ready dev >/dev/null || { tail -n 20 {{s3data}}/log; exit 1; }
    fi
    mc mb --ignore-existing dev/metor-ci >/dev/null

s3-down:
    -kill "$(cat {{s3data}}/pid)"

migrate *args="up":
    cargo run -q -p metor-ci-server --bin metor-ci-migrate -- {{args}}

test *args:
    cargo nextest run --workspace {{args}}

# Append new codes to codes.lock and regenerate docs/errors.md.
gen-errors:
    UPDATE_CODES=1 cargo test -p metor-ci-types --lib codes::

check:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo check -p metor-ci-types -p metor-ci-client -p metor-ci-web --target wasm32-unknown-unknown

# Build the web GUI bundle into dist/ (D66).
web:
    #!/usr/bin/env bash
    # wasm-bindgen output with content-hashed names, optimized with wasm-opt and precompressed
    # when those tools are available. `crates/metor-ci-web/index.html` names the bundle as
    # __METOR_CI_WEB_JS__ and __METOR_CI_WEB_WASM__; `crates/metor-ci-web/assets/`, if any, is
    # copied as is. Fonts and icons are compiled into the wasm by metor-gpui.
    set -euo pipefail
    web=crates/metor-ci-web
    target=${CARGO_TARGET_DIR:-target}
    cargo build -p metor-ci-web --target wasm32-unknown-unknown --profile wasm-release
    rm -rf dist && mkdir -p dist
    out=$(mktemp -d)
    wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name metor-ci-web \
        "$target/wasm32-unknown-unknown/wasm-release/metor-ci-web.wasm"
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
    mb() { [ -f "$1" ] && awk -v n="$(wc -c < "$1")" 'BEGIN { printf "%.1f MB", n / 1000000 }'; }
    echo "built dist/ ($js, $wasm: $(mb "dist/$wasm"), gzip $(mb "dist/$wasm.gz"), br $(mb "dist/$wasm.br"))"

# Build the web GUI quickly into dist-dev/: the wasm-dev profile, no wasm-opt, no compression
# and fixed names, for fast browser iteration.
web-dev:
    #!/usr/bin/env bash
    set -euo pipefail
    web=crates/metor-ci-web
    target=${CARGO_TARGET_DIR:-target}
    cargo build -p metor-ci-web --target wasm32-unknown-unknown --profile wasm-dev
    mkdir -p dist-dev
    wasm-bindgen --target web --no-typescript --out-dir dist-dev --out-name metor-ci-web \
        "$target/wasm32-unknown-unknown/wasm-dev/metor-ci-web.wasm"
    mv dist-dev/metor-ci-web_bg.wasm dist-dev/metor-ci-web.wasm
    if [ -d "$web/assets" ]; then cp -r "$web/assets/." dist-dev/; fi
    sed -e "s|__METOR_CI_WEB_JS__|/metor-ci-web.js|g" -e "s|__METOR_CI_WEB_WASM__|/metor-ci-web.wasm|g" \
        "$web/index.html" > dist-dev/index.html
    awk -v n="$(wc -c < dist-dev/metor-ci-web.wasm)" 'BEGIN { printf "built dist-dev/ (%.1f MB wasm)\n", n / 1000000 }'

# Build the server binary with the web GUI embedded.
build-web: web
    cargo build -p metor-ci --release --features web
