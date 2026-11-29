#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
release="$root/target/release/rivplayer"
destination="$root/dist"
cache="$root/target/subtitle-tools"

case "${1:-}" in
    --help|-h) printf 'Usage: %s [--install | --portable]\n' "${0##*/}"; exit 0 ;;
    ''|--install|--portable) ;;
    *) printf 'Usage: %s [--install | --portable]\n' "${0##*/}" >&2; exit 2 ;;
esac
if (( $# > 1 )); then
    printf 'Usage: %s [--install | --portable]\n' "${0##*/}" >&2
    exit 2
fi
if [[ ! -x "$release" ]]; then
    printf 'Build the Release first with cargo build --release --locked.\n' >&2
    exit 1
fi

version=$(sed -n '/^\[package\]/,/^\[/s/^version = "\([^"]*\)"$/\1/p' "$root/Cargo.toml")
if [[ ! "$version" =~ ^[[:alnum:].+_]+$ ]]; then
    printf 'Invalid Arch package version in Cargo.toml.\n' >&2
    exit 1
fi

pkgrel=${RIVPLAYER_PKGREL:-1}
if [[ ! "$pkgrel" =~ ^[1-9][0-9]*(\.[1-9][0-9]*)?$ ]]; then
    printf 'RIVPLAYER_PKGREL must be a positive integer or a subrelease such as 1.2.\n' >&2
    exit 1
fi

mkdir -p -- "$destination" "$cache"
staging=$(mktemp -d "$root/target/rivplayer-package.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT

fetch() {
    local url=$1 file=$2 hash=$3
    if [[ -f "$cache/$file" ]] && printf '%s  %s\n' "$hash" "$cache/$file" | sha256sum --check --status; then
        return
    fi
    printf 'Downloading %s\n' "$file" >&2
    curl --fail --location --retry 3 --silent --show-error "$url" -o "$staging/download"
    printf '%s  %s\n' "$hash" "$staging/download" | sha256sum --check --status || {
        printf 'Checksum mismatch for %s.\n' "$file" >&2
        return 1
    }
    mv -- "$staging/download" "$cache/$file"
}

# Mozilla inference is completely local, including the JavaScript runtime.
mkdir -p -- "$staging/mozilla"
while read -r name checksum url; do
    fetch "$url" "mozilla-$name" "$checksum"
    cp --reflink=auto -- "$cache/mozilla-$name" "$staging/mozilla/$name"
done < "$root/assets/mozilla/downloads.txt"
node_release=node-v24.22.3-linux-x64
fetch "https://nodejs.org/dist/v24.22.3/$node_release.tar.xz" "$node_release.tar.xz" \
    4f2b175a6d53a5c617a80dba2676238a0688cef28c6da4eba35c7d844e66fcfb
tar -xJf "$cache/$node_release.tar.xz" -C "$staging" "$node_release/bin/node" "$node_release/LICENSE"
mv -- "$staging/$node_release/bin/node" "$staging/mozilla/node"
mv -- "$staging/$node_release/LICENSE" "$staging/mozilla/node-LICENSE"
cp -- "$root/assets/mozilla/server.cjs" "$staging/mozilla/"

wavo_version=0.6.0
wavo_base="https://github.com/vladkens/wavo/releases/download/v$wavo_version"
fetch "$wavo_base/wavo-v$wavo_version-x86_64-unknown-linux-gnu.tar.gz" wavo.tar.gz \
    cbd0a93323bd389e328a19b00c5145fddcd5635e0ea4c3c56d4f157caef74f58
tar -xzf "$cache/wavo.tar.gz" -C "$staging" wavo LICENSE
mv -- "$staging/LICENSE" "$staging/wavo-LICENSE"

llama_version=b12823
llama_dir="llama-$llama_version"
llama_archive="$llama_dir-bin-ubuntu-x64.tar.gz"
fetch "https://github.com/ggml-org/llama.cpp/releases/download/$llama_version/$llama_archive" "$llama_archive" \
    7f5a7c2ea9fe5b4ec3ef2af1ece4841f7dd9d82d07f8f96e6f0b4ac4ec46e16e
tar -xzf "$cache/$llama_archive" -C "$staging" --wildcards \
    "$llama_dir/llama-server" "$llama_dir/libllama-server-impl.so" "$llama_dir/libllama-common.so*" \
    "$llama_dir/libllama.so*" "$llama_dir/libmtmd.so*" "$llama_dir/libggml.so*" \
    "$llama_dir/libggml-base.so*" "$llama_dir/libggml-cpu-*.so" "$llama_dir/LICENSE"
mv -- "$staging/$llama_dir" "$staging/translator"
mv -- "$staging/translator/LICENSE" "$staging/llama.cpp-LICENSE"
translator_model=Hy-MT3-7B-Q4_K_M.gguf
translator_source=https://huggingface.co/tencent/Hy-MT3-7B-GGUF/resolve/4447cb3fa166b0a9b7219fe942a7fa979ac46423
fetch "$translator_source/$translator_model" "$translator_model" \
    e08a5098918c6615e1a84fbe714637237bfdc832e17761bdde4bb65878eb17c9
fetch "$translator_source/LICENSE.txt" Hy-MT3-LICENSE \
    974b62424d5627567283a4808181293e3ea53894cea7e75341d8e9f5f1b874cc
cp --reflink=auto -- "$cache/$translator_model" "$cache/Hy-MT3-LICENSE" "$staging"

hub=https://huggingface.co/handy-computer
gigaam="$hub/gigaam-v3-e2e-rnnt-gguf/resolve/3efd5b39882ceadca5570a8fb9fa1a2c801d6d6d"
english="$hub/parakeet-tdt-0.6b-v2-gguf/resolve/58239cf6d0ecb0af921e7936c1e5e0a8dba91dbb"
parakeet="$hub/parakeet-ultra-gguf/resolve/a1539be1b849ea7463b88343e5277b373d0c4ea9"
fetch "$gigaam/gigaam-v3-e2e-rnnt-Q8_0.gguf" gigaam-v3-e2e-rnnt-Q8_0.gguf \
    78d63b47723b7f8d78c6113a6ef983b5a86e2a86f6c273e1f5cb6967b1c4467a
fetch "$english/parakeet-tdt-0.6b-v2-Q8_0.gguf" parakeet-tdt-0.6b-v2-Q8_0.gguf \
    f0d0e99cebb6d3b83f1f7069b82b5d3c2e39a54545b0da039cb4bafd9c4e5caa
fetch "$parakeet/parakeet-ultra-Q8_0.gguf" parakeet-ultra-Q8_0.gguf \
    007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59
fetch "$gigaam/LICENSE" gigaam-v3-e2e-rnnt-gguf-LICENSE \
    f00de6715714c7a63d08639cdbfaa40224eefc407302614bd19f1a8b98c875aa
fetch "$gigaam/NOTICE" gigaam-v3-e2e-rnnt-gguf-NOTICE \
    69fbf18de1b5c5d3a2fc4c4a652fa0ef1dd244d906b5900a31719bf0e6a7d0d7
fetch "$english/LICENSE" parakeet-tdt-0.6b-v2-gguf-LICENSE \
    9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411
fetch "$english/NOTICE" parakeet-tdt-0.6b-v2-gguf-NOTICE \
    c4b87d5f924d4f800d0492a902769f10af3117d242b9a7f27227923497d3dab3
fetch "$parakeet/LICENSE" parakeet-ultra-gguf-LICENSE \
    9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411
fetch "$parakeet/NOTICE" parakeet-ultra-gguf-NOTICE \
    8999f96f7a130b258418abd74c119b470efd906d25027759cddaea074831f1e1
for model in gigaam-v3-e2e-rnnt parakeet-tdt-0.6b-v2 parakeet-ultra; do
    cp --reflink=auto -- "$cache/$model-Q8_0.gguf" "$cache/$model-gguf-"{LICENSE,NOTICE} "$staging"
done
cp -- "$release" "$root/assets/"{rivplayer.desktop,rivplayer.svg,rivplayer.png,Roboto-OFL.txt} \
    "$root/docs/THIRD-PARTY-NOTICES.txt" "$staging"
cd -- "$staging"

if [[ "${1:-}" == --portable ]]; then
    bundle="rivplayer-$version-portable-linux-x86_64"
    mkdir -p -- "$bundle/licenses"
    mv -- rivplayer wavo translator mozilla *.gguf "$bundle/"
    mv -- *-LICENSE *-NOTICE Roboto-OFL.txt THIRD-PARTY-NOTICES.txt "$bundle/licenses/"
    tar -I 'gzip -1' -cf "$bundle.tar.gz" "$bundle"
    mv -- "$bundle.tar.gz" "$destination/"
    printf '%s\n' "$destination/$bundle.tar.gz"
    exit 0
fi

tar -czf translation-runtime.tar.gz translator mozilla

printf "pkgver='%s'\npkgrel='%s'\n" "$version" "$pkgrel" > PKGBUILD
cat >> PKGBUILD <<'PKG'
pkgname=rivplayer
pkgdesc='Native Linux media player with built-in decoders'
url='https://github.com/dobrianskyi/RivPlayer'
arch=('x86_64')
conflicts=('rvideoplayer')
replaces=('rvideoplayer')
depends=('glibc' 'libgcc' 'alsa-lib' 'libglvnd' 'libxkbcommon' 'wayland'
         'libx11' 'libxcb' 'libxcursor' 'libxi' 'libxrandr'
         'desktop-file-utils' 'shared-mime-info' 'libstdc++' 'libgomp' 'libssl.so=3-64')
optdepends=('libva: VA-API hardware video decoding'
            'mesa: CPU rendering with hardware acceleration off'
            'xdg-desktop-portal: native file chooser with a desktop portal backend'
            'zenity: fallback file chooser')
options=('!strip' '!debug' '!lto')
source=('rivplayer' 'rivplayer.desktop' 'rivplayer.svg' 'rivplayer.png'
        'Roboto-OFL.txt' 'THIRD-PARTY-NOTICES.txt' 'wavo' 'wavo-LICENSE'
        'translation-runtime.tar.gz' 'Hy-MT3-7B-Q4_K_M.gguf' 'Hy-MT3-LICENSE' 'llama.cpp-LICENSE'
        'gigaam-v3-e2e-rnnt-Q8_0.gguf' 'parakeet-tdt-0.6b-v2-Q8_0.gguf' 'parakeet-ultra-Q8_0.gguf'
        'gigaam-v3-e2e-rnnt-gguf-LICENSE' 'gigaam-v3-e2e-rnnt-gguf-NOTICE'
        'parakeet-tdt-0.6b-v2-gguf-LICENSE' 'parakeet-tdt-0.6b-v2-gguf-NOTICE'
        'parakeet-ultra-gguf-LICENSE' 'parakeet-ultra-gguf-NOTICE')

package() {
    install -Dm755 -t "$pkgdir/usr/lib/rivplayer" "$srcdir/"{rivplayer,wavo}
    install -Dm644 -t "$pkgdir/usr/lib/rivplayer" "$srcdir/"*.gguf
    cp -a -- "$srcdir/mozilla" "$srcdir/translator" "$pkgdir/usr/lib/rivplayer/"
    install -d "$pkgdir/usr/bin"
    ln -s ../lib/rivplayer/rivplayer "$pkgdir/usr/bin/rivplayer"
    install -Dm644 "$srcdir/rivplayer.desktop" "$pkgdir/usr/share/applications/rivplayer.desktop"
    install -Dm644 "$srcdir/rivplayer.svg" "$pkgdir/usr/share/icons/hicolor/scalable/apps/rivplayer.svg"
    install -Dm644 "$srcdir/rivplayer.png" "$pkgdir/usr/share/icons/hicolor/128x128/apps/rivplayer.png"
    install -Dm644 "$srcdir/Roboto-OFL.txt" "$pkgdir/usr/share/licenses/rivplayer/Roboto-OFL.txt"
    install -Dm644 "$srcdir/THIRD-PARTY-NOTICES.txt" "$pkgdir/usr/share/licenses/rivplayer/THIRD-PARTY-NOTICES.txt"
    install -Dm644 -t "$pkgdir/usr/share/licenses/rivplayer" "$srcdir/"{wavo-LICENSE,llama.cpp-LICENSE,Hy-MT3-LICENSE,*-gguf-LICENSE,*-gguf-NOTICE}
}
PKG

checksums=$(makepkg --geninteg)
printf '%s\n' "$checksums" >> PKGBUILD
export PKGDEST="$destination"
makepkg --force
package_file=$(makepkg --packagelist)
printf '%s\n' "$package_file"

if [[ "${1:-}" == --install ]]; then
    sudo pacman -U -- "$package_file"
fi
