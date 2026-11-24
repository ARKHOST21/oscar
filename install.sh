#!/bin/sh
# Install Oscar: a signed prebuilt binary from the newest release, or a
# build from source. See docs/operations.md for the details.
set -eu

usage() {
    cat <<'EOF'
Install Oscar.

  ./install.sh                  the newest stable release -> ~/.local/bin/oscar
  ./install.sh --system         install to /usr/local/bin/oscar (needs write access)
  ./install.sh --dir DIR        install to DIR/oscar
  ./install.sh --channel beta   the newest release including pre-releases
  ./install.sh --version TAG    a given release, e.g. v0.2.0 (older ones too)
  ./install.sh --from-source    build this checkout with cargo instead

Releases are announced by a signed manifest, latest.json, on Oscar's
website. Nothing is installed unless both checks pass: the manifest's
minisign signature by Oscar's release key (checked with `minisign` when it
is installed, otherwise with OpenSSL 3; with neither, nothing is installed:
install minisign, or use --from-source), then the archive's size and SHA-256
against the manifest. A release the manifest no longer names (--version) is
checked through the signed SHA256SUMS attached to it in the public
repository. When there is no release yet, or no binary for this machine, a
checkout is built from source instead.

Environment:
  OSCAR_INSTALL_MANIFEST  the manifest (default https://oscar-agent.com/latest.json;
                          its signature is the same URL + .minisig)
  OSCAR_INSTALL_RELEASES  the public repository with the release files
                          (default https://gitlab.com/ArkHost/oscar-agent)
  OSCAR_INSTALL_PUBKEY    another release key (the base64 line of a minisign
                          public key), for forks
  OSCAR_INSTALL_SOURCE    manifest (the default), or forge: the old route,
                          a Gitea/Forgejo forge's releases, with
    OSCAR_INSTALL_URL     the forge (default https://git.arkhost.cloud)
    OSCAR_INSTALL_REPO    owner/repo (default ArkHost/OscarAgent)
    OSCAR_UPDATE_TOKEN    a token for a private repository; sent only to the forge

No token is ever sent to the manifest host or a download host.

Oscar is a single binary with no Python or Node runtime. Configure a
provider afterwards with `oscar setup`.
EOF
}

# The release signing key: the base64 line of release/oscar-release.pub
# (a test keeps the two the same). PLACEHOLDER until the first signed
# release; see "Signing key" in docs/operations.md.
OSCAR_PUBKEY="RWTe96uoQFrFkR0D9YGQDRIKw4W5+PSnMEIVbgGVVe6Sbyc/2wb2WoWb"

MANIFEST="${OSCAR_INSTALL_MANIFEST:-https://oscar-agent.com/latest.json}"
RELEASES="${OSCAR_INSTALL_RELEASES:-https://gitlab.com/ArkHost/oscar-agent}"
RELEASES="${RELEASES%/}"
SOURCE="${OSCAR_INSTALL_SOURCE:-manifest}"
BASE="${OSCAR_INSTALL_URL:-https://git.arkhost.cloud}"
BASE="${BASE%/}"
REPO="${OSCAR_INSTALL_REPO:-ArkHost/OscarAgent}"
PUBKEY="${OSCAR_INSTALL_PUBKEY:-$OSCAR_PUBKEY}"

die() { echo "install.sh: $*" >&2; exit 1; }
note() { echo "$*" >&2; }

dest="${HOME:?HOME is not set}/.local/bin"
tag=""
channel=stable
from_source=false
while [ $# -gt 0 ]; do
    case "$1" in
        --system) dest=/usr/local/bin ;;
        --dir)
            [ $# -ge 2 ] || { echo "--dir needs a directory" >&2; exit 2; }
            dest=$2
            shift
            ;;
        --version)
            [ $# -ge 2 ] || { echo "--version needs a tag, e.g. v0.2.0" >&2; exit 2; }
            tag=$2
            shift
            ;;
        --channel)
            [ $# -ge 2 ] || { echo "--channel needs stable or beta" >&2; exit 2; }
            channel=$2
            shift
            ;;
        --from-source) from_source=true ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
    shift
done
case "$channel" in
    stable|beta) ;;
    *) echo "--channel must be stable or beta (got '$channel')" >&2; exit 2 ;;
esac

