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
LINUX_TARGET=x86_64-unknown-linux-gnu
LINUX_PACKAGE=HomoKuZel-Linux-x64
linux_binary=homokuzel-$LINUX_TARGET

# The updater wants the bare binary.
tar -xzf "$LINUX_PACKAGE.tar.gz" -O "$LINUX_PACKAGE/homokuzel" > "$linux_binary"
jq -n --arg commit "$commit" --arg target "$LINUX_TARGET" --arg file "$linux_binary" \
    --arg sha256 "$(sha256sum "$linux_binary" | cut -d ' ' -f 1)" \
    '{commit: $commit, assets: {($target): {file: $file, sha256: $sha256}}}' > "$MANIFEST"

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
gh release upload "$TAG" --clobber ./*.tar.gz ./*.zip ./*.exe "$linux_binary"
# Last, so that it never announces a binary that isn't there yet.
gh release upload "$TAG" --clobber "$MANIFEST"
