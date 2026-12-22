#!/usr/bin/env bash
# Packs the genki binaries built by kana-anki.yml for a release, with checksums.
#
# Usage: scripts/package-genki.sh <tag> <artifacts-dir> <out-dir>
#
# <artifacts-dir> holds genki-Linux/, genki-macOS/ and genki-Windows/.
set -euo pipefail

[[ $# -eq 3 ]] || {
	echo "Usage: scripts/package-genki.sh <tag> <artifacts-dir> <out-dir>" >&2
	exit 2
}
tag="$1"
repo="$(cd "$(dirname "$0")/.." && pwd)"
artifacts="$(cd "$2" && pwd)"
mkdir -p "$3"
out="$(cd "$3" && pwd)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# pack ARTIFACT BINARY ARCHIVE
pack() {
	local dir="$work/$1"
	mkdir "$dir"
	# Workflow artifacts lose the executable bit.
	install -m 755 "$artifacts/$1/$2" "$dir/$2"
	# The licences of genki and of the font built into it go along.
	install -m 644 "$repo/kana-anki/LICENSE" "$repo/kana-anki/README.md" \
		"$repo/fyne/fonts/OFL-NotoSansCJK.txt" "$dir/"
	case "$3" in
	*.zip) (cd "$dir" && 7z a -tzip "$out/$3" . >/dev/null) ;;
	*) tar -C "$dir" -cJf "$out/$3" . ;;
	esac
	(cd "$out" && sha256sum "$3" >"$3.sha256")
}

pack genki-Linux genki "$tag-linux-x64.tar.xz"
pack genki-macOS genki "$tag-macos-arm64.tar.xz"
pack genki-Windows genki.exe "$tag-windows-x64.zip"
