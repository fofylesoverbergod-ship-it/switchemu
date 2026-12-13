#!/bin/sh
# usage: tools/run_hb.sh <nro> ; on cpu error, disassembles the faulting instruction from the matching .elf
HERE=$(cd "$(dirname "$0")/.." && pwd)
EMU=${EMU:-$(ls "$HERE"/target/*/release/switchemu* "$HERE"/target/release/switchemu* 2>/dev/null | head -1)}
DKP=${DEVKITPRO:-/opt/devkitpro}
out=$("$EMU" "$1" --headless 2>&1); echo "$out" | tail -6
pc=$(echo "$out" | grep -oE "at pc 0x[0-9a-f]+|at 0x[0-9a-f]+\)?$" | grep -oE "0x[0-9a-f]+" | head -1)
if [ -n "$pc" ]; then
  off=$(printf "0x%x" $((pc - 0x8000000)))
  "$DKP/devkitA64/bin/aarch64-none-elf-objdump" -d "${1%.nro}.elf" --start-address=$off --stop-address=$((off+4)) | tail -1
fi
