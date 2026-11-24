#!/bin/sh
# Write latest.json, Oscar's release manifest, for one release from its
# archives. See "Release channel" in docs/operations.md for the format.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/make-manifest.sh --tag TAG --dist DIR --base-url URL [options]

Writes the release manifest (latest.json) for release TAG: an entry with
the URL (BASE-URL/<file name>), SHA-256 and size of every archive
DIR/oscar-TAG-<target>.tar.gz. A tag with a "-" (v0.3.0-beta.1) becomes the
beta entry and keeps the stable entry of --previous; a stable tag becomes
the stable entry and the beta entry too (unless --previous has a newer
beta). The manifest is not signed here: scripts/sign-release.sh does that.

  --tag TAG          the release, e.g. v0.2.0
  --dist DIR         the folder with the archives
  --base-url URL     where the archives are downloaded from (https://)
  --notes-url URL    the release notes page (optional), usually CHANGELOG.md
                     at the tag; a URL ending in CHANGELOG.md is checked:
                     --changelog must have an entry for the version
                     (`## [VERSION]`; a pre-release may use [Unreleased])
  --changelog FILE   the changelog to check (default CHANGELOG.md here)
  --min-from VER     the oldest version that may update straight to this
                     one (optional)
  --previous FILE    the manifest published now, to keep the other channel;
                     FILE.minisig must verify with --pubkey or the script stops
  --pubkey FILE      the release public key (default release/oscar-release.pub)
  --allow-older      allow an entry older than the one --previous has
  --date DATE        the manifest's date, YYYY-MM-DDTHH:MM:SSZ (default: now, UTC)
  --out FILE         where to write (default DIR/latest.json)

Needs jq and sha256sum, and minisign with --previous.
EOF
}

die() { echo "make-manifest.sh: $*" >&2; exit 1; }

root=$(cd "$(dirname "$0")/.." && pwd)
tag=""
dist=""
base_url=""
notes_url=""
changelog="$root/CHANGELOG.md"
min_from=""
previous=""
pubkey="$root/release/oscar-release.pub"
allow_older=false
date=""
out=""
while [ $# -gt 0 ]; do
    case "$1" in
        --tag|--dist|--base-url|--notes-url|--changelog|--min-from|--previous|--pubkey|--date|--out)
            [ $# -ge 2 ] || die "$1 needs a value"
            case "$1" in
                --tag) tag=$2 ;;
                --dist) dist=$2 ;;
                --base-url) base_url=${2%/} ;;
                --notes-url) notes_url=$2 ;;
                --changelog) changelog=$2 ;;
                --min-from) min_from=${2#v} ;;
                --previous) previous=$2 ;;
                --pubkey) pubkey=$2 ;;
                --date) date=$2 ;;
                --out) out=$2 ;;
            esac
            shift
            ;;
        --allow-older) allow_older=true ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
[ -n "$tag" ] && [ -n "$dist" ] && [ -n "$base_url" ] || { usage >&2; exit 2; }
case "$tag" in
    v[0-9]*.[0-9]*.[0-9]*) ;;
    *) die "--tag must be a version tag such as v0.2.0 (got '$tag')" ;;
esac
case "$tag" in
    *[!A-Za-z0-9.+-]*) die "unexpected characters in the tag '$tag'" ;;
esac
case "$base_url" in
    https://*|http://127.0.0.1:*|http://localhost:*) ;;
    *) die "--base-url must start with https:// (got '$base_url')" ;;
esac
[ -z "$min_from" ] || case "$min_from" in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) die "--min-from must be a version such as 0.2.0" ;;
esac
date=${date:-$(date -u +%Y-%m-%dT%H:%M:%SZ)}
case "$date" in
    [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9]Z) ;;
    *) die "--date must be YYYY-MM-DDTHH:MM:SSZ (got '$date')" ;;
esac
out=${out:-$dist/latest.json}
command -v jq >/dev/null 2>&1 || die "jq is needed"
command -v sha256sum >/dev/null 2>&1 || die "sha256sum is needed"

# version_gt A B: whether version A is newer than version B (semver order;
# the same rule as install.sh and `oscar update`).
version_gt() {
    awk -v a="${1#v}" -v b="${2#v}" '
    function cmp(x, y,   xn, yn) {
        xn = (x ~ /^[0-9]+$/); yn = (y ~ /^[0-9]+$/)
        if (xn && yn) return (x + 0 > y + 0) - (x + 0 < y + 0)
        if (xn) return -1
        if (yn) return 1
        return (x > y) - (x < y)
    }
    function pre(v) { return index(v, "-") ? substr(v, index(v, "-") + 1) : "" }
    function core(v) { return index(v, "-") ? substr(v, 1, index(v, "-") - 1) : v }
    BEGIN {
        sub(/\+.*/, "", a); sub(/\+.*/, "", b)
        split(core(a), A, "."); split(core(b), B, ".")
        for (i = 1; i <= 3; i++) { c = cmp(A[i] + 0 "", B[i] + 0 ""); if (c) exit (c > 0 ? 0 : 1) }
        p = pre(a); q = pre(b)
        if (p == q) exit 1
        if (p == "") exit 0
        if (q == "") exit 1
        np = split(p, P, "."); nq = split(q, Q, ".")
        for (i = 1; i <= np && i <= nq; i++) { c = cmp(P[i], Q[i]); if (c) exit (c > 0 ? 0 : 1) }
        exit (np > nq ? 0 : 1)
    }'
}

