# Experimental Swipterm Alpine ARM64 port

This fork builds the Rust version of [siboot X 1.10.2](https://github.com/iamgasgass/sibootX/tree/585ae1c1f82f02a25ea9db9b494813de2496bb26/rootshell) for Alpine Linux on ARM64.

**Use a Swipterm sideload or debug build for device pairing.** Other builds enable a filter that rejects RemotePairing and Lockdown traffic. A successful Loopback check only confirms the VPN path. The upstream IPA target sets `SIDELOAD`. [Swipterm build targets](https://github.com/swipt-automation/Swipterm/blob/cf3bd84/Makefile#L62-L75) · [Pairing policy](https://github.com/swipt-automation/Swipterm/blob/cf3bd84/Swipterm/Shared/ContainerSystem.swift#L50-L54) · [SwiptermKit filter](https://github.com/swipt-automation/SwiptermKit/blob/cf16ccc/internal/netstack/device_pairing.go)

## Install

Quit the running siboot X before upgrading. For a local bundle, extract it in Swipterm and run the bundled installer. It reads `sibootx-aarch64` and `SHA256SUMS` from the directory containing the script.

```sh
sh sibootx-swipterm/install.sh --local
sibootx --version
```

For a published build, check the commit in [Releases](https://github.com/0x0501/sibootx/releases) and run the installer in the Alpine guest.

```sh
apk add curl jq ca-certificates
curl -fsSL https://raw.githubusercontent.com/0x0501/sibootx/main/swipterm/install.sh -o install-sibootx.sh
# Inspect the script and release source before running.
sh install-sibootx.sh
sibootx --version
```

Pass the exact release tag as the install script's first argument to pin a build. Rerun the installer to update. The upstream updater serves i586 binaries and is disabled here. Only use a trusted bundle. The included SHA-256 checksum detects file corruption.

## Set up sideloading

1. Join Wi-Fi, allow Local Network access for Swipterm, and enable Developer Mode on the iPhone.
2. Run `sibootx` in an interactive Swipterm terminal. Keep that session running and open the full private `http://127.0.0.1:…` URL in Safari.
3. Choose **one VPN**. Connect LocalDevVPN, or open **Set up Loopback** in siboot X, save `Loopback.conf`, import it in WireGuard and activate it. The WireGuard server runs inside siboot X.
4. Run `sibootx loopback` in a second terminal. Look for `on`. Leave **Device IP** at `10.7.0.1` unless you changed LocalDevVPN’s addresses.
5. In **Tools › Pairing › Import pairing file**, select a pairing file for this iPhone. iOS 17–26 requires an imported file. For Loopback on iOS 26.4 or later, use **Remote pairing**. Earlier versions can also use a Lockdown record. [Pairing file instructions](../ashell/README.md#below-ios-27-a-pairing-file-from-a-computer)
6. Keep the iPhone unlocked, check that the device answers in **Tools › Pairing**, then use **Install** to sign and install the IPA.

For optional Direct Connection with a Lockdown file or Settings pairing on iOS 27+, start with `SIBOOTX_HOST_IP=192.168.1.42 sibootx`, substituting the iPhone’s current Wi-Fi IPv4 address. The VM has its own address. Loopback works independently of this setting.

## Troubleshoot Loopback

Swipterm mirrors listeners from interactive terminal sessions onto iOS. A connection forwarded back into Linux can arrive from the virtual gateway. siboot X retries on one temporary port while the mirror starts and checks that its random message comes back. The WebUI and WireGuard listeners bind to `127.0.0.1`.

- **Safari cannot connect**. Run `swipterm port list`. If the WebUI TCP port shows `no`, use `swipterm port forward PORT/tcp` with the port printed at startup. Keep the URL private.
- **WireGuard shows connected but Loopback is off**. Look for `51820 udp yes` in `swipterm port list`. For `no`, run `swipterm port forward 51820/udp`. For `in-use`, quit the other app holding the port, then restart siboot X and reconnect WireGuard.
- **Loopback stays off**. Check that the terminal session is running, the VPN is active, and Device IP matches the profile. Run `sibootx loopback` followed by `sibootx log`. The log records whether TCP or UDP returned the probe.
- **Loopback is on but the pairing service refuses the connection**. Check the Swipterm build, Wi-Fi, and pairing file for this iPhone. Pairing and IPA installation still need verification on a physical device.

## Build

From the repository root on native ARM64 Linux with Docker:

```sh
docker run --rm --platform linux/arm64 \
  --mount "type=bind,source=$PWD,target=/src" \
  -w /src rust:alpine sh /src/swipterm/build.sh
```

The build uses `aarch64-unknown-linux-musl` with `--locked --no-default-features --features swipterm`. ARM64 uses the portable implementations for TLS, signing and hashing. CI tests delayed port mirroring, unrelated replies, TCP, UDP and guest IP classification, then checks the static ELF, version, CLI probe and updater. The output directory is `dist/swipterm`. Physical iOS networking, Apple sign-in and IPA installation require a separate device test.
