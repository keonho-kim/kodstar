#!/usr/bin/env bash
# Purpose: Prepare verified LLVM and Darwin header inputs for the release builders.
# Pattern: Build Adapter.
# Usage: release.yml passes the native Rust target and a job-owned directory.
# Related: .github/workflows/release.yml, crates/kodstar-clang/build/resources.rs, crates/kodstar-clang/native/SOURCE.json.

set -euo pipefail

target="$1"
directory="$2"
llvm_version=23.1.7
zig_version=0.17.1
case "$target" in
    aarch64-apple-darwin)
        llvm_digest=a78f2056866adf23d643c8656da97c19d52dc22732fd480491b945c95e5166e7
        ;;
    x86_64-unknown-linux-gnu)
        llvm_digest=bfee2ae6c504a25959214f4af7bfaa7e29b4aaef54f98f59daa3385449c5baf0
        ;;
    *)
        printf 'Unsupported release target %s.\n' "$target" >&2
        exit 2
        ;;
esac

mkdir -p "$directory"
cd "$directory"

fetch_verified() {
    local url="$1" file="$2" checksum="$3"
    shift 3
    if [[ ! -f "$file" ]]; then
        curl --fail --location --silent --show-error --retry 3 --output "$file" "$@" "$url"
    fi
    if command -v sha256sum > /dev/null; then
        printf '%s  %s\n' "$checksum" "$file" | sha256sum -c -
    else
        printf '%s  %s\n' "$checksum" "$file" | shasum -a 256 -c -
    fi
}

if [[ "$target" == x86_64-unknown-linux-gnu ]]; then
    llvm_name="LLVM-$llvm_version-Linux-X64"
    llvm_archive="$llvm_name.tar.zst"
    fetch_verified "https://github.com/llvm/llvm-project/releases/download/llvmorg-$llvm_version/$llvm_archive" \
        "$llvm_archive" "$llvm_digest"
    mkdir llvm
    # LLVM's release frames use a 1 GiB window. Only extract the build inputs.
    zstd --memory=1024MB -dc "$llvm_archive" |
        tar -xf - -C llvm --strip-components 1 "$llvm_name/bin/llvm-config" "$llvm_name/include" "$llvm_name/lib"
    cp "llvm/include/$target/c++/v1/__config_site" "llvm/include/c++/v1/__config_site"
else
    # The upstream 23.1.7 release includes no macOS archive. Pin Homebrew's ARM64 Tahoe build.
    llvm_archive="llvm-$llvm_version.arm64_tahoe.bottle.tar.gz"
    # QQ== is the public anonymous Homebrew registry token.
    fetch_verified "https://ghcr.io/v2/homebrew/core/llvm/blobs/sha256:$llvm_digest" \
        "$llvm_archive" "$llvm_digest" --header 'Authorization: Bearer QQ=='
    llvm_tree="llvm/${llvm_version}_1"
    mkdir llvm
    tar -xzf "$llvm_archive" -C llvm --strip-components 2 \
        "$llvm_tree/bin/llvm-config" "$llvm_tree/include" "$llvm_tree/lib"
    # Relocate the build-time tool only. Clang and LLVM static archives stay byte-identical.
    chmod u+w llvm/bin/llvm-config
    install_name_tool \
        -change '@@HOMEBREW_PREFIX@@/opt/z3/lib/libz3.5.5.dylib' "$(brew --prefix z3)/lib/libz3.dylib" \
        -change '@@HOMEBREW_PREFIX@@/opt/zstd/lib/libzstd.1.dylib' "$(brew --prefix zstd)/lib/libzstd.1.dylib" \
        llvm/bin/llvm-config
    codesign --force --sign - llvm/bin/llvm-config

    zig_archive="zig-aarch64-macos-$zig_version.tar.xz"
    fetch_verified "https://ziglang.org/download/$zig_version/$zig_archive" "$zig_archive" \
        75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d
    mkdir zig
    tar -xJf "$zig_archive" -C zig --strip-components 1
    rm "$zig_archive"
fi
rm "$llvm_archive"
test "$(llvm/bin/llvm-config --version)" = "$llvm_version"
test -f llvm/lib/libclangAST.a
test -f llvm/include/c++/v1/__config_site
