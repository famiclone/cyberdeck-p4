#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPS_DIR="${ROOT_DIR}/apps"
OUT_DIR="${ROOT_DIR}/sdcard/apps"

cd "${APPS_DIR}"
cargo build --release \
    -Z build-std=core,alloc,compiler_builtins \
    -Z build-std-features=compiler-builtins-mem

mkdir -p "${OUT_DIR}"
for app in paint vim desktop doom ltop jelly icefrog; do
    cp "${APPS_DIR}/target/riscv32imafc-unknown-none-elf/release/${app}" "${OUT_DIR}/${app}.elf"
done

ls -lh "${OUT_DIR}"/*.elf