version=${tag#v}

# Release notes in CHANGELOG.md: the manifest links there, so the entry must
# exist before the manifest is written.
case "$notes_url" in
    */CHANGELOG.md|*/CHANGELOG.md\#*)
        [ -f "$changelog" ] || die "$changelog is missing (the notes URL points at a changelog)"
        if ! awk -v want="## [$version]" 'index($0, want) == 1 { found = 1 } END { exit !found }' "$changelog"; then
            case "$version" in
                *-*)
                    awk 'index($0, "## [Unreleased]") == 1 { found = 1 } END { exit !found }' "$changelog" \
                        || die "$changelog has no entry for $version (nor [Unreleased])"
                    ;;
                *) die "$changelog has no entry for $version: add it before releasing" ;;
            esac
        fi
        ;;
esac

assets='{}'
count=0
for f in "$dist"/oscar-"$tag"-*.tar.gz; do
    [ -f "$f" ] || continue
    name=${f##*/}
    target=${name#oscar-"$tag"-}
    target=${target%.tar.gz}
    case "$target" in
        *-*-*) ;;
        *) die "$name does not name a target triple" ;;
    esac
    sha=$(sha256sum "$f" | cut -d ' ' -f 1)
    size=$(wc -c < "$f" | tr -d ' ')
    assets=$(printf '%s' "$assets" | jq -c --arg t "$target" --arg url "$base_url/$name" \
        --arg sha "$sha" --argjson size "$size" '. + {($t): {url: $url, sha256: $sha, size: $size}}')
    count=$((count + 1))
done
[ "$count" -gt 0 ] || die "there are no archives $dist/oscar-$tag-*.tar.gz"

entry=$(jq -cn --arg v "$version" --arg tag "$tag" --arg date "$date" --arg notes "$notes_url" \
    --arg min "$min_from" --argjson assets "$assets" \
    '{version: $v, tag: $tag, date: $date}
     + (if $notes == "" then {} else {notes_url: $notes} end)
     + (if $min == "" then {} else {min_from: $min} end)
     + {assets: $assets}')

stable=null
beta=null
if [ -n "$previous" ]; then
    command -v minisign >/dev/null 2>&1 || die "minisign is needed to check --previous"
    [ -f "$previous.minisig" ] || die "$previous.minisig is missing: the previous manifest is kept only when its signature verifies"
    minisign -Vq -p "$pubkey" -m "$previous" -x "$previous.minisig" >/dev/null 2>&1 \
        || die "the signature of $previous does not verify with $pubkey"
    jq -e '.schema == 1 and .name == "oscar"' "$previous" >/dev/null 2>&1 \
        || die "$previous is not an Oscar release manifest (format 1)"
    stable=$(jq -c '.channels.stable // null' "$previous")
    beta=$(jq -c '.channels.beta // null' "$previous")
fi

case "$tag" in
    *-*) channel=beta ;;
    *) channel=stable ;;
esac
if [ "$channel" = beta ]; then
    current=$beta
else
    current=$stable
fi
current_v=$(printf '%s' "$current" | jq -r '.version // empty')
if [ -n "$current_v" ] && version_gt "$current_v" "$version" && ! $allow_older; then
    die "the published $channel release ($current_v) is newer than $version; not going back (--allow-older does)"
fi
if [ "$channel" = beta ]; then
    beta=$entry
else
    stable=$entry
    beta_v=$(printf '%s' "$beta" | jq -r '.version // empty')
    if [ -z "$beta_v" ] || ! version_gt "$beta_v" "$version"; then
        beta=$entry
    fi
fi

mkdir -p "$(dirname "$out")"
jq -n --arg date "$date" --argjson stable "$stable" --argjson beta "$beta" \
    '{schema: 1, name: "oscar", date: $date,
      channels: ({}
        + (if $stable == null then {} else {stable: $stable} end)
        + (if $beta == null then {} else {beta: $beta} end))}' > "$out.tmp"
mv -f "$out.tmp" "$out"
echo "wrote $out ($channel: $tag, $count archives, dated $date)"
