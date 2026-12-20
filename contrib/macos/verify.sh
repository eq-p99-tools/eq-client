#!/bin/bash
# Smoke the extracted archive, including the executable bit and both slices.
set -euo pipefail
dist=$1
test "$(uname -m)" = "$2"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
version=$(python3 contrib/macos/info.py "$work/expected.plist")
archive="eq-client-v$version-universal-apple-darwin.zip"
(cd "$dist" && shasum -a 256 -c SHA256SUMS)
mkdir "$work/Installed apps"
ditto -x -k "$dist/$archive" "$work/Installed apps"
app="$work/Installed apps/Marginal Advantage.app"
contents="$app/Contents"
bin="$contents/MacOS/eq-client"
test -x "$bin"
codesign --verify --deep --strict --verbose=2 "$app"
cmp "$work/expected.plist" "$contents/Info.plist"
cmp LICENSE "$contents/Resources/LICENSE"
cmp THIRD-PARTY-NOTICES.md "$contents/Resources/THIRD-PARTY-NOTICES.md"
source=$(git rev-parse HEAD)
test "$(cat "$contents/Resources/SOURCE_COMMIT")" = "$source"
lipo -verify_arch arm64 x86_64 "$bin"
for arch in arm64 x86_64; do
    otool -arch "$arch" -L "$bin" | awk '
        NR > 1 && $1 !~ /^\/(usr\/lib|System\/Library)\// {print "Unexpected dependency", $0; exit 1}
        END {if (NR < 2) exit 1}'
done
cd "$work"
actual=$("$bin" --version)
echo "$actual"
test "$actual" = "eq-client $version (git $source; tracked tree clean; checkout)"
"$bin" --help >/dev/null
