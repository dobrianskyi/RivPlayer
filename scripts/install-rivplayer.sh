#!/usr/bin/env bash
# Arch Linux x86_64 release installer. Run as the desktop user.
set -euo pipefail
tag=v0.2.0
# Assets keep their original release URLs when newer player-only releases ship.
declare -A published=(["rivplayer-mozilla"]=v0.2.0 ["rivplayer-wavo"]=v0.2.0 ["rivplayer-hy-mt-runtime"]=v0.2.0)
for model in english russian multilingual hy-mt; do published["rivplayer-model-$model"]=v0.2.0; done
base=https://github.com/dobrianskyi/RivPlayer/releases/download
mode=install
folder=${XDG_CACHE_HOME:-$HOME/.cache}/rivplayer/packages
core_only=false
models=()
usage() {
    cat <<'HELP'
Usage: bash install-rivplayer.sh [--prepare DIR | --offline DIR] [--core-only | --all | --model NAME ...]
Default: RivPlayer + Mozilla. Names: english, russian, multilingual, hy-mt.
--prepare downloads ready-to-install packages from GitHub Releases for offline use.
--offline installs packages from a prepared directory. Offline Arch system dependencies must already be installed.
Legacy all-in-one installations keep all four models during migration.
HELP
}
while (($#)); do
    case "$1" in
        --help | -h)
            usage
            exit 0
            ;;
        --prepare | --offline)
            [[ $mode == install ]] || {
                usage >&2
                exit 2
            }
            mode=${1#--}
            folder=${2:?Missing folder}
            shift
            ;;
        --core-only) core_only=true ;;
        --all) models=(english russian multilingual hy-mt) ;;
        --model)
            case "${2:-}" in english | russian | multilingual | hy-mt) models+=("$2") ;; *)
                usage >&2
                exit 2
                ;;
            esac
            shift
            ;;
        *)
            usage >&2
            exit 2
            ;;
    esac
    shift