# The install folder (or the folder it will be made in) must be writable
# before anything is downloaded or built.
d=$dest
while [ ! -e "$d" ] && [ "$d" != / ] && [ "$d" != . ]; do d=$(dirname "$d"); done
if [ ! -d "$d" ]; then
    die "cannot install to $dest: $d is not a folder"
elif [ ! -w "$d" ]; then
    case "$dest" in
        /usr/local/bin) die "cannot write to $dest: run it as root (sudo sh install.sh --system), or leave out --system to install to ~/.local/bin" ;;
        *) die "cannot write to $d: choose a folder of yours with --dir" ;;
    esac
fi
case "$SOURCE" in
    manifest) clone="git clone $RELEASES.git && cd ${RELEASES##*/}" ;;
    forge) clone="git clone $BASE/$REPO.git && cd ${REPO##*/}" ;;
    *) die "OSCAR_INSTALL_SOURCE must be manifest or forge (got '$SOURCE')" ;;
esac

# A checkout next to this script, when there is one (not when piped to sh).
src_dir=""
case "$0" in
    */install.sh|install.sh)
        d=$(cd "$(dirname "$0")" && pwd)
        [ -f "$d/crates/oscar-cli/Cargo.toml" ] && src_dir=$d
        ;;
esac

finish() {
    oscar=oscar
    case ":$PATH:" in
        *":$dest:"*) ;;
        *)
            oscar="$dest/oscar"
            # A login shell adds ~/.local/bin once it exists (Debian, Ubuntu,
            # Fedora); other folders need a line in the shell's profile.
            note "note: $dest is not on your PATH yet. For this shell:"
            note "  export PATH=\"$dest:\$PATH\""
            note "and to keep it, add that line to ~/.profile (or your shell's rc file)."
            ;;
    esac
    "$dest/oscar" --version
    # `oscar doctor` passes on a fresh install (nothing set up is not
    # broken), so the first step is told from the missing config.toml.
    if [ ! -f "${OSCAR_HOME:-$HOME/.oscar}/config.toml" ]; then
        echo "next: run '$oscar setup' to choose a provider and a model (or just '$oscar')"
    elif "$dest/oscar" doctor >/dev/null 2>&1; then
        echo "oscar doctor: ok"
    else
        echo "next: '$oscar doctor' shows what is missing ('$oscar setup' changes the settings)"
    fi
}

# Put the binary $1 at $dest/oscar atomically, keeping the old one as
# $dest/.oscar.previous (as `oscar update` does).
install_binary() {
    mkdir -p "$dest"
    tmp="$dest/.oscar.new.$$"
    cp "$1" "$tmp"
    chmod 0755 "$tmp"
    if ! "$tmp" --version >/dev/null 2>&1; then
        rm -f "$tmp"
        die "the new binary does not run on this machine"
    fi
    if [ -e "$dest/oscar" ]; then
        cp -p "$dest/oscar" "$dest/.oscar.previous.$$" && mv -f "$dest/.oscar.previous.$$" "$dest/.oscar.previous"
    fi
    mv -f "$tmp" "$dest/oscar"
    echo "installed $dest/oscar"
}

build_from_source() {
    [ -n "$src_dir" ] || die "building from source needs a checkout: $clone && ./install.sh --from-source"
    if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
        . "$HOME/.cargo/env"
    fi
    command -v cargo >/dev/null 2>&1 || die "cargo not found: install Rust from https://rustup.rs"
    (cd "$src_dir" && cargo build --release --locked -p oscar-cli)
    target_dir="${CARGO_TARGET_DIR:-$src_dir/target}"
    install_binary "$target_dir/release/oscar"
    finish
    exit 0
}

if $from_source; then
    build_from_source
fi

# Falls back to a source build when it can, otherwise stops with the reason.
fallback() {
    if [ -n "$src_dir" ]; then
        note "$1; building from source instead"
        build_from_source
    fi
    die "$1. Build from source: $clone && ./install.sh --from-source"
}

# HTTPS, or plain HTTP to this machine only (a local mirror, the tests).
https_or_loopback() {
    case "$1" in
        https://*) return 0 ;;
        http://127.0.0.1:*|http://127.0.0.1/*|http://localhost:*|http://localhost/*|http://\[::1\]:*|http://\[::1\]/*) return 0 ;;
        *) return 1 ;;
    esac
}

