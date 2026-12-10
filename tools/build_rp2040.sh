#!/usr/bin/env bash
# Builds the RP2040 lab cartridge firmware. Run tools/build_apps.sh first: the firmware
# embeds sdcard/apps/scope.elf, which the Cyberdeck installs when the module is plugged in.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}/rp2040_lab"

cargo build --release \
    -Z build-std=core,compiler_builtins \
    -Z build-std-features=compiler-builtins-mem

ELF="${ROOT_DIR}/rp2040_lab/target/thumbv6m-none-eabi/release/rp2040_lab"
if command -v elf2uf2-rs >/dev/null 2>&1; then
    elf2uf2-rs "${ELF}" "${ELF}.uf2"
    echo "UF2: ${ELF}.uf2 (copy to the RPI-RP2 drive in BOOTSEL mode)"
elif command -v arm-none-eabi-objcopy >/dev/null 2>&1; then
    arm-none-eabi-objcopy -O binary "${ELF}" "${ELF}.bin"
    python3 - "${ELF}.bin" "${ELF}.uf2" <<'EOF'
import struct, sys
data = open(sys.argv[1], 'rb').read()
if len(data) % 256:
    data += b'\x00' * (256 - len(data) % 256)
n = len(data) // 256
with open(sys.argv[2], 'wb') as out:
    for i in range(n):
        hdr = struct.pack('<IIIIIIII', 0x0A324655, 0x9E5D5157, 0x00002000, 0x10000000 + i * 256, 256, i, n, 0xE48BFF56)
        out.write(hdr + data[i*256:(i+1)*256].ljust(476, b'\x00') + struct.pack('<I', 0x0AB16F30))
EOF
    rm -f "${ELF}.bin"
    echo "UF2: ${ELF}.uf2 (copy to the RPI-RP2 drive in BOOTSEL mode)"
else
    echo "ELF: ${ELF} (install elf2uf2-rs or arm-none-eabi-objcopy to generate .uf2)"
fi
