#!/usr/bin/env bash
# Purpose: Extract the verified LLVM build inputs and Darwin headers for one release target.
# Pattern: Build Adapter.
# Usage: release.yml supplies a target and a fresh directory with an optional downloads cache.
# Related: .github/workflows/release.yml, crates/kodstar-clang/build/resources.rs, crates/kodstar-clang/native/SOURCE.json.

set -euo pipefail

target="$1"
directory="$2"
llvm_version=23.1.7
zig_version=0.17.1
case "$target" in
    aarch64-apple-darwin)
        llvm_digest=a78f2056866adf23d643c8656da97c19d52dc22732fd480491b945c95e5166e7
        llvm_tree="llvm/${llvm_version}_1"
        ;;
    x86_64-unknown-linux-gnu)
        llvm_digest=bfee2ae6c504a25959214f4af7bfaa7e29b4aaef54f98f59daa3385449c5baf0
        llvm_tree="LLVM-$llvm_version-Linux-X64"
        ;;
    *)
        printf 'Unsupported release target %s.\n' "$target" >&2
        exit 2
        ;;
esac

mkdir -p "$directory/downloads"
cd "$directory"
mkdir llvm

verify() {
    if command -v sha256sum >/dev/null; then
        printf '%s  %s\n' "$1" "$2" | sha256sum -c -
    else
        printf '%s  %s\n' "$1" "$2" | shasum -a 256 -c -
    fi
}

fetch_verified() {
    local url="$1" file="$2" digest="$3"
    shift 3
    if [[ -f "$file" ]] && verify "$digest" "$file"; then
        return
    fi
    # Cache only complete, verified upstream archives, never relocated executables.
    curl --fail --location --silent --show-error --retry 3 --output download.part "$@" "$url"
    verify "$digest" download.part
    mv download.part "$file"
}

# llvm-config --link-static --libfiles all includes Polly. Keep its archives
# alongside Clang and LLVM, but omit tools, runtimes and unrelated frontends.
inputs=("$llvm_tree/bin/llvm-config" "$llvm_tree/include/"{clang,clang-c,llvm,llvm-c,c++}
        "$llvm_tree/lib/clang/23/include" "$llvm_tree/lib/lib"{clang,LLVM,Polly}"*.a")
if [[ "$target" == x86_64-unknown-linux-gnu ]]; then
    archive="$llvm_tree.tar.zst"
    fetch_verified "https://github.com/llvm/llvm-project/releases/download/llvmorg-$llvm_version/$archive" \
        "downloads/$archive" "$llvm_digest"
    # The release frame requires a 1 GiB window.
    config="include/$target/c++/v1/__config_site"
    zstd --memory=1024MB -dc "downloads/$archive" |
        tar -xf - -C llvm --strip-components 1 --wildcards "${inputs[@]}" "$llvm_tree/$config"
    cp "llvm/$config" llvm/include/c++/v1/__config_site
else
    # The 23.1.7 release has no upstream macOS archive. Use the pinned Tahoe bottle.
    archive="downloads/llvm-$llvm_version.arm64_tahoe.bottle.tar.gz"
    fetch_verified "https://ghcr.io/v2/homebrew/core/llvm/blobs/sha256:$llvm_digest" \
        "$archive" "$llvm_digest" --header 'Authorization: Bearer QQ=='
    tar -xzf "$archive" -C llvm --strip-components 2 "${inputs[@]}"
    chmod u+w llvm/bin/llvm-config
    install_name_tool \
        -change '@@HOMEBREW_PREFIX@@/opt/z3/lib/libz3.5.5.dylib' "$(brew --prefix z3)/lib/libz3.dylib" \
        -change '@@HOMEBREW_PREFIX@@/opt/zstd/lib/libzstd.1.dylib' "$(brew --prefix zstd)/lib/libzstd.1.dylib" \
        llvm/bin/llvm-config
    codesign --force --sign - llvm/bin/llvm-config

    zig_tree="zig-aarch64-macos-$zig_version"
    fetch_verified "https://ziglang.org/download/$zig_version/$zig_tree.tar.xz" \
        "downloads/$zig_tree.tar.xz" 75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d
    mkdir zig
    tar -xJf "downloads/$zig_tree.tar.xz" -C zig --strip-components 1 \
        "$zig_tree/lib/libc/include/any-darwin-any"
fi