if [ "$SOURCE" = forge ]; then
    https_or_loopback "$BASE/" || die "OSCAR_INSTALL_URL must start with https://"
else
    https_or_loopback "$MANIFEST" || die "OSCAR_INSTALL_MANIFEST must start with https://"
    https_or_loopback "$RELEASES/" || die "OSCAR_INSTALL_RELEASES must start with https://"
fi
command -v curl >/dev/null 2>&1 || die "curl is needed to download a release"
command -v tar >/dev/null 2>&1 || die "tar is needed to unpack a release"

case "$PUBKEY" in
    *PLACEHOLDER*) fallback "this installer has no release signing key yet, so a download cannot be verified" ;;
esac

[ "$(uname -s)" = "Linux" ] || fallback "there are no prebuilt binaries for $(uname -s)"
case "$(uname -m)" in
    x86_64|amd64) target=x86_64-unknown-linux-musl ;;
    aarch64|arm64) target=aarch64-unknown-linux-musl ;;
    *) fallback "there are no prebuilt binaries for $(uname -m)" ;;
esac

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT INT TERM
if [ "$SOURCE" = forge ] && [ -n "${OSCAR_UPDATE_TOKEN:-}" ]; then
    # In a private file, so the token is not on a command line others see.
    (umask 077 && printf 'Authorization: token %s\n' "$OSCAR_UPDATE_TOKEN" > "$WORK/auth")
fi

# fetch URL FILE: follows up to five redirects itself, so a forge token goes
# to the forge only, never to a host a download redirects to (and the
# manifest route has no token at all). Prints the HTTP status of the last
# answer.
fetch() {
    url=$1
    hops=0
    while :; do
        https_or_loopback "$url" || die "refusing to download over plain http: $url"
        if [ -f "$WORK/auth" ] && case "$url" in "$BASE"/*) true ;; *) false ;; esac; then
            result=$(curl -sS -H @"$WORK/auth" -o "$2" -w '%{http_code} %{redirect_url}' "$url") \
                || die "could not download $url"
        else
            result=$(curl -sS -o "$2" -w '%{http_code} %{redirect_url}' "$url") \
                || die "could not download $url"
        fi
        code=${result%% *}
        case "$code" in
            30[12378])
                url=${result#* }
                hops=$((hops + 1))
                [ "$hops" -le 5 ] || die "too many redirects for $1"
                ;;
            *)
                echo "$code"
                return 0
                ;;
        esac
    done
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

check_tag() {
    case "$tag" in
        v[0-9]*) ;;
        *) die "no usable release tag found (got '$tag')" ;;
    esac
    case "$tag" in
        *[!A-Za-z0-9.+-]*) die "unexpected characters in the release tag '$tag'" ;;
    esac
}

# ---- signatures ----

b64d() { openssl base64 -d -A; }
hexof() { od -An -tx1 | tr -d ' \n'; }
slice() { dd if="$1" bs=1 skip="$2" count="$3" 2>/dev/null; }

# verify_openssl FILE: check FILE.minisig with OpenSSL 3 (Ed25519, and
# BLAKE2b-512 for prehashed signatures): the signature, the key id, and the
# signature over the trusted comment. Prints the trusted comment.
verify_openssl() {
    f=$1
    name=${f##*/}
    v="$WORK/verify"
    rm -rf "$v"
    mkdir -p "$v"
    printf '%s' "$PUBKEY" | b64d > "$v/pk" 2>/dev/null || die "the release key is not base64"
    [ "$(wc -c < "$v/pk" | tr -d ' ')" = 42 ] || die "the release key is not a minisign public key"
    sed -n 2p "$f.minisig" | b64d > "$v/s1" 2>/dev/null || true
    sed -n 4p "$f.minisig" | b64d > "$v/s2" 2>/dev/null || true
    [ "$(wc -c < "$v/s1" | tr -d ' ')" = 74 ] && [ "$(wc -c < "$v/s2" | tr -d ' ')" = 64 ] \
        || die "$name.minisig is not a minisign signature"
    [ "$(slice "$v/pk" 2 8 | hexof)" = "$(slice "$v/s1" 2 8 | hexof)" ] \
        || die "$name is signed with another key than Oscar's release key"
    # The public key as DER (the fixed Ed25519 SubjectPublicKeyInfo prefix).
    { printf '\060\052\060\005\006\003\053\145\160\003\041\000'; slice "$v/pk" 10 32; } > "$v/pk.der"
    openssl pkey -pubin -inform DER -in "$v/pk.der" -out "$v/pk.pem" 2>/dev/null \
        || die "OpenSSL cannot read an Ed25519 key (OpenSSL 3 is needed)"
    slice "$v/s1" 10 64 > "$v/sig"
    case "$(slice "$v/s1" 0 2)" in
        ED) openssl dgst -blake2b512 -binary "$f" > "$v/msg" ;;
        Ed) cp "$f" "$v/msg" ;;
        *) die "$name.minisig uses an unknown signature algorithm" ;;
    esac
    openssl pkeyutl -verify -pubin -inkey "$v/pk.pem" -rawin -in "$v/msg" -sigfile "$v/sig" >/dev/null 2>&1 \
        || die "the signature of $name does not verify: the download is not from Oscar's release key"
    comment=$(sed -n 3p "$f.minisig")
    case "$comment" in
        "trusted comment: "*) ;;
        *) die "$name.minisig has no trusted comment" ;;
    esac
    trusted=${comment#trusted comment: }
    { cat "$v/sig"; printf '%s' "$trusted"; } > "$v/global"
    openssl pkeyutl -verify -pubin -inkey "$v/pk.pem" -rawin -in "$v/global" -sigfile "$v/s2" >/dev/null 2>&1 \
        || die "the signed comment of $name.minisig does not verify"
    echo "$trusted"
}

