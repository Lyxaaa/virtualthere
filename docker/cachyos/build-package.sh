#!/bin/bash
# Runs inside the builder image as user `builder`, with the repository unpacked in ~/src.
# Builds the package with makepkg (which runs cargo fetch/build/test), regenerates .SRCINFO,
# runs namcap, and leaves the results in /out.
set -euo pipefail
cd ~/src/packaging/arch
rustc --version
cargo --version
command -v rustup >/dev/null && { echo "rustup must not be installed"; exit 1; } || true
makepkg --syncdeps --noconfirm --cleanbuild --log
makepkg --printsrcinfo > .SRCINFO
echo "---- namcap PKGBUILD"
namcap PKGBUILD || true
for p in ./*.pkg.tar.zst; do
  echo "---- namcap $p"
  namcap "$p" || true
done
cp ./*.pkg.tar.zst .SRCINFO PKGBUILD /out/
