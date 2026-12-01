#!/bin/sh
# Publishes the built artifacts as the rolling release that installed apps
# update from (src/updater.rs). Run by CI from the artifact directory.
#
# Usage: publish_release.sh <commit> <branch>   (needs gh, jq and GH_TOKEN)
# With DRY_RUN set, it only prepares the files.
set -eu

commit=$1
branch=$2

# Tag and manifest name must match src/updater.rs.
TAG=continuous
MANIFEST=update.json
LINUX_PACKAGE=HomoKuZel-Linux-x64
# Bare binaries for the updater, by target. The macOS one comes from the build
# job, unlike the one in the .app signed on its own.
LINUX_TARGET=x86_64-unknown-linux-gnu
LINUX_BINARY=homokuzel-$LINUX_TARGET
WINDOWS_TARGET=x86_64-pc-windows-msvc
WINDOWS_BINARY=homokuzel.exe
MACOS_TARGET=aarch64-apple-darwin
MACOS_BINARY=homokuzel-$MACOS_TARGET

# Adds a target's binary to the manifest.
add_asset() {
    jq --arg target "$1" --arg file "$2" --arg sha256 "$(sha256sum "$2" | cut -d ' ' -f 1)" \
        '.assets[$target] = {file: $file, sha256: $sha256}' "$MANIFEST" > "$MANIFEST.new"
    mv "$MANIFEST.new" "$MANIFEST"
}

tar -xzf "$LINUX_PACKAGE.tar.gz" -O "$LINUX_PACKAGE/homokuzel" > "$LINUX_BINARY"
jq -n --arg commit "$commit" '{commit: $commit, assets: {}}' > "$MANIFEST"
add_asset "$LINUX_TARGET" "$LINUX_BINARY"
add_asset "$WINDOWS_TARGET" "$WINDOWS_BINARY"
add_asset "$MACOS_TARGET" "$MACOS_BINARY"

if [ -n "${DRY_RUN:-}" ]; then
    exit 0
fi

# A run that was overtaken (or re-run later) must not publish an old build.
head=$(gh api "repos/$GITHUB_REPOSITORY/commits/$branch" --jq .sha)
if [ "$head" != "$commit" ]; then
    echo "Not publishing $commit: $branch is at $head"
    exit 0
fi

if gh release view "$TAG" > /dev/null 2>&1; then
    gh api --method PATCH "repos/$GITHUB_REPOSITORY/git/refs/tags/$TAG" -f sha="$commit" -F force=true > /dev/null
    gh release edit "$TAG" --notes "Build of $commit"
else
    gh release create "$TAG" --target "$commit" --title "Latest build" --notes "Build of $commit"
fi
gh release upload "$TAG" --clobber ./*.tar.gz ./*.zip \
    "$LINUX_BINARY" "$WINDOWS_BINARY" "$MACOS_BINARY"
# Last, so that it never announces a binary that isn't there yet.
gh release upload "$TAG" --clobber "$MANIFEST"
