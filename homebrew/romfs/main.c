// RomFS test (run as NSO: libnx then reads RomFS through fsOpenDataStorageByCurrentProcess).
#include <switch.h>
#include <stdio.h>
#include <string.h>
#include <dirent.h>
#include <stdarg.h>

static void out(const char *fmt, ...) {
    char b[256]; va_list a; va_start(a, fmt); vsnprintf(b, sizeof b, fmt, a); va_end(a);
    svcOutputDebugString(b, strlen(b));
}

int main(int argc, char **argv) {
    Result rc = romfsInit();
    out("romfsInit rc=0x%x\n", rc);
    FILE *f = fopen("romfs:/hello.txt", "r");
    char line[64] = {0};
    if (f) { fgets(line, sizeof line, f); fclose(f); }
    out("hello.txt: %s", line);
    f = fopen("romfs:/dir/big.bin", "rb");
    unsigned long sum = 0, n = 0;
    if (f) { int c; while ((c = fgetc(f)) != EOF) { sum += (unsigned)c * (n % 13 + 1); n++; } fclose(f); }
    out("big.bin: %lu bytes, checksum %lu\n", n, sum);
    DIR *d = opendir("romfs:/");
    struct dirent *e;
    if (d) { while ((e = readdir(d))) out("entry: %s\n", e->d_name); closedir(d); }
    romfsExit();
    return 0;
}
