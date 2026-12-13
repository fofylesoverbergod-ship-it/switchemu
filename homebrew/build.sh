#!/bin/sh
# usage: homebrew/build.sh <dir>  -> builds <dir>/main.c into <dir>/<name>.nro with libnx (needs devkitPro)
set -e
: "${DEVKITPRO:=/opt/devkitpro}"; export DEVKITPRO
D=$DEVKITPRO; PATH=$D/devkitA64/bin:$D/tools/bin:$PATH
dir=$1; name=$(basename "$dir")
A="-march=armv8-a+crc+crypto -mtune=cortex-a57 -mtp=soft -fPIE"
aarch64-none-elf-gcc -O2 $A -ffunction-sections -D__SWITCH__ -I$D/libnx/include -c "$dir/main.c" -o "$dir/main.o"
aarch64-none-elf-gcc -specs=$D/libnx/switch.specs $A "$dir/main.o" -L$D/libnx/lib ${LIBS:-} -lnx -lm -o "$dir/$name.elf"
elf2nro "$dir/$name.elf" "$dir/$name.nro"
