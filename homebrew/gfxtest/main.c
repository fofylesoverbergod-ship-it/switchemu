// Framebuffer graphics + pad input + sdmc file I/O.
#include <switch.h>
#include <stdio.h>
#include <string.h>
#include <dirent.h>

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

int main(int argc, char **argv) {
    char b[256];
    // --- files ---
    FILE *f = fopen("sdmc:/hello.txt", "r");
    if (f) { char line[64] = {0}; fgets(line, sizeof line, f); fclose(f); snprintf(b, sizeof b, "read: %s", line); out(b); }
    else out("fopen(hello.txt) failed\n");
    f = fopen("sdmc:/written_by_switch.txt", "w");
    if (f) { fprintf(f, "written from guest, 2+2=%d\n", 2 + 2); fclose(f); out("wrote written_by_switch.txt\n"); }
    DIR *d = opendir("sdmc:/");
    if (d) { struct dirent *e; while ((e = readdir(d))) { snprintf(b, sizeof b, "dir: %s\n", e->d_name); out(b); } closedir(d); }

    // --- input + graphics ---
    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    PadState pad; padInitializeDefault(&pad);
    Framebuffer fb;
    Result rc = framebufferCreate(&fb, nwindowGetDefault(), 1280, 720, PIXEL_FORMAT_RGBA_8888, 2);
    if (R_FAILED(rc)) { snprintf(b, sizeof b, "framebufferCreate failed %x\n", rc); out(b); return 1; }
    framebufferMakeLinear(&fb);
    int sx = 600, sy = 320, frame = 0;
    while (appletMainLoop()) {
        padUpdate(&pad);
        u64 held = padGetButtons(&pad);
        if (padGetButtonsDown(&pad) & HidNpadButton_Plus) { out("PLUS pressed, exiting\n"); break; }
        if (held & HidNpadButton_Left) sx -= 8;
        if (held & HidNpadButton_Right) sx += 8;
        if (held & HidNpadButton_Up) sy -= 8;
        if (held & HidNpadButton_Down) sy += 8;
        u32 stride; u32 *px = (u32*)framebufferBegin(&fb, &stride);
        for (int y = 0; y < 720; y++) for (int x = 0; x < 1280; x++) {
            u32 r = x * 255 / 1280, g = y * 255 / 720, bl = (frame * 2) & 0xFF;
            if (x >= sx && x < sx + 80 && y >= sy && y < sy + 80) r = g = bl = 255;
            px[y * stride / 4 + x] = RGBA8_MAXALPHA(r, g, bl);
        }
        framebufferEnd(&fb);
        if (++frame % 30 == 0) { snprintf(b, sizeof b, "frame %d square at %d,%d\n", frame, sx, sy); out(b); }
    }
    framebufferClose(&fb);
    return 0;
}
