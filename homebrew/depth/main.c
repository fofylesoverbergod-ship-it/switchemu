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

typedef struct { float pos[3]; float color[3]; } Vertex;
// three overlapping quads-as-triangles: red at z=0.5, blue nearer (z=0.2), green farther (z=0.8) drawn last
static const Vertex verts[9] = {
    { { -0.9f,  0.9f, 0.5f }, { 1, 0, 0 } }, { { -0.9f, -0.9f, 0.5f }, { 1, 0, 0 } }, { {  0.5f,  0.0f, 0.5f }, { 1, 0, 0 } },
    { {  0.9f,  0.9f, 0.2f }, { 0, 0, 1 } }, { { -0.5f,  0.0f, 0.2f }, { 0, 0, 1 } }, { {  0.9f, -0.9f, 0.2f }, { 0, 0, 1 } },
    { {  0.0f,  0.9f, 0.8f }, { 0, 1, 0 } }, { { -0.6f, -0.9f, 0.8f }, { 0, 1, 0 } }, { {  0.6f, -0.9f, 0.8f }, { 0, 1, 0 } },
};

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
    DkImageLayoutMaker zm; dkImageLayoutMakerDefaults(&zm, dev);
    zm.flags = DkImageFlags_UsageRender; zm.format = DkImageFormat_Z24S8;
    zm.dimensions[0] = FB_W; zm.dimensions[1] = FB_H;
    DkImageLayout zl; dkImageLayoutInitialize(&zl, &zm);
    DkMemBlockMaker zmm; dkMemBlockMakerDefaults(&zmm, dev, (dkImageLayoutGetSize(&zl) + 0xFFFF) & ~0xFFFF);
    zmm.flags = DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image;
    DkMemBlock zMem = dkMemBlockCreate(&zmm);
    DkImage zimg; dkImageInitialize(&zimg, &zl, zMem, 0);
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

    DkMemBlockMaker cm; dkMemBlockMakerDefaults(&cm, dev, CMD_SIZE);
    cm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock cmdMem = dkMemBlockCreate(&cm);
    DkCmdBufMaker cbm; dkCmdBufMakerDefaults(&cbm, dev);
    DkCmdBuf cb = dkCmdBufCreate(&cbm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue q = dkQueueCreate(&qm);

    static const DkVtxAttribState attribs[] = {
        { 0, 0, offsetof(Vertex, pos), DkVtxAttribSize_3x32, DkVtxAttribType_Float, 0 },
        { 0, 0, offsetof(Vertex, color), DkVtxAttribSize_3x32, DkVtxAttribType_Float, 0 },
    };
    static const DkVtxBufferState buffers[] = { { sizeof(Vertex), 0 } };

    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    PadState pad; padInitializeDefault(&pad);
    for (int frame = 0; appletMainLoop(); frame++) {
        padUpdate(&pad);
        if (padGetButtonsDown(&pad) & HidNpadButton_Plus) break;
        int slot = dkQueueAcquireImage(q, sc);
        dkCmdBufClear(cb);
        dkCmdBufAddMemory(cb, cmdMem, 0, CMD_SIZE);
        DkImageView view; dkImageViewDefaults(&view, &fb[slot]);
        DkImageView zview; dkImageViewDefaults(&zview, &zimg);
        dkCmdBufBindRenderTarget(cb, &view, &zview);
        DkViewport vp = { 0, 0, FB_W, FB_H, 0.0f, 1.0f };
        DkScissor sci = { 0, 0, FB_W, FB_H };
        dkCmdBufSetViewports(cb, 0, &vp, 1);
        dkCmdBufSetScissors(cb, 0, &sci, 1);
        dkCmdBufClearColorFloat(cb, 0, DkColorMask_RGBA, 0.1f, 0.1f, 0.1f, 1.0f);
        dkCmdBufClearDepthStencil(cb, true, 1.0f, 0xFF, 0);
        DkShader const* shaders[] = { &vsh, &fsh };
        dkCmdBufBindShaders(cb, DkStageFlag_GraphicsMask, shaders, 2);
        DkRasterizerState rs; dkRasterizerStateDefaults(&rs); rs.cullMode = DkFace_None;
        DkColorState cs; dkColorStateDefaults(&cs);
        DkColorWriteState cws; dkColorWriteStateDefaults(&cws);
        DkDepthStencilState ds; dkDepthStencilStateDefaults(&ds);
        ds.depthTestEnable = true; ds.depthWriteEnable = true; ds.depthCompareOp = DkCompareOp_Less;
        dkCmdBufBindDepthStencilState(cb, &ds);
        dkCmdBufBindRasterizerState(cb, &rs);
        dkCmdBufBindColorState(cb, &cs);
        dkCmdBufBindColorWriteState(cb, &cws);
        dkCmdBufBindVtxBuffer(cb, 0, dkMemBlockGetGpuAddr(vbo), sizeof verts);
        dkCmdBufBindVtxAttribState(cb, attribs, 2);
        dkCmdBufBindVtxBufferState(cb, buffers, 1);
        dkCmdBufDraw(cb, DkPrimitive_Triangles, 9, 1, 0, 0);
        dkQueueSubmitCommands(q, dkCmdBufFinishList(cb));
        dkQueuePresentImage(q, sc, slot);
        if (frame % 30 == 0) { char b[64]; snprintf(b, sizeof b, "tri frame %d\n", frame); out(b); }
    }
    dkQueueWaitIdle(q);
    dkQueueDestroy(q); dkCmdBufDestroy(cb); dkMemBlockDestroy(cmdMem); dkMemBlockDestroy(vbo); dkMemBlockDestroy(codeMem);
    dkSwapchainDestroy(sc); dkMemBlockDestroy(fbMem); dkDeviceDestroy(dev);
    out("depth test done\n");
    return 0;
}
