#!/usr/bin/env bash
# Nightly checks that need no compiler, macOS host or network: synthetic archive/plist/sign suites,
# Arch handoff launcher test, and `bash -n` over every Nightly shell script.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
cd "$ROOT"

python3 packaging/nightly-archive-tests.py
python3 packaging/macos/nightly_plist_tests.py
python3 packaging/macos/nightly_sign_tests.py
bash packaging/linux/nightly-arch-tar-test.sh

for script in \
  packaging/nightly-common.sh \
  packaging/linux/package.sh \
  packaging/linux/flatpak-bundle.sh \
  packaging/linux/flatpak-oci.sh \
  packaging/linux/nightly.sh \
  packaging/linux/nightly-launch.sh \
  packaging/linux/nightly-arch-launch.sh \
  packaging/linux/nightly-arch-tar.sh \
  packaging/macos/nightly.sh \
  packaging/macos/nightly-lib.sh \
  packaging/macos/nightly-sign.sh \
  packaging/macos/nightly-verify.sh; do
  bash -n "$script"
done

echo "Nightly checks passed"
