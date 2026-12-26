#!/bin/sh
# Install a published FrostBuild release into a user-owned prefix.
#
# The archive is downloaded to a temporary directory, verified against the
# release's SHA256SUMS, unpacked and smoke-tested before the prefix is touched.
# Network, OS and architecture overrides exist so this exact script can be
# exercised against a local fixture without trusting the network in CI.
#
# The checksum proves the archive is the one the release lists. It cannot
# prove who published that list: anyone able to replace release assets can
# replace both. Two opt-in checks close that gap and are off by default only
# because each needs a tool this script cannot assume is installed:
#   --verify-signature   cosign checks the keyless Sigstore signature on
#                        SHA256SUMS, which only release.yml running in this
#                        repository on main or a release tag can produce
#   --verify-provenance  gh checks the archive's SLSA build provenance

set -eu

program=${0##*/}
version=
prefix=${FROST_INSTALL_PREFIX:-${HOME:?HOME is not set}/.local}
api_url=${FROST_INSTALL_API_URL:-https://api.github.com/repos/hjosugi/frost-build/releases/latest}
release_base=${FROST_INSTALL_RELEASE_BASE_URL:-https://github.com/hjosugi/frost-build/releases/download}
repository=hjosugi/frost-build
verify_signature=${FROST_INSTALL_VERIFY_SIGNATURE:-0}
verify_provenance=${FROST_INSTALL_VERIFY_PROVENANCE:-0}
# Which workflow must have signed the release. Only the release dry run
# changes these, to point an installer test at its own signatures.
signer_workflow=${FROST_INSTALL_SIGNER_WORKFLOW:-.github/workflows/release.yml}
signer_ref=${FROST_INSTALL_SIGNER_REF_REGEXP:-}
[ -n "$signer_ref" ] || signer_ref='refs/(heads/main|tags/v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?)'

say() {
    printf '%s: %s\n' "$program" "$1" >&2
}

die() {
    say "$1"
    exit 2
}

usage() {
    cat <<'EOF'
Install a checksum-verified FrostBuild release.

Usage: install.sh [--version VERSION] [--prefix DIR] [--verify-signature] [--verify-provenance]

Options:
  --version VERSION      Pin a release, including a prerelease such as 0.18.0-alpha.1
  --prefix DIR         Install under DIR (default: $HOME/.local)
  --verify-signature   Also require SHA256SUMS to carry the release workflow's
                       keyless Sigstore signature (needs cosign on PATH;
                       FROST_INSTALL_VERIFY_SIGNATURE=1 does the same)
  --verify-provenance  Also require the archive's GitHub SLSA provenance
                       attestation (needs an authenticated gh on PATH;
                       FROST_INSTALL_VERIFY_PROVENANCE=1 does the same)
  -h, --help           Show this help

By default the archive is checked against the release's SHA256SUMS only.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
    --version)
        [ "$#" -ge 2 ] || die "--version needs a version"
        version=$2
        shift 2
        ;;
    --version=*) version=${1#*=}; shift ;;
    --prefix)
        [ "$#" -ge 2 ] || die "--prefix needs a directory"
        prefix=$2
        shift 2
        ;;
    --prefix=*) prefix=${1#*=}; shift ;;
    --verify-signature) verify_signature=1; shift ;;
    --verify-provenance) verify_provenance=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *) die "unknown option '$1'" ;;
    esac
done

case "$prefix" in
'') die "the install prefix cannot be empty" ;;
esac

# A typo here must not quietly install without the check that was asked for.
case "$verify_signature" in
0 | 1) ;;
*) die "FROST_INSTALL_VERIFY_SIGNATURE must be 0 or 1, not '$verify_signature'" ;;
esac
case "$verify_provenance" in
0 | 1) ;;
*) die "FROST_INSTALL_VERIFY_PROVENANCE must be 0 or 1, not '$verify_provenance'" ;;
esac
# Checked before anything is downloaded: a requested check that cannot run
# is a refusal, never a silent downgrade to the checksum alone.
if [ "$verify_signature" = 1 ] && ! command -v cosign >/dev/null 2>&1; then
    die "--verify-signature needs cosign on PATH (https://docs.sigstore.dev/cosign/system_config/installation/); nothing was installed"
fi
if [ "$verify_provenance" = 1 ] && ! command -v gh >/dev/null 2>&1; then
    die "--verify-provenance needs the GitHub CLI (gh) on PATH; nothing was installed"
