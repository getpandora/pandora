#!/bin/sh
# Writes a release version into Cargo.toml's [package] section.
# Usage: set-version.sh 1.2.3
# Used by the release workflow before building, and by semantic-release (.releaserc.json)
# before it commits the bumped Cargo.toml back to `main`.
set -eu

version="${1:?usage: set-version.sh <version>}"
case "$version" in
    *[!0-9A-Za-z.+-]*) echo "set-version.sh: invalid version '$version'" >&2; exit 2 ;;
esac

# Only the first `version = "..."` line: the [package] one. Dependencies use inline tables.
perl -0pi -e 's/^version = "[^"]*"/version = "'"$version"'"/m' Cargo.toml
# No `$` anchor: .gitattributes checks Cargo.toml out with CRLF line endings.
grep -q "^version = \"$version\"" Cargo.toml || {
    echo "set-version.sh: could not set version $version in Cargo.toml" >&2
    exit 1
}
