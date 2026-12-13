# Reference for homebrew/shaderops: python3 check.py frame.ppm
import math, sys
d = open(sys.argv[1], 'rb').read()
i = d.index(b'255\n') + 4
bad = 0
for y in range(0, 720, 13):
    for x in range(0, 1280, 11):
        checker = ((x >> 5) ^ (y >> 5)) & 1
        n, steps = x % 7 + 3, 0
        while n != 1 and steps < 50:
            n = n // 2 if n % 2 == 0 else 3 * n + 1
            steps += 1
        r, g = (1.0 if checker else 0.0), steps / 20.0
        if y < 360:
            b = min(max(abs(math.sin(x * 0.01)), 0.0), 1.0)
        else:
            t = min(max(x / 1280.0, 0.0), 1.0); b = t * t * (3 - 2 * t)
        exp = [round(min(max(v, 0), 1) * 255) for v in (r, g, b)]
        got = list(d[i + 3 * (y * 1280 + x):][:3])
        if any(abs(a - e) > 2 for a, e in zip(got, exp)):
            if bad < 8: print('mismatch at', (x, y), 'got', got, 'expected', exp)
            bad += 1
print('mismatches:', bad)
sys.exit(1 if bad else 0)
