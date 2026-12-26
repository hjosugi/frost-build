#!/usr/bin/env bash
# Prepare a release commit: bump the workspace version, stamp the CHANGELOG
# and refresh the lockfile.
#
# This deliberately does not create or push a tag. The tag, the three platform
# archives and the GitHub release all come from .github/workflows/release.yml,
# which can be started from the Actions UI or with:
#
#     gh workflow run release.yml -f version=X.Y.Z
#
# A prerelease version (for example 0.18.0-alpha.1) is allowed; its GitHub
# release is marked as a prerelease.
#
# so cutting a release never depends on what a particular laptop can push.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

usage() {
  cat <<'EOF'
Usage: scripts/release.sh <version> [--push]

  <version>   X.Y.Z or X.Y.Z-prerelease, optionally prefixed with v.
  --push      Push the current branch after committing.

Then open a PR, merge it, and run the Release workflow for the same version.
EOF
}

version=""
push=0
while [ $# -gt 0 ]; do
  case "$1" in
    --push) push=1 ;;
    -h | --help)
      usage
      exit 0
      ;;
    -*)
      echo "release.sh: unknown option '$1'" >&2
      usage >&2
      exit 2
      ;;
    *)
      if [ -n "$version" ]; then
        echo "release.sh: version given twice" >&2
        usage >&2
        exit 2
      fi
      version="${1#v}"
      ;;
  esac
  shift
done

if [ -z "$version" ]; then
  usage >&2
  exit 2
fi

# Numeric identifiers cannot have leading zeroes. An alphanumeric
# prerelease identifier may start with any number of digits.
number='(0|[1-9][0-9]*)'
identifier="($number|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
release_version="^$number[.]$number[.]$number(-$identifier([.]$identifier)*)?$"
if ! printf '%s' "$version" | LC_ALL=C grep -Eq "$release_version"; then
  echo "release.sh: '$version' is not a semver version (X.Y.Z or X.Y.Z-prerelease)" >&2
  exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
  echo "release.sh: the working tree has uncommitted changes; commit or stash them first" >&2
  exit 1
fi

current="$(awk '
  /^\[workspace\.package\]/ { in_section = 1; next }
  /^\[/                     { in_section = 0 }
  in_section && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' Cargo.toml)"

if [ "$current" = "$version" ]; then
  echo "release.sh: Cargo.toml is already at $version" >&2
  exit 1
fi

if grep -q "^## \[${version}\] - " CHANGELOG.md; then
  echo "release.sh: CHANGELOG.md already has a $version section" >&2
  exit 1
fi

# A release with an empty Unreleased section ships nothing anyone can read.
unreleased="$(awk '
  /^## \[Unreleased\]/ { in_section = 1; next }
  /^## \[/             { in_section = 0 }
  in_section           { print }
' CHANGELOG.md | tr -d '[:space:]')"
if [ -z "$unreleased" ]; then
  echo "release.sh: CHANGELOG.md has nothing under '## [Unreleased]'" >&2
  exit 1
fi

# The changelog records versions, not pull-request titles: a dependabot branch
# can resolve to a newer patch than the one its title named. Compare the
# lockfile with the last release so an inaccurate entry never gets stamped.
if git describe --tags --abbrev=0 --match 'v[0-9]*' >/dev/null 2>&1; then
  if ! python3 scripts/release_changes.py --check; then
    echo "release.sh: record the dependency bumps above under '## [Unreleased]' first" >&2
    exit 1
  fi
fi

echo "Releasing ${current} -> ${version}"

# The workspace version and the path-dependency pins move together; leaving one
# behind produces a workspace that resolves to the previous release.
perl -pi -e "s/^version = \"\Q${current}\E\"$/version = \"${version}\"/" Cargo.toml
perl -pi -e "s/\{ version = \"\Q${current}\E\", path = \"crates\//{ version = \"${version}\", path = \"crates\//" Cargo.toml

remaining="$(grep -c "\"${current}\"" Cargo.toml || true)"
if [ "$remaining" != "0" ]; then
  echo "release.sh: Cargo.toml still mentions ${current} after the bump:" >&2
  grep -n "\"${current}\"" Cargo.toml >&2
  exit 1
fi

# Cargo.lock records the workspace member versions too, and `--locked` builds
# in CI fail if it is stale.
#
# Dependabot bumps are often merged on GitHub, so the crates behind the new
# lockfile may not be in this machine's cache; the offline refresh then cannot
# resolve them. Fall back to the network rather than making the release depend
# on what happened to have been fetched locally.
if ! cargo update --workspace --offline >/dev/null 2>&1; then
  cargo update --workspace >/dev/null
fi

# This repository builds itself through ./frostw, so the version it requires is
# the version it is about to publish. Between this commit and the Release
# workflow finishing, ./frostw has nothing to download and says so; `task
# bootstrap` is the path that needs no release at all.
printf '%s\n' "$version" >.frost-version

awk -v header="## [${version}] - $(date -u +%Y-%m-%d)" '
  !stamped && /^## \[Unreleased\]$/ { print; print ""; print header; stamped = 1; next }
  { print }
' CHANGELOG.md >CHANGELOG.md.tmp && mv CHANGELOG.md.tmp CHANGELOG.md

git add Cargo.toml Cargo.lock CHANGELOG.md .frost-version
git commit -q -m "Release ${version}"
echo "Committed: $(git log --oneline -1)"

if [ "$push" = "1" ]; then
  branch="$(git rev-parse --abbrev-ref HEAD)"
  git push -u origin "$branch"
fi

cat <<EOF

Next:
  1. Open a PR for this commit and merge it into the default branch.
  2. Publish the release (no local tag needed):
       gh workflow run release.yml -f version=${version}
EOF
