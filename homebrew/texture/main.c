// GPU test: deko3d draws one RGB triangle with a vertex + fragment shader over a cleared background.
#include <switch.h>
#include <deko3d.h>
#include <stdio.h>
#include <string.h>

extern const uint8_t vsh_dksh[], fsh_dksh[];
extern const uint32_t vsh_dksh_size, fsh_dksh_size;

#define FB_W 1280
#define FB_H 720
#define NUM_FB 2
#define CMD_SIZE 0x10000
#define CODE_SIZE 0x10000

typedef struct { float pos[2]; float uv[2]; } Vertex;
// a quad (triangle strip) covering the middle of the screen
static const Vertex verts[4] = {
    { { -0.5f,  0.5f }, { 0, 0 } }, { { -0.5f, -0.5f }, { 0, 1 } },
    { {  0.5f,  0.5f }, { 1, 0 } }, { {  0.5f, -0.5f }, { 1, 1 } },
};
#ifndef TEX_BC
#define TEX_BC 0
#endif
#define TEX_W 64
#define TEX_H 64

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

int main(int argc, char **argv) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm);
    DkDevice dev = dkDeviceCreate(&dm);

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

    // shader code memory
    DkMemBlockMaker codeM; dkMemBlockMakerDefaults(&codeM, dev, CODE_SIZE);
    codeM.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached | DkMemBlockFlags_Code;
    DkMemBlock codeMem = dkMemBlockCreate(&codeM);
    uint8_t *code = dkMemBlockGetCpuAddr(codeMem);
    memcpy(code, vsh_dksh, vsh_dksh_size);
    uint32_t fshOff = (vsh_dksh_size + DK_SHADER_CODE_ALIGNMENT - 1) & ~(DK_SHADER_CODE_ALIGNMENT - 1);
    memcpy(code + fshOff, fsh_dksh, fsh_dksh_size);
    DkShader vsh, fsh;
    DkShaderMaker shm;
    dkShaderMakerDefaults(&shm, codeMem, 0); dkShaderInitialize(&vsh, &shm);
    dkShaderMakerDefaults(&shm, codeMem, fshOff); dkShaderInitialize(&fsh, &shm);
    out("shaders loaded\n");

    // vertex buffer
    DkMemBlockMaker vm; dkMemBlockMakerDefaults(&vm, dev, 0x1000);
    vm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock vbo = dkMemBlockCreate(&vm);
    memcpy(dkMemBlockGetCpuAddr(vbo), verts, sizeof verts);

    // texture: 4 quadrants (red, green / blue, white), uploaded with a GPU copy
    DkImageLayoutMaker tm; dkImageLayoutMakerDefaults(&tm, dev);
#if TEX_BC == 1
    tm.format = DkImageFormat_RGBA_BC1;
#elif TEX_BC == 7
    tm.format = DkImageFormat_RGBA_BC7_Unorm;
#else
    tm.format = DkImageFormat_RGBA8_Unorm;
#endif
    tm.dimensions[0] = TEX_W; tm.dimensions[1] = TEX_H;
    DkImageLayout tl; dkImageLayoutInitialize(&tl, &tm);
    DkMemBlockMaker tmm; dkMemBlockMakerDefaults(&tmm, dev, (dkImageLayoutGetSize(&tl) + 0xFFFF) & ~0xFFFF);
    tmm.flags = DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image;
    DkMemBlock texMem = dkMemBlockCreate(&tmm);
    DkImage texImg; dkImageInitialize(&texImg, &tl, texMem, 0);
    DkMemBlockMaker sm2; dkMemBlockMakerDefaults(&sm2, dev, 0x10000);
    sm2.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock staging = dkMemBlockCreate(&sm2);
    uint32_t *px = dkMemBlockGetCpuAddr(staging);
#if TEX_BC
    // same quadrants, as 4x4 blocks: each block is one solid colour
    for (int by = 0; by < TEX_H / 4; by++) for (int bx = 0; bx < TEX_W / 4; bx++) {
        int q = (by < TEX_H / 8 ? 0 : 2) + (bx < TEX_W / 8 ? 0 : 1); // 0 red, 1 green, 2 blue, 3 white
#if TEX_BC == 1
        static const uint16_t c565[4] = { 0xF800, 0x07E0, 0x001F, 0xFFFF };
        uint32_t *blk = px + (by * (TEX_W / 4) + bx) * 2;
        blk[0] = c565[q] | (uint32_t)c565[q] << 16; // c0 == c1, all indices 0
        blk[1] = 0;
#else
        // BC7 mode 5: rotation 0, RGB 7-bit endpoints, alpha 8-bit, all indices 0
        static const uint8_t rgb[4][3] = { {127,0,0}, {0,127,0}, {0,0,127}, {127,127,127} };
        uint8_t *blk = (uint8_t*)px + (by * (TEX_W / 4) + bx) * 16;
        memset(blk, 0, 16);
        int pos = 0;
        #define PUT(n, v) do { for (int i_ = 0; i_ < (n); i_++, pos++) if (((v) >> i_) & 1) blk[pos / 8] |= 1 << (pos % 8); } while (0)
        PUT(6, 1 << 5); PUT(2, 0);
        for (int c = 0; c < 3; c++) { PUT(7, rgb[q][c]); PUT(7, rgb[q][c]); }
        PUT(8, 255); PUT(8, 255);
        #undef PUT
#endif
    }
