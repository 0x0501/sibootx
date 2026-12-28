# Experimental Swipterm Alpine ARM64 port

Unofficial compatibility build of [iamgasgass/sibootX](https://github.com/iamgasgass/sibootX), based on upstream iSH 1.10.1. The Apple sign-in, pairing and signing implementations are unchanged. Physical iOS device connectivity is not verified.

## Install

After a successful [Swipterm ARM64 workflow](https://github.com/0x0501/sibootx/actions/workflows/swipterm-alpine.yml), check [Releases](https://github.com/0x0501/sibootx/releases). In the Alpine guest:

```sh
apk add curl jq ca-certificates
curl -fsSL https://raw.githubusercontent.com/0x0501/sibootx/main/swipterm/install.sh -o install-sibootx.sh
# Inspect the script and release source before running.
sh install-sibootx.sh
sibootx --version
```

Pass the exact release tag as the install script's first argument to pin a build. Rerun the installer to update. The upstream updater is disabled for this feature because it serves i586 binaries. SHA-256 checks detect corruption; they are not an independent signature or proof of trust. Do not enter credentials in untrusted binaries.

## Test on Swipterm

1. If supported by your Swipterm version, use `swipterm caffeinate` for background execution. This port does not use iSH's /dev/location.
2. Run `sibootx`, note the full WebUI URL (including the private token), and open it in Safari.
3. If necessary, in another terminal use `swipterm port list` and `swipterm port forward PORT/tcp` with the printed port. Only forward if access can be restricted to your trusted device/network. Stop forwarding with `swipterm port unforward PORT/tcp`. Do not expose this credential-bearing WebUI publicly.
4. Guest-to-host networking, device pairing, VPN behavior and IPA installation have not been validated on an actual iPhone. The existing upstream requirement for a pairing file on iOS 17–26 still applies.

## Build

From the repository root on native ARM64 Linux with Docker:

```sh
docker run --rm --platform linux/arm64 \
  --mount "type=bind,source=$PWD,target=/src" \
  -w /src rust:alpine sh /src/swipterm/build.sh
```

The build uses `aarch64-unknown-linux-musl`, `--locked --no-default-features --features swipterm` and checks ELF architecture, static linkage, the CLI version and rejection of the x86 updater. The native Linux socket and rustls implementation is reused from upstream's `ish` feature. The Rust image tag is rolling, so builds are not guaranteed bit-for-bit reproducible. CI produces an experimental prerelease only after the smoke checks succeed. A successful build is not an end-to-end iOS test.