# verify FILE: check FILE.minisig by Oscar's release key; sets $trusted (the
# signed comment) and $how (the tool that checked).
verify() {
    if command -v minisign >/dev/null 2>&1; then
        out=$(minisign -V -P "$PUBKEY" -m "$1" -x "$1.minisig" 2>&1) \
            || die "the signature of ${1##*/} does not verify: $out"
        trusted=$(printf '%s\n' "$out" | sed -n 's/^Trusted comment: //p')
        how=minisign
    elif command -v openssl >/dev/null 2>&1 && openssl version 2>/dev/null | grep -q '^OpenSSL [3-9]'; then
        trusted=$(verify_openssl "$1")
        how="OpenSSL"
    else
        die "neither minisign nor OpenSSL 3 is installed, so the download cannot be verified: install one ($(verifier_hint)) and run this again, or use --from-source"
    fi
}

# The command that installs a verifier on this system.
verifier_hint() {
    if command -v apt-get >/dev/null 2>&1; then echo "sudo apt install minisign"
    elif command -v dnf >/dev/null 2>&1; then echo "sudo dnf install minisign, or openssl"
    elif command -v pacman >/dev/null 2>&1; then echo "sudo pacman -S minisign"
    elif command -v apk >/dev/null 2>&1; then echo "apk add minisign"
    elif command -v zypper >/dev/null 2>&1; then echo "sudo zypper install minisign"
    else echo "minisign from your package manager, or OpenSSL 3"
    fi
}

# Unpack the archive $1 and install the oscar inside.
unpack_install() {
    mkdir -p "$WORK/x"
    tar -xzf "$1" -C "$WORK/x"
    bin=""
    for candidate in "$WORK/x/oscar-$tag-$target/oscar" "$WORK/x/oscar"; do
        [ -f "$candidate" ] && bin=$candidate && break
    done
    [ -n "$bin" ] || die "${1##*/} has no oscar binary"
    install_binary "$bin"
    finish
}

# The signed SHA256SUMS in $WORK names $tag, and lists $WORK/$asset's SHA-256.
install_with_sums() {
    verify "$WORK/SHA256SUMS"
    case " $trusted " in
        *" $tag "*) ;;
        *) die "SHA256SUMS is signed for another release ('$trusted'), not $tag" ;;
    esac
    expected=$(awk -v n="$asset" '$2 == n || $2 == "*" n { print $1 }' "$WORK/SHA256SUMS" | head -n 1)
    [ -n "$expected" ] || die "SHA256SUMS has no entry for $asset"
    actual=$(sha256_of "$WORK/$asset")
    [ "$actual" = "$expected" ] || die "$asset: SHA-256 $actual does not match the signed SHA256SUMS ($expected)"
    echo "verified: signature of SHA256SUMS ($how) and SHA-256 of $asset"
    unpack_install "$WORK/$asset"
}

