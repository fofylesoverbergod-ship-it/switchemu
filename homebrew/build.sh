#!/bin/sh
# usage: homebrew/build.sh <dir>  -> builds <dir>/main.c into <dir>/<name>.nro with libnx (needs devkitPro)
# Shaders <dir>/vsh.glsl, <dir>/fsh.glsl are compiled with uam and linked in as vsh_dksh / fsh_dksh.
set -e
: "${DEVKITPRO:=/opt/devkitpro}"; export DEVKITPRO
D=$DEVKITPRO; PATH=$D/devkitA64/bin:$D/tools/bin:$PATH
dir=$1; name=$(basename "$dir")
A="-march=armv8-a+crc+crypto -mtune=cortex-a57 -mtp=soft -fPIE"
objs="$dir/main.o"
for g in "$dir"/*.glsl; do
  [ -f "$g" ] || continue
  b=$(basename "$g" .glsl)
  case $b in vsh*) st=vert;; fsh*) st=frag;; *) st=vert;; esac
  uam -s $st -o "$dir/$b.dksh" "$g"
  (cd "$dir" && bin2s -a 64 "$b.dksh" > "$b.s")
  aarch64-none-elf-gcc -x assembler-with-cpp -c "$dir/$b.s" -o "$dir/$b.o"
  objs="$objs $dir/$b.o"
done
aarch64-none-elf-gcc -O2 $A -ffunction-sections -D__SWITCH__ -I$D/libnx/include -c "$dir/main.c" -o "$dir/main.o"
aarch64-none-elf-gcc -specs=$D/libnx/switch.specs $A $objs -L$D/libnx/lib ${LIBS:-} -lnx -lm -o "$dir/$name.elf"
elf2nro "$dir/$name.elf" "$dir/$name.nro"
