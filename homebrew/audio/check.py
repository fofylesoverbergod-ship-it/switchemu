# Checks the WAV captured from homebrew/audio: ~1 s of 440 Hz (left) / 880 Hz (right).
import sys, struct
d = open(sys.argv[1], 'rb').read()[44:]
s = struct.unpack('<%dh' % (len(d) // 2), d)
L, R = s[0::2], s[1::2]
nz = [i for i, v in enumerate(L) if v != 0]
assert nz, "silence"
span = nz[-1] - nz[0] + 1
def freq(x):
    x = x[nz[0]:nz[-1]]
    return sum(1 for a, b in zip(x, x[1:]) if a < 0 <= b) * 48000 / len(x)
fl, fr, peak = freq(L), freq(R), max(L)
print("span %d frames, L %.1f Hz, R %.1f Hz, peak %d" % (span, fl, fr, peak))
ok = 47000 <= span <= 49000 and abs(fl - 440) < 3 and abs(fr - 880) < 5 and 11000 < peak <= 12000
sys.exit(0 if ok else 1)
