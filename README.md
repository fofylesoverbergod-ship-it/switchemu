# switchemu

Experimental Nintendo Switch emulator written from scratch in Rust. Early stage: it runs
**homebrew** (`.nro` built with devkitPro/libnx), not commercial games.

## What works
- AArch64 interpreter: integer, FP and most AdvSIMD (NEON) instructions, exclusives
- NRO loader + homebrew ABI (loader config, argv, heap override)
- HLE Horizon kernel: handles, threads with a scheduler, mutexes/condvars, events, shared memory
- IPC: HIPC + CMIF incl. domains; services `sm:`, `set:sys`, `applet`, `hid`, `fsp-srv`, `vi`, `nvdrv`
- SD card mapped to a host folder (`sdmc/`), controller input, framebuffer output (block-linear deswizzle)
- Window on Windows; `--headless` everywhere

## Not yet
GPU (Maxwell / shaders), audio, JIT (interpreter is ~20 MIPS), NSP/XCI, Android build.

## Usage
```
cargo build --release
switchemu app.nro [--sdmc DIR] [--headless] [--frames N] [--press BTN:FROM:TO] [--dump frame.ppm] [--ipc]
```
Keys: X=A, Z=B, S=X, A=Y, Q/W=L/R, 1/2=ZL/ZR, Enter=+, Backspace=-, arrows=D-pad, Esc=quit.

Test programs live in `homebrew/` (build with `homebrew/build.sh <dir>`, needs devkitPro).
Unknown IPC commands are stubbed and logged as `[stub]`.

You need to provide your own homebrew; no Nintendo software or keys are included.
