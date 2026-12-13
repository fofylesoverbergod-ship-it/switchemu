// Real libnx homebrew test: libc + float/double + string ops, output via svcOutputDebugString.
#include <switch.h>
#include <stdio.h>
#include <string.h>
#include <math.h>
#include <stdlib.h>

void __appInit(void) {}   // no system services yet (no IPC in the emulator)
void __appExit(void) {}

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

int main(int argc, char **argv) {
    char buf[256];
    out("libnx homebrew running!\n");
    double acc = 0;
    for (int i = 1; i <= 1000; i++) acc += 1.0 / ((double)i * i);
    snprintf(buf, sizeof buf, "basel(1000) = %.6f  (pi^2/6 = %.6f)\n", acc, M_PI * M_PI / 6);
    out(buf);
    float v[8]; for (int i = 0; i < 8; i++) v[i] = sqrtf((float)i);
    float s = 0; for (int i = 0; i < 8; i++) s += v[i] * 2.0f;
    snprintf(buf, sizeof buf, "sum 2*sqrt(0..7) = %.4f\n", s);
    out(buf);
    char *p = malloc(1000); memset(p, 'x', 999); p[999] = 0;
    snprintf(buf, sizeof buf, "malloc+memset strlen = %zu\n", strlen(p));
    out(buf); free(p);
    return 0;
}