fi

if command -v curl >/dev/null 2>&1; then
    fetch() { curl --fail --location --silent --show-error --output "$2" -- "$1"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget --quiet --output-document "$2" -- "$1"; }
else
    die "neither curl nor wget is available"
fi

if command -v sha256sum >/dev/null 2>&1; then
    sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    die "neither sha256sum nor shasum is available; an unverified download will not be installed"
fi

temporary_parent=${TMPDIR:-/tmp}
staging=$(mktemp -d "${temporary_parent%/}/frost-install.XXXXXX") ||
    die "cannot create a temporary directory under $temporary_parent"
publish=
cleanup() {
    rm -rf "$staging"
    if [ -n "$publish" ]; then
        rm -rf "$publish"
    fi
}
trap cleanup EXIT HUP INT TERM

if [ -z "$version" ]; then
    fetch "$api_url" "$staging/latest.json" || die "cannot query the latest FrostBuild release"
    if grep -Eq '"(draft|prerelease)"[[:space:]]*:[[:space:]]*true' "$staging/latest.json"; then
        die "the latest release response is a draft or prerelease"
    fi
    version=$(
        tr -d '\r\n' <"$staging/latest.json" |
            sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"v\([^"]*\)".*/\1/p'
    )
    # Never opt a default installation into the preview channel.
    case "$version" in
    ''|*-*) die "the latest release response names no stable vX.Y.Z tag" ;;
    esac
fi

# Numeric identifiers cannot have leading zeroes. An alphanumeric
# prerelease identifier may start with any number of digits.
number='(0|[1-9][0-9]*)'
identifier="($number|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
release_version="^$number[.]$number[.]$number(-$identifier([.]$identifier)*)?$"
printf '%s' "$version" | LC_ALL=C grep -Eq "$release_version" ||
    die "'$version' is not an X.Y.Z or X.Y.Z-prerelease version"

system=${FROST_INSTALL_OS:-$(uname -s)}
machine=${FROST_INSTALL_ARCH:-$(uname -m)}
case "$system/$machine" in
Linux/x86_64 | Linux/amd64) triple=x86_64-unknown-linux-musl ;;
Darwin/arm64 | Darwin/aarch64) triple=aarch64-apple-darwin ;;
Darwin/x86_64) triple=x86_64-apple-darwin ;;
*)
    die "no published FrostBuild release for $system $machine (supported: x86_64 Linux, arm64/x86_64 macOS)"
    ;;
esac

archive="frostbuild-v${version}-${triple}.tar.gz"
release_url="${release_base%/}/v${version}"
say "downloading frost $version ($triple)"
fetch "$release_url/SHA256SUMS" "$staging/SHA256SUMS" ||
    die "cannot download $release_url/SHA256SUMS"

if [ "$verify_signature" = 1 ]; then
    fetch "$release_url/SHA256SUMS.sigstore.json" "$staging/SHA256SUMS.sigstore.json" ||
        die "cannot download $release_url/SHA256SUMS.sigstore.json; release $version may predate signed releases"
    escaped_workflow=$(printf '%s' "$signer_workflow" | sed 's/[].[^$*+?(){}|\\]/\\&/g')
    identity="^https://github\\.com/$repository/$escaped_workflow@$signer_ref\$"
    if ! cosign verify-blob \
        --bundle "$staging/SHA256SUMS.sigstore.json" \
        --certificate-identity-regexp "$identity" \
        --certificate-oidc-issuer https://token.actions.githubusercontent.com \
        "$staging/SHA256SUMS" >"$staging/cosign.log" 2>&1; then
        cat "$staging/cosign.log" >&2
        die "SHA256SUMS is not signed by $repository's $signer_workflow; nothing was installed"
    fi
    say "SHA256SUMS signature verified ($repository $signer_workflow)"
fi

expected=$(
    awk -v want="$archive" '
        { name = $2; sub(/^[*]/, "", name) }
        name == want { print $1; exit }
    ' "$staging/SHA256SUMS"
)
[ -n "$expected" ] || die "release $version publishes no checksum for $archive"
printf '%s' "$expected" | grep -Eq '^[0-9a-fA-F]{64}$' ||
    die "release $version publishes an invalid checksum for $archive"

fetch "$release_url/$archive" "$staging/$archive" ||
    die "cannot download $release_url/$archive"