# ---- the old route: a forge's releases (OSCAR_INSTALL_SOURCE=forge) ----

if [ "$SOURCE" = forge ]; then
    api="$BASE/api/v1/repos/$REPO"
    if [ -z "$tag" ]; then
        code=$(fetch "$api/releases/latest" "$WORK/latest.json")
        case "$code" in
            200) ;;
            404) fallback "no release is published at $BASE/$REPO yet (a private repository needs OSCAR_UPDATE_TOKEN)" ;;
            *) die "the forge answered HTTP $code for $api/releases/latest" ;;
        esac
        tag=$(tr -d '\n' < "$WORK/latest.json" \
            | sed -n 's/^[^{]*{.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*$/\1/p' | head -n 1)
    fi
    check_tag
    asset="oscar-$tag-$target.tar.gz"
    download="$BASE/$REPO/releases/download/$tag"
    echo "downloading Oscar $tag for $target ..."
    for f in SHA256SUMS SHA256SUMS.minisig; do
        code=$(fetch "$download/$f" "$WORK/$f")
        [ "$code" = 200 ] || fallback "release $tag has no $f (HTTP $code)"
    done
    code=$(fetch "$download/$asset" "$WORK/$asset")
    [ "$code" = 200 ] || fallback "release $tag has no binary for $target (HTTP $code)"
    install_with_sums
    exit 0
fi

# ---- the signed manifest (the default) ----

# A small JSON reader (the manifest is read only after its signature
# passed): prints the string or number at the dotted path `want`, e.g.
# channels.stable.assets.x86_64-unknown-linux-musl.sha256; exits 1 when
# the text is not JSON.
JSON_AWK='
function skip(   c) {
    while (pos <= n) {
        c = substr(s, pos, 1)
        if (c != " " && c != "\t" && c != "\n" && c != "\r") return
        pos++
    }
}
function str(   out, c) {
    pos++
    out = ""
    while (pos <= n) {
        c = substr(s, pos, 1)
        if (c == "\\") { out = out substr(s, pos, 2); pos += 2; continue }
        if (c == "\"") { pos++; return out }
        out = out c
        pos++
    }
    bad = 1
    return out
}
function val(path,   c, k, v, i) {
    if (bad) return
    skip()
    c = substr(s, pos, 1)
    if (c == "{") {
        pos++
        skip()
        if (substr(s, pos, 1) == "}") { pos++; return }
        while (!bad) {
            skip()
            if (substr(s, pos, 1) != "\"") { bad = 1; return }
            k = str()
            skip()
            if (substr(s, pos, 1) != ":") { bad = 1; return }
            pos++
            val((path == "") ? k : (path "." k))
            skip()
            c = substr(s, pos, 1)
            pos++
            if (c == "}") return
            if (c != ",") { bad = 1; return }
        }
    } else if (c == "[") {
        pos++
        skip()
        i = 0
        if (substr(s, pos, 1) == "]") { pos++; return }
        while (!bad) {
            val(path "." i)
            i++
            skip()
            c = substr(s, pos, 1)
            pos++
            if (c == "]") return
            if (c != ",") { bad = 1; return }
        }
    } else if (c == "\"") {
        v = str()
        if (path == want && !found) { print v; found = 1 }
    } else {
        v = ""
        while (pos <= n) {
            c = substr(s, pos, 1)
            if (c == "," || c == "}" || c == "]" || c == " " || c == "\t" || c == "\n" || c == "\r") break
            v = v c
            pos++
        }
        if (v !~ /^(-?[0-9][0-9.eE+-]*|true|false|null)$/) { bad = 1; return }
        if (path == want && !found) { if (v != "null") print v; found = 1 }
    }
}
{ s = s $0 "\n" }
END {
    n = length(s); pos = 1; skip()
    if (substr(s, pos, 1) != "{") exit 1
    val(""); skip()
    if (bad || pos <= n) exit 1
}
'
jget() { awk -v want="$1" "$JSON_AWK" "$WORK/latest.json" || true; }

# version_gt A B: whether version A is newer than version B (semver order).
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

