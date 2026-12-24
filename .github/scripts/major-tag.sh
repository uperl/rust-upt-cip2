#!/usr/bin/env bash
# Usage: major-tag.sh VERSION
#
# Points the major version tag of VERSION, such as `v0`, at the checked out commit,
# which is that release, and pushes it. A tag that is at a newer release stays there:
# the jobs of an older one can finish, or be run again, at any time.
#
# Needs a clone with every tag.
set -euo pipefail

version=$1
if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "$version is a pre-release or has build metadata, so no major version tag moves to it"
  exit 0
fi
tag=v${version%%.*}

# Empty if there is no such tag.
old=$(git for-each-ref --format='%(objectname)' "refs/tags/$tag")
if [ -n "$old" ]; then
  manifest=$(git show "refs/tags/$tag:Cargo.toml")
  current=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' <<< "$manifest")
  if [ -z "$current" ]; then
    echo "Cannot tell which version $tag is at" >&2
    exit 1
  fi
  newest=$(printf '%s\n' "$current" "$version" | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
  if [ "$newest" != "$version" ]; then
    echo "$tag stays at $current, which is newer than $version"
    exit 0
  fi
fi

# The lease makes this fail if the tag has moved since it was fetched.
git push --force-with-lease="refs/tags/$tag:$old" origin "HEAD^{commit}:refs/tags/$tag"
echo "$tag is at $version"
