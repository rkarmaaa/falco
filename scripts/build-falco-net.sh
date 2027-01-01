#!/usr/bin/env bash
# Compila falco-net: il servizio di rete di Falco per macOS (ADR 0020), cioè `tailscaled` open
# source (BSD-3) con la CLI nello stesso file, alla versione fissata qui. Serve solo Go.
# Uso: scripts/build-falco-net.sh [arm64|amd64|universal]   (default: universal)
# In CI in due passi: `compile` (anche su Linux, è Go puro) e `package` (su Mac: unione e firma).
# Risultato: target/macos-helpers/falco-net e la sua licenza.
set -euo pipefail

version="1.106.8"
root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/target/macos-helpers"
work="$root/target/falco-net"
arch="${1:-universal}"
case "$arch" in
  universal | compile | package) archs=(arm64 amd64) ;;
  *) archs=("$arch") ;;
esac

mkdir -p "$out" "$work"
bins=()
for a in "${archs[@]}"; do bins+=("$work/falco-net-$a"); done

if [[ "$arch" != package ]]; then
  command -v go >/dev/null || { echo "Serve Go: https://go.dev/dl/" >&2; exit 1; }
  # Go verifica i sorgenti con la somma pubblica (sum.golang.org)
  src="$(cd "$work" && go mod download -json "tailscale.com@v$version" | sed -n 's/.*"Dir": "\(.*\)".*/\1/p')"
  [[ -d "$src" ]] || { echo "sorgenti di Tailscale $version non scaricati" >&2; exit 1; }
  install -m 644 "$src/LICENSE" "$work/LICENSE"
  for a in "${archs[@]}"; do
    (cd "$src" && CGO_ENABLED=0 GOOS=darwin GOARCH="$a" go build -trimpath -tags ts_include_cli \
      -ldflags "-s -w -X tailscale.com/version.longStamp=$version-falco -X tailscale.com/version.shortStamp=$version" \
      -o "$work/falco-net-$a" ./cmd/tailscaled)
  done
fi
if [[ "$arch" == compile ]]; then
  echo "ok  ${bins[*]} ($version)"
  exit 0
fi

lipo -create -output "$out/falco-net" "${bins[@]}"
# Go non firma il binario Intel compilato da un Mac ARM: senza firma codesign rifiuta tutta Falco.app
codesign --force --sign - --identifier app.falco.net "$out/falco-net"
codesign --verify --strict "$out/falco-net"
install -m 644 "$work/LICENSE" "$out/falco-net-LICENSE.txt"
echo "ok  $out/falco-net ($version, $(lipo -archs "$out/falco-net"))"
