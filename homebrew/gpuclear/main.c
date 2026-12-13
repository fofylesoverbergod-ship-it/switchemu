// GPU test: deko3d clears the swapchain image with a color every frame (no shaders).
#include <switch.h>
#include <deko3d.h>
#include <stdio.h>
#include <string.h>

#define FB_W 1280
#define FB_H 720
#define NUM_FB 2
#define CMD_SIZE 0x10000

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

int main(int argc, char **argv) {
    char b[160];
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm);
    DkDevice dev = dkDeviceCreate(&dm);
    out("deko3d device created\n");

    DkImageLayoutMaker lm; dkImageLayoutMakerDefaults(&lm, dev);
    lm.flags = DkImageFlags_UsageRender | DkImageFlags_UsagePresent;
    lm.format = DkImageFormat_RGBA8_Unorm;
    lm.dimensions[0] = FB_W; lm.dimensions[1] = FB_H;
    DkImageLayout layout; dkImageLayoutInitialize(&layout, &lm);
    uint32_t fbSize = dkImageLayoutGetSize(&layout), fbAlign = dkImageLayoutGetAlignment(&layout);
    fbSize = (fbSize + fbAlign - 1) & ~(fbAlign - 1);

    DkMemBlockMaker mm; dkMemBlockMakerDefaults(&mm, dev, NUM_FB * fbSize);
    mm.flags = DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image;
    DkMemBlock fbMem = dkMemBlockCreate(&mm);
    DkImage fb[NUM_FB]; DkImage const* fbArray[NUM_FB];
    for (int i = 0; i < NUM_FB; i++) { dkImageInitialize(&fb[i], &layout, fbMem, i * fbSize); fbArray[i] = &fb[i]; }

    DkSwapchainMaker sm; dkSwapchainMakerDefaults(&sm, dev, nwindowGetDefault(), fbArray, NUM_FB);
    DkSwapchain sc = dkSwapchainCreate(&sm);
    out("swapchain created\n");

    DkMemBlockMaker cm; dkMemBlockMakerDefaults(&cm, dev, CMD_SIZE);
    cm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock cmdMem = dkMemBlockCreate(&cm);
    DkCmdBufMaker cbm; dkCmdBufMakerDefaults(&cbm, dev);
    DkCmdBuf cb = dkCmdBufCreate(&cbm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue q = dkQueueCreate(&qm);
    out("queue created\n");

    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    PadState pad; padInitializeDefault(&pad);
    for (int frame = 0; appletMainLoop(); frame++) {
        padUpdate(&pad);
        if (padGetButtonsDown(&pad) & HidNpadButton_Plus) break;
        int slot = dkQueueAcquireImage(q, sc);
        dkCmdBufClear(cb);
        dkCmdBufAddMemory(cb, cmdMem, 0, CMD_SIZE);
        DkImageView view; dkImageViewDefaults(&view, &fb[slot]);
        dkCmdBufBindRenderTarget(cb, &view, NULL);
        float t = (frame % 120) / 120.0f;
        dkCmdBufClearColorFloat(cb, 0, DkColorMask_RGBA, t, 0.25f, 1.0f - t, 1.0f);
        dkQueueSubmitCommands(q, dkCmdBufFinishList(cb));
        dkQueuePresentImage(q, sc, slot);
        if (frame % 30 == 0) { snprintf(b, sizeof b, "gpu frame %d slot %d red=%.2f\n", frame, slot, t); out(b); }
    }
    dkQueueWaitIdle(q);
    dkQueueDestroy(q); dkCmdBufDestroy(cb); dkMemBlockDestroy(cmdMem);
    dkSwapchainDestroy(sc); dkMemBlockDestroy(fbMem); dkDeviceDestroy(dev);
    out("deko3d shut down cleanly\n");
    return 0;
}
