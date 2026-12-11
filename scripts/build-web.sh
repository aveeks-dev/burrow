#!/bin/sh
# Build the WebAssembly module and copy it next to the demo page.
set -e
cd "$(dirname "$0")/.."
cargo build --release --lib --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/burrow.wasm web/burrow.wasm
ls -l web/burrow.wasm
