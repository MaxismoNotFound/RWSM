#!/bin/sh
# Builds work.rs three times: for this PC, for ARM, and for ARM with signed return addresses, as macOS's own programs
# have them. Loops aren't turned into vector code, so that both processors get the same kind of work.
set -e
cd "$(dirname "$0")"
out=../target/guest
mkdir -p "$out"
common="--edition 2021 -O -C panic=abort -C codegen-units=1 -C no-vectorize-loops -C no-vectorize-slp -C llvm-args=-disable-loop-idiom-memcpy"
arm="--target aarch64-unknown-none -C target-cpu=apple-m1 -C target-feature=-strict-align -C linker=rust-lld -C link-arg=-Tarm.ld -C relocation-model=static"
rustc $common -o "$out/work-native.exe" native.rs
rustc $common $arm -o "$out/work-arm" arm.rs
RUSTC_BOOTSTRAP=1 rustc $common $arm -Z branch-protection=pac-ret,b-key -C unsafe-allow-abi-mismatch=branch-protection -o "$out/work-arm-signed" arm.rs
