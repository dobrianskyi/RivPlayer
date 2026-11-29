#!/usr/bin/env bash
# Build a relocatable Arch package from verified local or upstream GGUF weights.
set -euo pipefail
name=${1:?Usage: build-model-pack.sh hy-mt|english|russian|multilingual OUTPUT_DIR}
out=$(realpath -m -- "${2:?Missing output directory}")
installed=/usr/lib/rivplayer
license_dir=/usr/share/licenses/rivplayer
case "$name" in
    hy-mt)
        model=Hy-MT3-7B-Q4_K_M.gguf
        url=https://huggingface.co/tencent/Hy-MT3-7B-GGUF/resolve/4447cb3fa166b0a9b7219fe942a7fa979ac46423
        hash=e08a5098918c6615e1a84fbe714637237bfdc832e17761bdde4bb65878eb17c9
        license_file=LICENSE.txt
        license_hash=974b62424d5627567283a4808181293e3ea53894cea7e75341d8e9f5f1b874cc
        license_name=Hy-MT3-LICENSE
        runtime=rivplayer-hy-mt-runtime
        ;;
    english)
        model=parakeet-tdt-0.6b-v2-Q8_0.gguf
        url=https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v2-gguf/resolve/58239cf6d0ecb0af921e7936c1e5e0a8dba91dbb
        hash=f0d0e99cebb6d3b83f1f7069b82b5d3c2e39a54545b0da039cb4bafd9c4e5caa
        ;;
    russian)
        model=gigaam-v3-e2e-rnnt-Q8_0.gguf
        url=https://huggingface.co/handy-computer/gigaam-v3-e2e-rnnt-gguf/resolve/3efd5b39882ceadca5570a8fb9fa1a2c801d6d6d
        hash=78d63b47723b7f8d78c6113a6ef983b5a86e2a86f6c273e1f5cb6967b1c4467a
        ;;
    multilingual)
        model=parakeet-ultra-Q8_0.gguf
        url=https://huggingface.co/handy-computer/parakeet-ultra-gguf/resolve/a1539be1b849ea7463b88343e5277b373d0c4ea9
        hash=007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59
        ;;
    *)
        echo "Unknown model: $name" >&2
        exit 2
        ;;
esac
if [[ $name != hy-mt ]]; then
    runtime=rivplayer-wavo
    license_file=LICENSE
    license_name=${model%-Q8_0.gguf}-gguf-LICENSE
    license_hash=9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411
    notice_hash=c4b87d5f924d4f800d0492a902769f10af3117d242b9a7f27227923497d3dab3
    if [[ $name == multilingual ]]; then
        notice_hash=8999f96f7a130b258418abd74c119b470efd906d25027759cddaea074831f1e1
    elif [[ $name == russian ]]; then
        license_hash=f00de6715714c7a63d08639cdbfaa40224eefc407302614bd19f1a8b98c875aa
        notice_hash=69fbf18de1b5c5d3a2fc4c4a652fa0ef1dd244d906b5900a31719bf0e6a7d0d7
    fi
fi
mkdir -p -- "$out"
work=$(mktemp -d "$out/.model-build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$work"
inputs=()
add_source() {
    local remote=$1 local_name=$2 checksum=$3 existing=$4
    local candidate
    for candidate in "$existing" "/usr/share/licenses/rivplayer-model-$name/$local_name" "${RIVPLAYER_MODEL_CACHE:-$work}/$local_name"; do
        if [[ -f $candidate ]] && echo "$checksum  $candidate" | sha256sum --check --status; then
            cp --reflink=auto -- "$candidate" "$local_name"
            break
        fi
    done
    if [[ ! -f $local_name ]]; then
        curl --fail --location --retry 3 --output "$local_name" "$url/$remote"
    fi
    echo "$checksum  $local_name" | sha256sum --check --status
    inputs+=("$local_name")
}
add_source "$model" "$model" "$hash" "$installed/$model"
add_source "$license_file" "$license_name" "$license_hash" "$license_dir/$license_name"
if [[ $name != hy-mt ]]; then
    notice=${license_name%-LICENSE}-NOTICE
    add_source NOTICE "$notice" "$notice_hash" "$license_dir/$notice"
fi
printf 'pkgname=%q\npkgver=1\npkgrel=1\npkgdesc=%q\narch=(any)\ndepends=(%q)\nmodel=%q\n' \
    "rivplayer-model-$name" "Offline $name model for RivPlayer" "$runtime" "$model" >PKGBUILD
case "$name" in hy-mt) license=Apache-2.0 ;; russian) license=MIT ;; *) license=CC-BY-4.0 ;; esac
printf 'license=(%q)\n' "$license" >>PKGBUILD
declare -p inputs >>PKGBUILD
cat >>PKGBUILD <<'PKG'

options=('!strip' '!debug')
source=("${inputs[@]}")
package() {
    install -Dm644 -t "$pkgdir/usr/lib/rivplayer" "$srcdir/$model"
    for item in "${inputs[@]:1}"; do
        install -Dm644 -t "$pkgdir/usr/share/licenses/$pkgname" "$srcdir/$item"
    done
}
PKG
# The pinned checksums above are also checked by makepkg before packaging.
printf 'sha256sums=(%s %s %s)\n' "$hash" "$license_hash" "${notice_hash:-}" >>PKGBUILD
PKGDEST="$out" makepkg --nodeps --force
