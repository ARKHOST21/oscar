#!/bin/sh
# Sign a release with Oscar's minisign key, in CI or on your own machine
# (so the key never has to touch CI). See "Release channel" in
# docs/operations.md.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/sign-release.sh [options] DIR

Signs DIR/SHA256SUMS (trusted comment "oscar <tag>") and DIR/latest.json
(trusted comment "oscar latest.json <date> stable=<tag> beta=<tag>"), after
checking that the archives in DIR match SHA256SUMS and that the manifest's
entry for the release matches SHA256SUMS. Both signatures are then checked
against the release public key, so a wrong key fails here, not on users'
machines.

  --key FILE      the minisign secret key file; default: MINISIGN_SECRET_KEY,
                  which holds the key file, only its second (base64) line, or
                  the path of a file with it (a CI variable of type File)
  --pubkey FILE   the release public key (default release/oscar-release.pub)
  --tag TAG       the release (default: from the archive names in SHA256SUMS)
  --fetch TAG     first download the release's files (SHA256SUMS, latest.json,
                  the archives) from the GitLab package registry into DIR
  --upload        afterwards upload SHA256SUMS.minisig, latest.json and
                  latest.json.minisig to the package registry and link
                  SHA256SUMS.minisig from the GitLab release (needs
                  GITLAB_TOKEN, a token with the api scope)

Environment:
  MINISIGN_PASSWORD  the key's password (otherwise minisign asks for it;
                     not needed for a key made with minisign -G -W)
  GITLAB_URL         default https://gitlab.com
  GITLAB_PROJECT     default arkhost/oscar-agent
  GITLAB_TOKEN       for --upload only; never printed

Then publish the manifest: scripts/publish-manifest.sh DIR TARGET.
EOF
}

die() { echo "sign-release.sh: $*" >&2; exit 1; }

root=$(cd "$(dirname "$0")/.." && pwd)
key=""
pubkey="$root/release/oscar-release.pub"
tag=""
fetch=""
upload=false
dir=""
while [ $# -gt 0 ]; do
    case "$1" in
        --key|--pubkey|--tag|--fetch)
            [ $# -ge 2 ] || die "$1 needs a value"
            case "$1" in
                --key) key=$2 ;;
                --pubkey) pubkey=$2 ;;
                --tag) tag=$2 ;;
                --fetch) fetch=$2 ;;
            esac
            shift
            ;;
        --upload) upload=true ;;
        -h|--help) usage; exit 0 ;;
        -*) usage >&2; exit 2 ;;
        *) [ -z "$dir" ] || { usage >&2; exit 2; }; dir=$1 ;;
    esac
    shift
done
[ -n "$dir" ] || { usage >&2; exit 2; }
command -v minisign >/dev/null 2>&1 || die "minisign is needed (e.g. apt install minisign)"
command -v jq >/dev/null 2>&1 || die "jq is needed"
[ -f "$pubkey" ] || die "$pubkey is missing"
! grep -q PLACEHOLDER "$pubkey" || die "$pubkey is still the placeholder"

GITLAB_URL=${GITLAB_URL:-https://gitlab.com}
GITLAB_URL=${GITLAB_URL%/}
GITLAB_PROJECT=${GITLAB_PROJECT:-arkhost/oscar-agent}
project=$(printf '%s' "$GITLAB_PROJECT" | sed 's|/|%2F|g')
api="$GITLAB_URL/api/v4/projects/$project"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

check_tag() {
    case "$1" in
        v[0-9]*) ;;
        *) die "'$1' is not a release tag such as v0.2.0" ;;
    esac
    case "$1" in
        *[!A-Za-z0-9.+-]*) die "unexpected characters in the tag '$1'" ;;
    esac
}

# ---- fetch ----

if [ -n "$fetch" ]; then
    check_tag "$fetch"
    mkdir -p "$dir"
    packages="$api/packages/generic/oscar/${fetch#v}"
    for f in SHA256SUMS latest.json; do
        curl -fsS -o "$dir/$f" "$packages/$f" || die "could not download $f of $fetch"
    done
    for name in $(awk '{ sub(/^\*/, "", $2); print $2 }' "$dir/SHA256SUMS"); do
        case "$name" in
            oscar-"$fetch"-*.tar.gz) ;;
            *) die "SHA256SUMS lists an unexpected file: $name" ;;
        esac
        curl -fsS -o "$dir/$name" "$packages/$name" || die "could not download $name"
    done
    tag=${tag:-$fetch}
    echo "fetched $fetch into $dir"
fi

# ---- check ----

sums="$dir/SHA256SUMS"
manifest="$dir/latest.json"
[ -f "$sums" ] || die "$sums is missing"
[ -f "$manifest" ] || die "$manifest is missing"
if [ -z "$tag" ]; then
    tag=$(awk '{
        n = $2; sub(/^\*/, "", n)
        if (n ~ /^oscar-v.*-unknown-linux-musl\.tar\.gz$/) {
            sub(/^oscar-/, "", n); sub(/-(x86_64|aarch64)-unknown-linux-musl\.tar\.gz$/, "", n)
            print n; exit
        }
    }' "$sums")
fi
check_tag "$tag"

