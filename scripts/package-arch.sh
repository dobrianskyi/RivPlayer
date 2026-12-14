#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
release="$root/target/release/rivplayer"
destination="$root/dist/arch"
cache="$root/target/subtitle-tools"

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

# Component package versions are independent of Cargo and player revisions.
mode=${1:---player}
case "$mode" in
    --help | -h)
        echo "Usage: $0 [--player|--engines|--all|--install|--portable|--portable-core]"
        exit 0
        ;;
    --player | --engines | --all | --install | --portable | --portable-core) ;;
    *)
        echo "Unknown mode: $mode" >&2
        exit 2
        ;;
esac
[[ $# -le 1 ]] || exit 2
assets=()
make_component() {
    local name=$1 ver=$2 rel=$3 desc=$4
    local output="$destination/$name-$ver-$rel-x86_64.pkg.tar.zst"
    assets+=("$output")
    if [[ $name != rivplayer && -s $output ]]; then return; fi
    local work="$staging/$name-build"
    mkdir -p "$work/payload/usr/lib/rivplayer"
    local lib="$work/payload/usr/lib/rivplayer" share="$work/payload/usr/share"
    local licenses="$share/licenses/$name"
    mkdir -p "$licenses"
    local deps=() optional=() spdx=()
    case "$name" in
        rivplayer)
            python3 "$root/scripts/notices.py"
            install -Dm755 "$release" "$lib/rivplayer"
            mkdir -p "$work/payload/usr/bin"
            ln -s ../lib/rivplayer/rivplayer "$work/payload/usr/bin/rivplayer"
            install -Dm644 "$root/assets/rivplayer.desktop" "$share/applications/rivplayer.desktop"
            install -Dm644 "$root/assets/rivplayer.svg" "$share/icons/hicolor/scalable/apps/rivplayer.svg"
            install -Dm644 "$root/assets/rivplayer.png" "$share/icons/hicolor/128x128/apps/rivplayer.png"
            install -m644 "$root/assets/Roboto-OFL.txt" "$root/docs/THIRD-PARTY-NOTICES.txt" "$licenses/"
            deps=(glibc libgcc alsa-lib libglvnd libxkbcommon wayland libx11 libxcb libxcursor libxi libxrandr desktop-file-utils shared-mime-info)
            optional=('rivplayer-mozilla: offline English/Russian translation' 'rivplayer-model-hy-mt: alternative translation' 'rivplayer-model-english: English speech recognition' 'rivplayer-model-russian: Russian speech recognition' 'rivplayer-model-multilingual: multilingual recognition' 'libva: hardware decoding' 'mesa: software rendering' 'xdg-desktop-portal: file chooser' 'zenity: fallback file chooser')
            ;;
        rivplayer-mozilla)
            mkdir -p -- "$staging/mozilla"
            while read -r asset checksum url; do
                fetch "$url" "mozilla-$asset" "$checksum"
                cp --reflink=auto -- "$cache/mozilla-$asset" "$staging/mozilla/$asset"
            done <"$root/assets/mozilla/downloads.txt"
            node_release=node-v24.22.3-linux-x64
            fetch "https://nodejs.org/dist/v24.22.3/$node_release.tar.xz" "$node_release.tar.xz" \
                4f2b175a6d53a5c617a80dba2676238a0688cef28c6da4eba35c7d844e66fcfb
            tar -xJf "$cache/$node_release.tar.xz" -C "$staging" "$node_release/bin/node" "$node_release/LICENSE"
            mv -- "$staging/$node_release/bin/node" "$staging/mozilla/node"
            mv -- "$staging/$node_release/LICENSE" "$staging/mozilla/node-LICENSE"
            cp -- "$root/assets/mozilla/server.cjs" "$staging/mozilla/"
            mv "$staging/mozilla" "$lib/"
            deps=(glibc libstdc++ libgcc)
            spdx=(MPL-2.0 MIT)
            ;;
        rivplayer-wavo)
            wavo_version=0.6.0
            wavo_base="https://github.com/vladkens/wavo/releases/download/v$wavo_version"
            fetch "$wavo_base/wavo-v$wavo_version-x86_64-unknown-linux-gnu.tar.gz" wavo.tar.gz \
                cbd0a93323bd389e328a19b00c5145fddcd5635e0ea4c3c56d4f157caef74f58
            tar -xzf "$cache/wavo.tar.gz" -C "$staging" wavo LICENSE
            mv -- "$staging/LICENSE" "$staging/wavo-LICENSE"
            mv "$staging/wavo" "$lib/"
            mv "$staging/wavo-LICENSE" "$licenses/"
            deps=(glibc libstdc++)
            spdx=(MIT)
            ;;
        rivplayer-hy-mt-runtime)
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
            mv "$staging/translator" "$lib/"
            mv "$staging/llama.cpp-LICENSE" "$licenses/"
            deps=(glibc libstdc++ libgomp 'libssl.so=3-64')
            spdx=(MIT)
            ;;
    esac
    (
        cd "$work"
        printf 'pkgname=%q\npkgver=%q\npkgrel=%q\npkgdesc=%q\n' "$name" "$ver" "$rel" "$desc"
        printf 'arch=(x86_64)\nurl=https://github.com/dobrianskyi/RivPlayer\n'
        declare -p deps optional spdx
        [[ $name != rivplayer ]] || echo "conflicts=('rvideoplayer'); replaces=('rvideoplayer')"
        cat <<'PKG'
depends=("${deps[@]}")
optdepends=("${optional[@]}")
license=("${spdx[@]}")
options=('!strip' '!debug' '!lto')
package() {
    cp -a -- "$startdir/payload/." "$pkgdir/"
}
PKG
    ) >"$work/PKGBUILD"
    (cd "$work" && PKGDEST="$destination" makepkg --force --nodeps)
}

