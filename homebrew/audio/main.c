// audout test: 1 second of a 440 Hz sine (left) and 880 Hz (right), double-buffered.
#include <switch.h>
#include <stdio.h>
#include <string.h>
#include <stdarg.h>
#include <malloc.h>
#include <math.h>

static void out(const char *fmt, ...) {
    char b[256]; va_list a; va_start(a, fmt); vsnprintf(b, sizeof b, fmt, a); va_end(a);
    svcOutputDebugString(b, strlen(b));
}

#define RATE 48000
#define FRAMES 4800 /* 100 ms per buffer */
#define BUFSZ ((FRAMES * 4 + 0xFFF) & ~0xFFF)

int main(int argc, char **argv) {
    Result rc = audoutInitialize();
    if (R_SUCCEEDED(rc)) rc = audoutStartAudioOut();
    out("audout rc=0x%x rate=%u ch=%u\n", rc, audoutGetSampleRate(), audoutGetChannelCount());
    AudioOutBuffer bufs[2];
    s16 *data[2];
    for (int i = 0; i < 2; i++) {
        data[i] = memalign(0x1000, BUFSZ);
        bufs[i] = (AudioOutBuffer){ .next = NULL, .buffer = data[i], .buffer_size = BUFSZ, .data_size = FRAMES * 4, .data_offset = 0 };
    }
    long t = 0;
    int played = 0;
    for (int n = 0; n < 10; n++) {
        int i = n & 1;
        for (int f = 0; f < FRAMES; f++, t++) {
            data[i][2 * f] = (s16)(12000 * sinf(2 * M_PI * 440 * t / RATE));
            data[i][2 * f + 1] = (s16)(12000 * sinf(2 * M_PI * 880 * t / RATE));
        }
        AudioOutBuffer *rel = NULL;
        if (n >= 2) { u32 cnt = 0; audoutWaitPlayFinish(&rel, &cnt, UINT64_MAX); played += rel != NULL; }
        audoutAppendAudioOutBuffer(&bufs[i]);
    }
    for (int k = 0; k < 2; k++) { AudioOutBuffer *rel = NULL; u32 cnt = 0; audoutWaitPlayFinish(&rel, &cnt, UINT64_MAX); played += rel != NULL; }
    out("audio played %d buffers\n", played);
    audoutStopAudioOut();
    audoutExit();
    return 0;
}