actual=$(sha256_of "$staging/$archive")
if [ "$actual" != "$expected" ]; then
    say "checksum mismatch for $archive"
    say "  expected $expected"
    say "  got      $actual"
    die "the download was discarded and nothing was installed"
fi

if [ "$verify_provenance" = 1 ]; then
    provenance="frostbuild-v${version}.intoto.jsonl"
    fetch "$release_url/$provenance" "$staging/$provenance" ||
        die "cannot download $release_url/$provenance; release $version may predate attested releases"
    if ! gh attestation verify "$staging/$archive" \
        --bundle "$staging/$provenance" \
        --repo "$repository" \
        --signer-workflow "$repository/$signer_workflow" >"$staging/gh.log" 2>&1; then
        cat "$staging/gh.log" >&2
        die "$archive has no valid provenance from $repository's $signer_workflow; nothing was installed"
    fi
    say "build provenance verified ($repository $signer_workflow)"
fi

tar -xzf "$staging/$archive" -C "$staging" || die "cannot unpack $archive"
unpacked="$staging/frostbuild-v${version}-${triple}"
[ -x "$unpacked/frost" ] || die "$archive contains no executable frost"
[ -x "$unpacked/frostd" ] || die "$archive contains no executable frostd"
reported=$("$unpacked/frost" --version 2>/dev/null || true)
[ "$reported" = "frost $version" ] ||
    die "$archive reports '$reported' instead of 'frost $version'"
[ -f "$unpacked/share/man/man1/frost.1" ] || die "$archive contains no frost.1"
for page in "$unpacked"/share/man/man1/*.1; do
    [ -f "$page" ] || die "$archive contains an invalid man page set"
done
[ -f "$unpacked/share/completions/frost.bash" ] || die "$archive contains no bash completion"
[ -f "$unpacked/share/completions/_frost" ] || die "$archive contains no zsh completion"
[ -f "$unpacked/share/completions/frost.fish" ] || die "$archive contains no fish completion"

# The verified tree is complete. Only now create the destination, then stage
# every installed file on the destination filesystem before atomic renames.
mkdir -p "$prefix"
publish="$prefix/.frost-install.$$"
(umask 077 && mkdir "$publish") || die "cannot stage files under $prefix"

mkdir -p "$publish/bin" "$publish/share/man/man1" \
    "$publish/share/bash-completion/completions" \
    "$publish/share/zsh/site-functions" \
    "$publish/share/fish/vendor_completions.d"
cp "$unpacked/frost" "$unpacked/frostd" "$publish/bin/"
chmod 755 "$publish/bin/frost" "$publish/bin/frostd"
for page in "$unpacked"/share/man/man1/*.1; do
    cp "$page" "$publish/share/man/man1/"
done
cp "$unpacked/share/completions/frost.bash" "$publish/share/bash-completion/completions/frost"
cp "$unpacked/share/completions/_frost" "$publish/share/zsh/site-functions/_frost"
cp "$unpacked/share/completions/frost.fish" "$publish/share/fish/vendor_completions.d/frost.fish"

mkdir -p "$prefix/bin" "$prefix/share/man/man1" \
    "$prefix/share/bash-completion/completions" \
    "$prefix/share/zsh/site-functions" \
    "$prefix/share/fish/vendor_completions.d"
mv -f "$publish/bin/frostd" "$prefix/bin/frostd"
for page in "$publish"/share/man/man1/*.1; do
    mv -f "$page" "$prefix/share/man/man1/${page##*/}"
done
mv -f "$publish/share/bash-completion/completions/frost" "$prefix/share/bash-completion/completions/frost"
mv -f "$publish/share/zsh/site-functions/_frost" "$prefix/share/zsh/site-functions/_frost"
mv -f "$publish/share/fish/vendor_completions.d/frost.fish" "$prefix/share/fish/vendor_completions.d/frost.fish"
# Publish the user-facing executable last: observing a new frost implies all
# of that release's companion files are already present.
mv -f "$publish/bin/frost" "$prefix/bin/frost"
rm -rf "$publish"

trap - EXIT HUP INT TERM
rm -rf "$staging"
say "installed frost $version in $prefix/bin"
case ":${PATH:-}:" in
*":$prefix/bin:"*) ;;
*) say "add $prefix/bin to PATH" ;;
esac