legacy=false
if [[ $mode == --install ]] && pacman -Ql rivplayer 2>/dev/null | grep -F '/usr/lib/rivplayer/Hy-MT3-' >/dev/null; then legacy=true; fi

if [[ $mode != --engines ]]; then
    make_component rivplayer "$version" "$pkgrel" 'Native Linux media player and offline study dictionary'
fi
if [[ $mode != --player && $mode != --portable-core ]]; then
    if [[ $mode != --install || $legacy == true ]] || ! pacman -Q rivplayer >/dev/null 2>&1; then
        make_component rivplayer-mozilla 1 1 'Offline Mozilla English/Russian translator for RivPlayer'
    fi
    if [[ $mode != --install || $legacy == true ]]; then
        make_component rivplayer-wavo 0.6.0 1 'Offline speech recognition runtime for RivPlayer'
        make_component rivplayer-hy-mt-runtime 12823 1 'Hy-MT translation runtime for RivPlayer'
    fi
fi
if [[ $mode == --all || $mode == --portable || $legacy == true ]]; then
    for model in english russian multilingual hy-mt; do
        file="$destination/rivplayer-model-$model-1-1-any.pkg.tar.zst"
        if [[ ! -s $file ]]; then
            RIVPLAYER_MODEL_CACHE="$cache" "$root/scripts/build-model-pack.sh" "$model" "$destination"
        fi
        assets+=("$file")
    done
fi
if [[ $mode == --portable || $mode == --portable-core ]]; then
    bundle="rivplayer-$version-${mode#--}-linux-x86_64"
    mkdir "$staging/unpack"
    for file in "${assets[@]}"; do bsdtar -xf "$file" -C "$staging/unpack" usr; done
    mv "$staging/unpack/usr/lib/rivplayer" "$staging/$bundle"
    mv "$staging/unpack/usr/share/licenses" "$staging/$bundle/licenses"
    tar -C "$staging" -I 'gzip -1' -cf "$root/dist/$bundle.tar.gz" "$bundle"
elif [[ $mode == --install ]]; then
    # Without a terminal (an agent or a launcher), pacman cannot ask to proceed.
    confirm=()
    [[ -t 0 ]] || confirm=(--noconfirm)
    sudo pacman -U --needed "${confirm[@]}" -- "${assets[@]}"
fi
printf '%s\n' "${assets[@]}"
