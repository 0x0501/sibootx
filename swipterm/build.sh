#!/bin/sh
# Run in a native ARM64 Rust Alpine container from the repository root.
set -eu
[ "$(uname -m)" = aarch64 ] || { echo 'ARM64 runner required' >&2; exit 1; }
apk add --no-cache build-base pkgconf ca-certificates file binutils
cd /src/rootshell
rustc -Vv
cargo -V
cargo test --locked --no-default-features --features swipterm -- \
  net::swipterm::tests netlinks::tests::vm_addresses net::tests::tcp_echoes net::tests::udp_echoes
export RUSTFLAGS='-C target-feature=+crt-static -C target-cpu=generic --cfg aes_force_soft --cfg polyval_force_soft --cfg chacha20_force_soft --cfg sha2_backend="soft" --cfg sha1_backend="soft" --cfg curve25519_dalek_backend="serial"'
cargo build --release --locked --target aarch64-unknown-linux-musl --no-default-features --features swipterm
mkdir -p /src/dist/swipterm
out=/src/dist/swipterm/sibootx-aarch64
cp target/aarch64-unknown-linux-musl/release/sibootx "$out"
chmod 755 "$out"
file "$out"
readelf -h "$out" | grep 'AArch64'
if readelf -l "$out" | grep -q 'INTERP'; then echo 'Unexpected dynamic interpreter' >&2; exit 1; fi
if readelf -d "$out" | grep -q '(NEEDED)'; then echo 'Unexpected shared library dependency' >&2; exit 1; fi
check_dir=$(mktemp -d)
trap 'rm -rf "$check_dir"' EXIT
export SIBOOTX_HOME="$check_dir"
"$out" --version
SIBOOTX_DEVICE=127.0.0.1:49152 "$out" loopback > "$check_dir/loopback"
grep -Fx 'on' "$check_dir/loopback"
if "$out" update > "$check_dir/update-check" 2>&1; then
  echo 'Unexpected success from the iSH updater' >&2; exit 1
fi
grep -F 'Swipterm builds must be updated' "$check_dir/update-check"
cd /src/dist/swipterm
sha256sum sibootx-aarch64 > SHA256SUMS
cp /src/swipterm/install.sh install.sh
