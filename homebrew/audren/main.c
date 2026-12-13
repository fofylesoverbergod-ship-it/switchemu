// audren test through libnx's audio driver: voice 0 = 440 Hz PCM16 @48 kHz to the left,
// voice 1 = 880 Hz PCM16 @22.05 kHz (resampled) to the right; 1 second each, 5 wave buffers.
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

static const AudioRendererConfig cfg = {
    .output_rate = AudioRendererOutputRate_48kHz, .num_voices = 4, .num_effects = 0,
    .num_sinks = 1, .num_mix_objs = 1, .num_mix_buffers = 2,
};

int main(int argc, char **argv) {
    Result rc = audrenInitialize(&cfg);
    AudioDriver drv;
    if (R_SUCCEEDED(rc)) rc = audrvCreate(&drv, &cfg, 2);
    out("audren rc=0x%x\n", rc);
    if (R_FAILED(rc)) return 1;
    static const u8 sink_ch[] = { 0, 1 };
    audrvDeviceSinkAdd(&drv, AUDREN_DEFAULT_DEVICE_NAME, 2, sink_ch);
    rc = audrvUpdate(&drv);
    audrenStartAudioRenderer();
    const int rates[2] = { 48000, 22050 }, freqs[2] = { 440, 880 };
    const int parts = 5;
    size_t sizes[2]; s16 *pcm[2]; int mp[2];
    static AudioDriverWaveBuf wb[2][5];
    for (int v = 0; v < 2; v++) {
        int n = rates[v];
        sizes[v] = (n * 2 + 0xFFF) & ~0xFFF;
        pcm[v] = memalign(0x1000, sizes[v]);
        for (int i = 0; i < n; i++) pcm[v][i] = (s16)(12000 * sinf(2 * M_PI * freqs[v] * i / (float)n));
        armDCacheFlush(pcm[v], sizes[v]);
        mp[v] = audrvMemPoolAdd(&drv, pcm[v], sizes[v]);
        audrvMemPoolAttach(&drv, mp[v]);
        audrvVoiceInit(&drv, v, 1, PcmFormat_Int16, rates[v]);
        audrvVoiceSetDestinationMix(&drv, v, AUDREN_FINAL_MIX_ID);
        audrvVoiceSetMixFactor(&drv, v, v == 0 ? 1.0f : 0.0f, 0, 0);
        audrvVoiceSetMixFactor(&drv, v, v == 1 ? 1.0f : 0.0f, 0, 1);
        for (int p = 0; p < parts; p++) {
            wb[v][p] = (AudioDriverWaveBuf){ .data_raw = pcm[v], .size = sizes[v],
                .start_sample_offset = n * p / parts, .end_sample_offset = n * (p + 1) / parts };
        }
    }
    // queue up to 4 buffers per voice, refill as they complete
    int queued[2] = {0, 0};
    for (int v = 0; v < 2; v++) for (; queued[v] < 4; queued[v]++) audrvVoiceAddWaveBuf(&drv, v, &wb[v][queued[v]]);
    audrvVoiceStart(&drv, 0); audrvVoiceStart(&drv, 1);
    audrvUpdate(&drv);
    for (int frame = 0; frame < 600; frame++) {
        audrenWaitFrame();
        audrvUpdate(&drv);
        for (int v = 0; v < 2; v++)
            if (queued[v] < parts && wb[v][queued[v] - 4].state == AudioDriverWaveBufState_Done)
                { audrvVoiceAddWaveBuf(&drv, v, &wb[v][queued[v]]); queued[v]++; }
        if (!audrvVoiceIsPlaying(&drv, 0) && !audrvVoiceIsPlaying(&drv, 1)) break;
    }
    out("audren played %u+%u samples, done=%d\n", audrvVoiceGetPlayedSampleCount(&drv, 0), audrvVoiceGetPlayedSampleCount(&drv, 1),
        wb[0][parts - 1].state == AudioDriverWaveBufState_Done && wb[1][parts - 1].state == AudioDriverWaveBufState_Done);
    audrvClose(&drv);
    audrenExit();
    return 0;
}
