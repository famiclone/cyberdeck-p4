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
for app in paint vim desktop doom ltop jelly icefrog scope; do
    cp "${APPS_DIR}/target/riscv32imafc-unknown-none-elf/release/${app}" "${OUT_DIR}/${app}.elf"
done

# Module-bound apps (rear expansion bay): the .mod marker makes the Cyberdeck treat the app as
# inactive unless its module is connected. CRC must match what the module reports.
for mod_app in scope; do
    crc=$(python3 -c "import zlib,sys;print('%08x'%zlib.crc32(open(sys.argv[1],'rb').read()))" "${OUT_DIR}/${mod_app}.elf")
    printf "module=%s\ncrc=%s\n" "${mod_app}" "${crc}" > "${OUT_DIR}/${mod_app}.mod"
done

ls -lh "${OUT_DIR}"/*.elf