checked=0
while read -r hash name; do
    name=${name#\*}
    [ -n "$name" ] || continue
    [ -f "$dir/$name" ] || continue
    [ "$(sha256sum "$dir/$name" | cut -d ' ' -f 1)" = "$hash" ] || die "$name does not match SHA256SUMS"
    checked=$((checked + 1))
done < "$sums"
if [ "$checked" = 0 ]; then
    echo "note: no archives in $dir, so only SHA256SUMS and the manifest are compared" >&2
fi

jq -e '.schema == 1 and .name == "oscar"' "$manifest" >/dev/null 2>&1 \
    || die "$manifest is not an Oscar release manifest (format 1)"
date=$(jq -r '.date // empty' "$manifest")
case "$date" in
    [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9]Z) ;;
    *) die "$manifest has no date of the form YYYY-MM-DDTHH:MM:SSZ" ;;
esac
entries=$(jq -r --arg tag "$tag" \
    '[.channels[] | select(.tag == $tag)][0].assets // {} | to_entries[]
     | "\(.value.sha256) \(.value.size) \(.value.url)"' "$manifest")
[ -n "$entries" ] || die "$manifest has no entry for $tag"
printf '%s\n' "$entries" > "$tmp/entries"
while read -r hash size url; do
    name=${url##*/}
    expected=$(awk -v n="$name" '$2 == n || $2 == "*" n { print $1 }' "$sums" | head -n 1)
    [ -n "$expected" ] || die "the manifest's $name is not in SHA256SUMS"
    [ "$expected" = "$hash" ] || die "the manifest's SHA-256 of $name is not the one in SHA256SUMS"
    if [ -f "$dir/$name" ]; then
        [ "$(wc -c < "$dir/$name" | tr -d ' ')" = "$size" ] || die "the manifest's size of $name is wrong"
    fi
done < "$tmp/entries"
channels=$(jq -r '.channels | to_entries | map("\(.key)=\(.value.tag)") | join(" ")' "$manifest")

# ---- sign ----

if [ -n "$key" ]; then
    keyfile=$key
elif [ -n "${MINISIGN_SECRET_KEY:-}" ]; then
    if [ -f "$MINISIGN_SECRET_KEY" ]; then
        keyfile=$MINISIGN_SECRET_KEY
    else
        keyfile="$tmp/key"
        (
            umask 077
            case "$MINISIGN_SECRET_KEY" in
                "untrusted comment:"*) printf '%s\n' "$MINISIGN_SECRET_KEY" ;;
                *) printf 'untrusted comment: Oscar release signing key\n%s\n' "$MINISIGN_SECRET_KEY" ;;
            esac > "$keyfile"
        )
    fi
else
    die "no signing key: pass --key FILE or set MINISIGN_SECRET_KEY"
fi
[ -f "$keyfile" ] || die "$keyfile is missing"

sign() {
    rm -f "$1.minisig"
    if [ -n "${MINISIGN_PASSWORD+set}" ]; then
        printf '%s\n' "$MINISIGN_PASSWORD" \
            | minisign -S -s "$keyfile" -m "$1" -x "$1.minisig" -t "$2" >/dev/null \
            || die "minisign could not sign ${1##*/}"
    else
        minisign -S -s "$keyfile" -m "$1" -x "$1.minisig" -t "$2" >/dev/null \
            || die "minisign could not sign ${1##*/}"
    fi
}

sign "$sums" "oscar $tag"
sign "$manifest" "oscar latest.json $date $channels"
for f in "$sums" "$manifest"; do
    if ! out=$(minisign -V -p "$pubkey" -m "$f" -x "$f.minisig" 2>&1); then
        rm -f "$sums.minisig" "$manifest.minisig"
        die "the signature of ${f##*/} does not verify with $pubkey: the key is not Oscar's release key ($out)"
    fi
    printf '%s: %s\n' "${f##*/}" "$(printf '%s\n' "$out" | sed -n 's/^Trusted comment: //p')"
done
echo "signed and verified with $pubkey"

# ---- upload ----

if $upload; then
    [ -n "${GITLAB_TOKEN:-}" ] || die "--upload needs GITLAB_TOKEN (a token with the api scope)"
    (umask 077 && printf 'PRIVATE-TOKEN: %s\n' "$GITLAB_TOKEN" > "$tmp/auth")
    packages="$api/packages/generic/oscar/${tag#v}"
    for f in SHA256SUMS.minisig latest.json latest.json.minisig; do
        curl -fsS -H @"$tmp/auth" --upload-file "$dir/$f" "$packages/$f" >/dev/null \
            || die "could not upload $f"
        echo "uploaded $f"
    done
    if curl -fsS -H @"$tmp/auth" -X POST \
        --data-urlencode "name=SHA256SUMS.minisig" \
        --data-urlencode "url=$packages/SHA256SUMS.minisig" \
        --data-urlencode "direct_asset_path=/SHA256SUMS.minisig" \
        --data-urlencode "link_type=other" \
        "$api/releases/$tag/assets/links" >/dev/null 2>&1; then
        echo "linked SHA256SUMS.minisig from release $tag"
    else
        echo "note: could not link SHA256SUMS.minisig from release $tag (is it linked already?)" >&2
    fi
fi
echo "next: scripts/publish-manifest.sh $dir <the website's folder or URL>"
