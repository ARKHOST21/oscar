#!/bin/sh
# Publish latest.json and latest.json.minisig on the website, after checking
# that the signature verifies with Oscar's release key. See "Release
# channel" in docs/operations.md.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/publish-manifest.sh [--pubkey FILE] DIR TARGET

Copies DIR/latest.json and DIR/latest.json.minisig to the website, but only
when the signature verifies with the release public key and names the
manifest (an unsigned or wrongly signed manifest is never published).

TARGET is one of:
  a folder           the website's document root (a checkout, a mounted
                     share); both files are swapped in by rename
  user@host:/path/   copied there with scp
  https://host/dir/  each file sent with an HTTP PUT (WebDAV and the like);
                     PUBLISH_TOKEN, when set, goes along as a bearer token

  --pubkey FILE      the release public key (default release/oscar-release.pub)

Needs minisign and jq (and scp or curl for those targets).
EOF
}

die() { echo "publish-manifest.sh: $*" >&2; exit 1; }

root=$(cd "$(dirname "$0")/.." && pwd)
pubkey="$root/release/oscar-release.pub"
dir=""
target=""
while [ $# -gt 0 ]; do
    case "$1" in
        --pubkey)
            [ $# -ge 2 ] || die "--pubkey needs a file"
            pubkey=$2
            shift
            ;;
        -h|--help) usage; exit 0 ;;
        -*) usage >&2; exit 2 ;;
        *)
            if [ -z "$dir" ]; then
                dir=$1
            elif [ -z "$target" ]; then
                target=$1
            else
                usage >&2
                exit 2
            fi
            ;;
    esac
    shift
done
[ -n "$dir" ] && [ -n "$target" ] || { usage >&2; exit 2; }
command -v minisign >/dev/null 2>&1 || die "minisign is needed"
command -v jq >/dev/null 2>&1 || die "jq is needed"
manifest="$dir/latest.json"
[ -f "$manifest" ] || die "$manifest is missing"
[ -f "$manifest.minisig" ] || die "$manifest.minisig is missing: sign it first (scripts/sign-release.sh)"

out=$(minisign -V -p "$pubkey" -m "$manifest" -x "$manifest.minisig" 2>&1) \
    || die "the signature of $manifest does not verify with $pubkey; nothing was published ($out)"
trusted=$(printf '%s\n' "$out" | sed -n 's/^Trusted comment: //p')
case "$trusted" in
    "oscar latest.json "*) ;;
    *) die "$manifest.minisig is signed for something else ('$trusted'); nothing was published" ;;
esac
date=$(printf '%s\n' "$trusted" | awk '{ print $3 }')
jq -e --arg date "$date" '.schema == 1 and .name == "oscar" and (.date == null or .date == $date)' \
    "$manifest" >/dev/null 2>&1 \
    || die "$manifest is not an Oscar release manifest dated $date; nothing was published"

if [ -d "$target" ]; then
    # Both files under temporary names first, then renamed into place.
    cp "$manifest" "$target/.latest.json.new.$$"
    cp "$manifest.minisig" "$target/.latest.json.minisig.new.$$"
    chmod 0644 "$target/.latest.json.new.$$" "$target/.latest.json.minisig.new.$$"
    mv -f "$target/.latest.json.minisig.new.$$" "$target/latest.json.minisig"
    mv -f "$target/.latest.json.new.$$" "$target/latest.json"
else
    case "$target" in
        https://*|http://127.0.0.1:*|http://localhost:*)
            command -v curl >/dev/null 2>&1 || die "curl is needed"
            tmp=$(mktemp -d)
            trap 'rm -rf "$tmp"' EXIT INT TERM
            set -- -fsS
            if [ -n "${PUBLISH_TOKEN:-}" ]; then
                (umask 077 && printf 'Authorization: Bearer %s\n' "$PUBLISH_TOKEN" > "$tmp/auth")
                set -- "$@" -H @"$tmp/auth"
            fi
            for f in latest.json.minisig latest.json; do
                curl "$@" -T "$dir/$f" "${target%/}/$f" >/dev/null || die "could not upload $f to $target"
            done
            ;;
        *:*)
            command -v scp >/dev/null 2>&1 || die "scp is needed"
            scp -q "$manifest" "$manifest.minisig" "$target" || die "could not copy to $target"
            ;;
        *) die "$target is neither a folder, user@host:/path nor an https:// URL" ;;
    esac
fi
echo "published latest.json ($trusted) to $target"
