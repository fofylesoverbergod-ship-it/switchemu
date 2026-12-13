"""Builds tests/hello.nro: a hand-assembled AArch64 homebrew that prints
'Hello from Switch!' 3 times via a BL'd subroutine, then counts with STP/LDP,
and exits via svcExitProcess. No devkitPro needed."""
import struct, sys, os

def B(off): return 0x14000000 | ((off >> 2) & 0x3FFFFFF)
def BL(off): return 0x94000000 | ((off >> 2) & 0x3FFFFFF)
def ADR(rd, off): return 0x10000000 | ((off & 3) << 29) | (((off >> 2) & 0x7FFFF) << 5) | rd
def MOVZ(rd, imm): return 0xD2800000 | (imm << 5) | rd
def SVC(n): return 0xD4000001 | (n << 5)
def SUBS_IMM(rd, rn, imm): return 0xF1000000 | (imm << 10) | (rn << 5) | rd
def BCOND(off, cond): return 0x54000000 | (((off >> 2) & 0x7FFFF) << 5) | cond
def STP_PRE(rt, rt2, rn, imm): return 0xA9800000 | (((imm // 8) & 0x7F) << 15) | (rt2 << 10) | (rn << 5) | rt
def LDP_POST(rt, rt2, rn, imm): return 0xA8C00000 | (((imm // 8) & 0x7F) << 15) | (rt2 << 10) | (rn << 5) | rt
RET = 0xD65F03C0
NE = 1

msg = b"Hello from Switch!\n"
code = []
def here(): return 0x80 + len(code) * 4

# main @0x80
code.append(MOVZ(19, 3))                 # x19 = 3
loop = here()
code.append(BL(0))                        # bl print (patched)
bl_idx = len(code) - 1
code.append(SUBS_IMM(19, 19, 1))
code.append(BCOND(loop - here(), NE))
code.append(SVC(0x07))                    # ExitProcess
# print subroutine
print_fn = here()
code.append(STP_PRE(29, 30, 31, -16))     # stp x29, x30, [sp, #-16]!
adr_idx = len(code); code.append(0)
code.append(MOVZ(1, len(msg)))
code.append(SVC(0x27))                    # OutputDebugString
code.append(LDP_POST(29, 30, 31, 16))     # ldp x29, x30, [sp], #16
code.append(RET)
msg_off = here()
code[bl_idx] = BL(print_fn - (0x80 + bl_idx * 4))
code[adr_idx] = ADR(0, msg_off - (0x80 + adr_idx * 4))

text = struct.pack("<I", B(0x80)) + b"\0" * 0x7C + b"".join(struct.pack("<I", w) for w in code) + msg
text += b"\0" * (-len(text) % 0x1000)
size = len(text)
hdr = struct.pack("<4sIII", b"NRO0", 0, size, 0)
hdr += struct.pack("<6I", 0, size, size, 0, size, 0)  # text, ro, data
hdr += struct.pack("<I", 0x1000)                         # bss
img = bytearray(text)
img[0x10:0x10 + len(hdr)] = hdr
out = sys.argv[1] if len(sys.argv) > 1 else "tests/hello.nro"
os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
open(out, "wb").write(img)
print("wrote", out, len(img), "bytes")
