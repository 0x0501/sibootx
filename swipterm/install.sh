#!/bin/sh
# Unofficial ARM64 build. Pass --local for a bundle, or a release tag to pin.
set -eu
umask 077
repo=0x0501/sibootx
case "$(uname -m)" in aarch64|arm64) ;; *) echo 'ARM64 Linux required' >&2; exit 1;; esac
[ "$(uname -s)" = Linux ] || { echo 'Linux required' >&2; exit 1; }
: "${HOME:?HOME must be set}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
tag=${1:-}
if [ "$tag" = --local ]; then
  bundle=$(dirname "$0")
  cp "$bundle/sibootx-aarch64" "$bundle/SHA256SUMS" "$tmp/"
  source_name="local bundle"
else
  for cmd in curl jq sha256sum; do
    command -v "$cmd" >/dev/null 2>&1 || { echo 'Install prerequisites: apk add curl jq ca-certificates' >&2; exit 1; }
  done
  fetch() { curl --proto '=https' --tlsv1.2 -fL --retry 2 --connect-timeout 20 "$@"; }
  if [ -z "$tag" ]; then
    tag=$(fetch -sS "https://api.github.com/repos/$repo/releases?per_page=100" | jq -r '[.[] | select(.draft == false and (.tag_name | startswith("swipterm-")))] | first | .tag_name // empty')
  fi
  case "$tag" in swipterm-*) ;; *) echo 'No Swipterm release found. Check Actions / Releases.' >&2; exit 1;; esac
  case "$tag" in *[!a-zA-Z0-9._-]*) echo 'Invalid release tag' >&2; exit 1;; esac
  base="https://github.com/$repo/releases/download/$tag"
  fetch "$base/sibootx-aarch64" -o "$tmp/sibootx-aarch64"
  fetch "$base/SHA256SUMS" -o "$tmp/SHA256SUMS"
  source_name="$repo $tag"
fi
[ "$(wc -l < "$tmp/SHA256SUMS" | tr -d ' ')" = 1 ]
grep -Eq '^[0-9a-fA-F]{64}  sibootx-aarch64$' "$tmp/SHA256SUMS"
(cd "$tmp" && sha256sum -c SHA256SUMS)
chmod 755 "$tmp/sibootx-aarch64"
"$tmp/sibootx-aarch64" --version
bin="$HOME/.sibootx/bin"
mkdir -p "$bin"
staged=$(mktemp "$bin/.sibootx-aarch64.XXXXXX")
install -m 755 "$tmp/sibootx-aarch64" "$staged"
mv -f "$staged" "$bin/sibootx-aarch64"
if [ "$(id -u)" = 0 ]; then dest=/usr/local/bin; else dest="$HOME/.local/bin"; fi
mkdir -p "$dest"
cat > "$tmp/sibootx" <<'WRAPPER'
#!/bin/sh
exec "$HOME/.sibootx/bin/sibootx-aarch64" "$@"
WRAPPER
install -m 755 "$tmp/sibootx" "$dest/sibootx"
printf '\nInstalled unofficial Swipterm build from %s\n' "$source_name"
"$dest/sibootx" --version
case ":$PATH:" in *":$dest:"*) ;; *) printf 'Add to PATH: export PATH="%s:$PATH"\n' "$dest";; esac
printf '%s\n' 'Start with sibootx. To update, run this installer again. Do not use the iSH updater.'
