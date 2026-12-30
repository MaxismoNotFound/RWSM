#!/bin/sh
# Builds macbench for macOS on Windows. rustc wants an SDK only for the names of macOS's libraries, so stand-ins do;
# the functions are looked up when macOS starts the program.
set -e
here=$(cd "$(dirname "$0")" && pwd -W 2>/dev/null || pwd)
out="$here/../target/guest"
stub() {
    mkdir -p "$out/sdk/$(dirname "$1")"
    printf -- "--- !tapi-tbd\ntbd-version: 4\ntargets: [ x86_64-macos ]\ninstall-name: '%s'\n...\n" "$2" > "$out/sdk/$1"
}
for lib in System c m iconv; do stub usr/lib/lib$lib.tbd /usr/lib/libSystem.B.dylib; done
stub usr/lib/libobjc.tbd /usr/lib/libobjc.A.dylib
for f in Metal CoreGraphics Foundation IOSurface; do
    stub System/Library/Frameworks/$f.framework/$f.tbd /System/Library/Frameworks/$f.framework/$f
done
MACOSX_DEPLOYMENT_TARGET=13.0 SDKROOT="$out/sdk" rustc --edition 2021 -O -C panic=abort --target x86_64-apple-darwin \
    -C linker=rust-lld -C linker-flavor=ld64.lld -C link-arg=-undefined -C link-arg=dynamic_lookup \
    -C link-arg=-F"$out/sdk/System/Library/Frameworks" -L "$out/sdk/usr/lib" \
    -C link-arg=-platform_version -C link-arg=macos -C link-arg=13.0 -C link-arg=26.0 \
    -o "$out/macbench" "$here/macbench.rs"
