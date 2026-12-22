#!/bin/sh
# Static ARMv7 build (musl) for the Kindle Fire HD 7 "soho".
# Needs: rustup target add armv7-unknown-linux-musleabihf, arm-linux-gnueabihf-gcc
set -e
cd "$(dirname "$0")"
T=armv7-unknown-linux-musleabihf
export CC_armv7_unknown_linux_musleabihf=arm-linux-gnueabihf-gcc
export AR_armv7_unknown_linux_musleabihf=arm-linux-gnueabihf-ar
export CFLAGS_armv7_unknown_linux_musleabihf="-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -fno-stack-protector"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld
# musl has no separate libdl, but a crate asks for it
mkdir -p target/ldl && arm-linux-gnueabihf-ar rcs target/ldl/libdl.a
export RUSTFLAGS="-C target-cpu=cortex-a9 -C link-self-contained=yes -L $PWD/target/ldl"
cargo build --release --target $T
ls -l target/$T/release/f800-ha