case "$MANIFEST" in
    *\?*) manifest_sig="${MANIFEST%%\?*}.minisig?${MANIFEST#*\?}" ;;
    *) manifest_sig="$MANIFEST.minisig" ;;
esac
code=$(fetch "$MANIFEST" "$WORK/latest.json")
case "$code" in
    200) ;;
    404) fallback "no release is announced at $MANIFEST yet" ;;
    *) die "$MANIFEST answered HTTP $code" ;;
esac
code=$(fetch "$manifest_sig" "$WORK/latest.json.minisig")
[ "$code" = 200 ] || die "the release manifest has no signature ($manifest_sig: HTTP $code), so nothing can be verified"

# The signature first: nothing in the manifest is read before it passes.
verify "$WORK/latest.json"
case "$trusted" in
    "oscar latest.json "*) ;;
    *) die "latest.json.minisig is signed for something else ('$trusted'), not a release manifest" ;;
esac
awk -v want="" "$JSON_AWK" "$WORK/latest.json" >/dev/null || die "the release manifest is not JSON"
schema=$(jget schema)
[ "$schema" = 1 ] || die "the release manifest has format '$schema', which this install.sh does not read: fetch a newer one"
[ "$(jget name)" = oscar ] || die "the release manifest is not Oscar's"

entry=""
if [ -n "$tag" ]; then
    for c in stable beta; do
        t=$(jget "channels.$c.tag")
        if [ -n "$t" ] && { [ "$t" = "$tag" ] || [ "$t" = "v$tag" ]; }; then
            entry=$c
            break
        fi
    done
    if [ -z "$entry" ]; then
        # A release the manifest no longer names: from the public repository,
        # verified through its signed SHA256SUMS.
        case "$tag" in v*) ;; *) tag="v$tag" ;; esac
        check_tag
        asset="oscar-$tag-$target.tar.gz"
        download="$RELEASES/-/releases/$tag/downloads"
        echo "downloading Oscar $tag for $target ..."
        for f in SHA256SUMS SHA256SUMS.minisig; do
            code=$(fetch "$download/$f" "$WORK/$f")
            [ "$code" = 200 ] || die "release $tag is not in the release manifest, and $RELEASES has no $f for it (HTTP $code)"
        done
        code=$(fetch "$download/$asset" "$WORK/$asset")
        [ "$code" = 200 ] || fallback "release $tag has no binary for $target (HTTP $code)"
        install_with_sums
        exit 0
    fi
else
    stable_v=$(jget channels.stable.version)
    beta_v=$(jget channels.beta.version)
    entry=stable
    if [ "$channel" = beta ] && [ -n "$beta_v" ]; then
        # The newer of beta and stable.
        if [ -z "$stable_v" ] || ! version_gt "$stable_v" "$beta_v"; then
            entry=beta
        fi
    fi
fi

tag=$(jget "channels.$entry.tag")
[ -n "$tag" ] || fallback "no $channel release is announced at $MANIFEST yet"
check_tag
url=$(jget "channels.$entry.assets.$target.url")
sha=$(jget "channels.$entry.assets.$target.sha256" | tr 'A-F' 'a-f')
size=$(jget "channels.$entry.assets.$target.size")
[ -n "$url" ] || fallback "release $tag has no binary for $target"
https_or_loopback "$url" || die "the manifest gives a download that is not https: $url"
case "$sha" in
    *[!0-9a-f]*|"") die "the manifest has no usable SHA-256 for $target" ;;
esac
[ "${#sha}" = 64 ] || die "the manifest has no usable SHA-256 for $target"
case "$size" in
    *[!0-9]*|""|0) die "the manifest has no usable size for $target" ;;
esac

asset="oscar-$tag-$target.tar.gz"
echo "downloading Oscar $tag for $target ..."
code=$(fetch "$url" "$WORK/$asset")
[ "$code" = 200 ] || die "could not download $asset (HTTP $code from $url)"
got=$(wc -c < "$WORK/$asset" | tr -d ' ')
[ "$got" = "$size" ] || die "$asset: $got bytes, not the $size the signed manifest gives"
actual=$(sha256_of "$WORK/$asset")
[ "$actual" = "$sha" ] || die "$asset: SHA-256 $actual does not match the signed manifest ($sha)"
echo "verified: signature of latest.json ($how) and size and SHA-256 of $asset"
unpack_install "$WORK/$asset"
