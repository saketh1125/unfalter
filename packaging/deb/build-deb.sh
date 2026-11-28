#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 3 ]]; then
  echo "Usage: $0 <version> <binary-path> <out-dir>" >&2
  exit 2
fi

VERSION="$1"
BINARY="$2"
OUT_DIR="$3"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PKG_DIR="$(mktemp -d)"
trap 'rm -rf "$PKG_DIR"' EXIT

STAGE="$PKG_DIR/unfalter_${VERSION}_amd64"
mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/doc/unfalter"

install -m 0755 "$BINARY" "$STAGE/usr/bin/unfalter"
install -m 0644 "$ROOT/LICENSE" "$ROOT/README.md" "$ROOT/SECURITY.md" "$STAGE/usr/share/doc/unfalter/"
install -m 0644 "$ROOT/docs/"{compatibility-matrix.md,json-reference.md,install-and-uninstall.md,sample-report.html} \
  "$STAGE/usr/share/doc/unfalter/"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: unfalter
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: amd64
Maintainer: Unfalter Contributors <https://github.com/saketh1125/unfalter>
License: GPL-3.0-or-later
Description: Local-first system longevity utility (read-only preview)
 Inspects system volume space, battery capacity, local history, and
 bounded CPU calibration baselines without requiring root privileges.
EOF

mkdir -p "$OUT_DIR"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT_DIR/unfalter_${VERSION}_amd64.deb"
