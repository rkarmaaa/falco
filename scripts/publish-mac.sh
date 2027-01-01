#!/usr/bin/env bash
# Aggiunge il pacchetto Mac a una release già pubblicata: .dmg, .app.tar.gz firmato e le voci darwin
# di latest.json. Uso: scripts/publish-mac.sh <tag> <cartella>   (servono gh, node e GH_TOKEN)
set -euo pipefail

tag="$1"
dir="$2"
version="${tag#beta-}"
name="Falco_${version#v}_universal"
for f in "$name.dmg" "$name.app.tar.gz" "$name.app.tar.gz.sig"; do
  [[ -s "$dir/$f" ]] || { echo "manca $f: il pacchetto non è della versione di $tag" >&2; exit 1; }
done
gh release upload "$tag" "$dir/$name.dmg" "$dir/$name.app.tar.gz" "$dir/$name.app.tar.gz.sig" --clobber
tmp="$(mktemp -d)"
gh release download "$tag" --pattern latest.json --dir "$tmp"
# Le due architetture puntano allo stesso pacchetto universale
node -e '
  const fs = require("fs");
  const [file, sig, url] = process.argv.slice(1);
  const m = JSON.parse(fs.readFileSync(file, "utf8"));
  const entry = { signature: fs.readFileSync(sig, "utf8").trim(), url };
  m.platforms["darwin-aarch64"] = entry;
  m.platforms["darwin-x86_64"] = entry;
  fs.writeFileSync(file, JSON.stringify(m, null, 2));
' "$tmp/latest.json" "$dir/$name.app.tar.gz.sig" \
  "https://github.com/${GITHUB_REPOSITORY}/releases/download/$tag/$name.app.tar.gz"
gh release upload "$tag" "$tmp/latest.json" --clobber