#else
    for (int y = 0; y < TEX_H; y++) for (int x = 0; x < TEX_W; x++)
        px[y * TEX_W + x] = y < TEX_H / 2 ? (x < TEX_W / 2 ? 0xFF0000FF : 0xFF00FF00) : (x < TEX_W / 2 ? 0xFFFF0000 : 0xFFFFFFFF);
#endif
    // descriptors
    DkMemBlockMaker dmm; dkMemBlockMakerDefaults(&dmm, dev, 0x1000);
    dmm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock descMem = dkMemBlockCreate(&dmm);
    DkImageDescriptor *imgDesc = dkMemBlockGetCpuAddr(descMem);
    DkSamplerDescriptor *smpDesc = (DkSamplerDescriptor*)((uint8_t*)imgDesc + 0x100);
    DkImageView tview; dkImageViewDefaults(&tview, &texImg);
    dkImageDescriptorInitialize(&imgDesc[0], &tview, false, false);
    DkSampler smp; dkSamplerDefaults(&smp);
    smp.minFilter = DkFilter_Nearest; smp.magFilter = DkFilter_Nearest;
    dkSamplerDescriptorInitialize(&smpDesc[0], &smp);
    DkMemBlockMaker cm; dkMemBlockMakerDefaults(&cm, dev, CMD_SIZE);
    cm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock cmdMem = dkMemBlockCreate(&cm);
    DkCmdBufMaker cbm; dkCmdBufMakerDefaults(&cbm, dev);
    DkCmdBuf cb = dkCmdBufCreate(&cbm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue q = dkQueueCreate(&qm);

    static const DkVtxAttribState attribs[] = {
        { 0, 0, offsetof(Vertex, pos), DkVtxAttribSize_2x32, DkVtxAttribType_Float, 0 },
        { 0, 0, offsetof(Vertex, uv), DkVtxAttribSize_2x32, DkVtxAttribType_Float, 0 },
    };
    static const DkVtxBufferState buffers[] = { { sizeof(Vertex), 0 } };

    {
        dkCmdBufClear(cb);
        dkCmdBufAddMemory(cb, cmdMem, 0, CMD_SIZE);
        DkCopyBuf src = { dkMemBlockGetGpuAddr(staging), 0, 0 };
        DkImageRect rect = { 0, 0, 0, TEX_W, TEX_H, 1 };
        dkCmdBufCopyBufferToImage(cb, &src, &tview, &rect, 0);
        dkQueueSubmitCommands(q, dkCmdBufFinishList(cb));
        dkQueueWaitIdle(q);
        out("texture uploaded\n");
    }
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
        DkViewport vp = { 0, 0, FB_W, FB_H, 0.0f, 1.0f };
        DkScissor sci = { 0, 0, FB_W, FB_H };
        dkCmdBufSetViewports(cb, 0, &vp, 1);
        dkCmdBufSetScissors(cb, 0, &sci, 1);
        dkCmdBufClearColorFloat(cb, 0, DkColorMask_RGBA, 0.1f, 0.1f, 0.1f, 1.0f);
        DkShader const* shaders[] = { &vsh, &fsh };
        dkCmdBufBindShaders(cb, DkStageFlag_GraphicsMask, shaders, 2);
        DkRasterizerState rs; dkRasterizerStateDefaults(&rs); rs.cullMode = DkFace_None;
        DkColorState cs; dkColorStateDefaults(&cs);
        DkColorWriteState cws; dkColorWriteStateDefaults(&cws);
        dkCmdBufBindRasterizerState(cb, &rs);
        dkCmdBufBindColorState(cb, &cs);
        dkCmdBufBindColorWriteState(cb, &cws);
        dkCmdBufBindImageDescriptorSet(cb, dkMemBlockGetGpuAddr(descMem), 1);
        dkCmdBufBindSamplerDescriptorSet(cb, dkMemBlockGetGpuAddr(descMem) + 0x100, 1);
        dkCmdBufBindTexture(cb, DkStage_Fragment, 0, dkMakeTextureHandle(0, 0));
        dkCmdBufBindVtxBuffer(cb, 0, dkMemBlockGetGpuAddr(vbo), sizeof verts);
        dkCmdBufBindVtxAttribState(cb, attribs, 2);
        dkCmdBufBindVtxBufferState(cb, buffers, 1);
        dkCmdBufDraw(cb, DkPrimitive_TriangleStrip, 4, 1, 0, 0);
        dkQueueSubmitCommands(q, dkCmdBufFinishList(cb));
        dkQueuePresentImage(q, sc, slot);
        if (frame % 30 == 0) { char b[64]; snprintf(b, sizeof b, "tri frame %d\n", frame); out(b); }
    }
    dkQueueWaitIdle(q);
    dkQueueDestroy(q); dkCmdBufDestroy(cb); dkMemBlockDestroy(cmdMem); dkMemBlockDestroy(vbo); dkMemBlockDestroy(staging); dkMemBlockDestroy(descMem); dkMemBlockDestroy(texMem); dkMemBlockDestroy(codeMem);
    dkSwapchainDestroy(sc); dkMemBlockDestroy(fbMem); dkDeviceDestroy(dev);
    out("texture test done\n");
    return 0;
}