done
[[ $(uname -m) == x86_64 ]] || {
    echo 'Requires Arch Linux x86_64.' >&2
    exit 1
}
if $core_only && ((${#models[@]})); then
    usage >&2
    exit 2
fi
if [[ $mode != prepare ]] && pacman -Ql rivplayer 2>/dev/null | grep -F '/usr/lib/rivplayer/Hy-MT3-' >/dev/null; then
    echo 'Migrating the previous all-in-one installation, preserving all features.'
    models=(english russian multilingual hy-mt)
    core_only=false
fi
if [[ $mode != offline ]]; then mkdir -p -- "$folder"; fi
folder=$(realpath -- "$folder")
if [[ $mode != offline ]]; then
    exec {lock}<"$folder"
    flock "$lock"
fi
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
download() {
    curl -fL --retry 3 --output "$2" "$1"
}
get_asset() {
    local release=$1 file=$2 manifest="$tmp/$1.sums" sum
    if [[ ! -s $manifest ]]; then download "$base/$release/SHA256SUMS" "$manifest"; fi
    sum=$(awk -v file="$file" '$2==file {print $1}' "$manifest")
    [[ $sum =~ ^[a-f0-9]{64}$ ]] || {
        echo "Missing checksum for $file" >&2
        exit 1
    }
    if [[ -f "$folder/$file" ]] && echo "$sum  $folder/$file" | sha256sum --check --status; then return; fi
    local part="$folder/.$file.partial"
    if ! curl -fL --retry 3 -C - --output "$part" "$base/$release/$file"; then
        echo "Download interrupted: $file. Run the same command again to resume." >&2
        exit 1
    fi
    if ! echo "$sum  $part" | sha256sum --check --status; then
        rm -f -- "$part"
        echo "Invalid download: $file. Run the same command again to retry." >&2
        exit 1
    fi
    mv -- "$part" "$folder/$file"
}
get_hy_mt() {
    local release=$1 file=$2 index assembled
    local sum=702c06ed49587b24711d233a1f52a15e581aca97a7ead1ef1278bac2dd9b6942
    if [[ -f "$folder/$file" ]] && echo "$sum  $folder/$file" | sha256sum --check --status; then return; fi
    local parts=()
    for index in 00 01 02 03 04; do
        get_asset "$release" "$file.part$index"
        parts+=("$folder/$file.part$index")
    done
    assembled="$folder/.$file.assembled"
    cat -- "${parts[@]}" >"$assembled"
    echo "$sum  $assembled" | sha256sum --check --status
    mv -- "$assembled" "$folder/$file"
    rm -- "${parts[@]}"
}
packages=()
declare -A seen
queue() {
    local name=$1 version=$2 arch=$3 file installed
    [[ ! ${seen[$name]+yes} ]] || return 0
    seen[$name]=1
    file="$name-$version-$arch.pkg.tar.zst"
    installed=$(pacman -Q "$name" 2>/dev/null || true)
    if [[ $mode != prepare && -n $installed ]] && (($(vercmp "${installed#* }" "$version") >= 0)); then return 0; fi
    if [[ $mode == offline ]]; then
        [[ -f "$folder/$file" ]] || {
            echo "Missing offline package: $file" >&2
            exit 1
        }
        local sum
        sum=$(awk -v f="$file" '$2==f {print $1}' "$folder/OFFLINE-SHA256SUMS")
        if ! [[ $sum =~ ^[a-f0-9]{64}$ ]] || ! echo "$sum  $folder/$file" | sha256sum --check --status; then
            echo "Invalid offline package: $file" >&2
            exit 1
        fi
    elif [[ $name == rivplayer-model-hy-mt ]]; then
        get_hy_mt "${published[$name]}" "$file"
    else
        local release=${published[$name]:-$tag}
        get_asset "$release" "$file"
    fi
    [[ $(pacman -Qp "$folder/$file") == "$name $version" ]] || {
        echo "Unexpected package: $file" >&2
        exit 1
    }
    packages+=("$file")
}
if [[ $mode == offline && ${#models[@]} == 0 && $core_only == false ]]; then
    if ! awk '$2 ~ /^rivplayer-mozilla-/ {found=1} END {exit !found}' "$folder/OFFLINE-SHA256SUMS"; then
        core_only=true
    fi
    for model in english russian multilingual hy-mt; do
        if awk -v f="rivplayer-model-$model-1-1-any.pkg.tar.zst" '$2==f {found=1} END {exit !found}' "$folder/OFFLINE-SHA256SUMS"; then models+=("$model"); fi
    done
fi
if [[ $mode == install && $core_only == false ]]; then
    for model in english russian multilingual hy-mt; do
        if pacman -Q "rivplayer-model-$model" >/dev/null 2>&1; then models+=("$model"); fi
    done
fi
queue rivplayer "${tag#v}-1" x86_64
if ! $core_only; then queue rivplayer-mozilla 1-1 x86_64; fi
for model in "${models[@]}"; do
    if [[ $model == hy-mt ]]; then
        queue rivplayer-hy-mt-runtime 12823-1 x86_64
    else queue rivplayer-wavo 0.6.0-1 x86_64; fi
    queue "rivplayer-model-$model" 1-1 any
done
if [[ $mode == prepare ]]; then
    (cd "$folder" && sha256sum -- "${packages[@]}") >"$tmp/offline.sums"
    install -m644 "$tmp/offline.sums" "$folder/OFFLINE-SHA256SUMS"
    if [[ $(realpath -- "$0") != "$folder/install-rivplayer.sh" ]]; then install -m755 "$0" "$folder/install-rivplayer.sh"; fi
    echo "Offline kit: $folder"
elif ((${#packages[@]})); then
    cd "$folder"
    if [[ $mode == offline ]]; then
        # No repository downloads in offline mode.
        missing=$(pacman -Up --print-format '%l' -- "${packages[@]}")
        if grep -Eq '^(https?|ftp)://' <<<"$missing"; then
            echo 'Install required Arch system dependencies first.' >&2
            exit 1
        fi
    fi
    sudo pacman -U --needed -- "${packages[@]}"
else
    echo 'Selected packages are up to date.'
fi
