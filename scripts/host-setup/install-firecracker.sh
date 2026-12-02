#!/usr/bin/env bash
# Downloads the Firecracker + jailer binaries into ~/sandkiln-tools/bin and
# verifies the release tarball against a pinned SHA-256 before extracting it.
# Requires KVM access (/dev/kvm, rw) on the host running this.
#
# The default release is pinned below with the digest of each architecture's
# tarball (the values GitHub publishes next to the release as
# firecracker-<version>-<arch>.tgz.sha256.txt). To use another release, set
# both FIRECRACKER_VERSION and FIRECRACKER_SHA256 (the digest of that
# release's tarball for this architecture); a version without a digest is
# refused rather than installed unverified.
#
# Usage: scripts/host-setup/install-firecracker.sh [dest-dir]

set -euo pipefail

PINNED_VERSION="v1.18.0"
PINNED_SHA256_x86_64="1ac8eec866dd5eea14efecf6323e22b23eea24054545338a5b34bc5bca6623cd"
PINNED_SHA256_aarch64="2a6130ff0338901ff9d7fbd73ce046c6b1c6123889dc84a34d678aa53bd0c0c2"

VERSION="${FIRECRACKER_VERSION:-$PINNED_VERSION}"
ARCH="$(uname -m)"
DEST="${1:-$HOME/sandkiln-tools}"

EXPECTED_SHA256="${FIRECRACKER_SHA256:-}"
if [ -z "$EXPECTED_SHA256" ] && [ "$VERSION" = "$PINNED_VERSION" ]; then
  case "$ARCH" in
    x86_64) EXPECTED_SHA256="$PINNED_SHA256_x86_64" ;;
    aarch64) EXPECTED_SHA256="$PINNED_SHA256_aarch64" ;;
  esac
fi
if [ -z "$EXPECTED_SHA256" ]; then
  echo "no pinned SHA-256 for Firecracker $VERSION on $ARCH." >&2
  echo "Set FIRECRACKER_SHA256 to the digest from the release's firecracker-$VERSION-$ARCH.tgz.sha256.txt." >&2
  exit 1
fi

mkdir -p "$DEST/bin"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

curl -fL -o "$TMP/firecracker.tgz" \
  "https://github.com/firecracker-microvm/firecracker/releases/download/${VERSION}/firecracker-${VERSION}-${ARCH}.tgz"

ACTUAL_SHA256="$(sha256sum "$TMP/firecracker.tgz" | cut -d' ' -f1)"
if [ "$ACTUAL_SHA256" != "$EXPECTED_SHA256" ]; then
  echo "SHA-256 mismatch for the Firecracker $VERSION tarball:" >&2
  echo "  expected $EXPECTED_SHA256" >&2
  echo "  got      $ACTUAL_SHA256" >&2
  exit 1
fi

tar xzf "$TMP/firecracker.tgz" -C "$TMP"

RELEASE_DIR="$TMP/release-${VERSION}-${ARCH}"
cp "$RELEASE_DIR/firecracker-${VERSION}-${ARCH}" "$DEST/bin/firecracker"
cp "$RELEASE_DIR/jailer-${VERSION}-${ARCH}" "$DEST/bin/jailer"
chmod +x "$DEST/bin/firecracker" "$DEST/bin/jailer"

"$DEST/bin/firecracker" --version
