// GPU test: indexed, perspective-projected rotating cube (uniform buffer, depth) + alpha-blended overlay quad.
#include <switch.h>
#include <deko3d.h>
#include <math.h>
#include <stdio.h>
#include <string.h>

extern const uint8_t vsh_dksh[], fsh_dksh[];
extern const uint32_t vsh_dksh_size, fsh_dksh_size;

#define FB_W 1280
#define FB_H 720
#define NUM_FB 2
#define CMD_SIZE 0x10000

typedef struct { float pos[3]; float color[4]; } Vertex;
static const Vertex verts[12] = {
    // cube corners, colored by position
    {{-1,-1,-1},{0,0,0,1}}, {{ 1,-1,-1},{1,0,0,1}}, {{ 1, 1,-1},{1,1,0,1}}, {{-1, 1,-1},{0,1,0,1}},
    {{-1,-1, 1},{0,0,1,1}}, {{ 1,-1, 1},{1,0,1,1}}, {{ 1, 1, 1},{1,1,1,1}}, {{-1, 1, 1},{0,1,1,1}},
    // overlay quad (clip space via identity matrix), half-transparent white, top-left corner
    {{-1, 1,0},{1,1,1,0.5f}}, {{-1,0.5f,0},{1,1,1,0.5f}}, {{-0.5f,1,0},{1,1,1,0.5f}}, {{-0.5f,0.5f,0},{1,1,1,0.5f}},
};
static const uint16_t indices[36] = {
    0,1,2, 0,2,3,  4,6,5, 4,7,6,  0,4,5, 0,5,1,  3,2,6, 3,6,7,  0,3,7, 0,7,4,  1,5,6, 1,6,2,
};

typedef struct { float m[16]; } Mat4; // column-major
static Mat4 mul(Mat4 a, Mat4 b) {
    Mat4 r; for (int c = 0; c < 4; c++) for (int rr = 0; rr < 4; rr++) {
        float s = 0; for (int k = 0; k < 4; k++) s += a.m[k * 4 + rr] * b.m[c * 4 + k]; r.m[c * 4 + rr] = s; }
    return r;
}
static Mat4 ident(void) { Mat4 r = {{0}}; r.m[0] = r.m[5] = r.m[10] = r.m[15] = 1; return r; }
static Mat4 persp(float fovy, float aspect, float n, float f) {
    Mat4 r = {{0}}; float t = 1.0f / tanf(fovy / 2);
    r.m[0] = t / aspect; r.m[5] = t; r.m[10] = f / (n - f); r.m[11] = -1; r.m[14] = n * f / (n - f); return r; // depth 0..1
}
static Mat4 rot(float a, float x, float y, float z) {
    Mat4 r = ident(); float c = cosf(a), s = sinf(a), C = 1 - c;
    r.m[0] = x*x*C + c;   r.m[4] = x*y*C - z*s; r.m[8]  = x*z*C + y*s;
    r.m[1] = y*x*C + z*s; r.m[5] = y*y*C + c;   r.m[9]  = y*z*C - x*s;
    r.m[2] = z*x*C - y*s; r.m[6] = z*y*C + x*s; r.m[10] = z*z*C + c;
    return r;
}
static Mat4 trans(float x, float y, float z) { Mat4 r = ident(); r.m[12] = x; r.m[13] = y; r.m[14] = z; return r; }

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

int main(int argc, char **argv) {
    DkDeviceMaker dm; dkDeviceMakerDefaults(&dm);
    DkDevice dev = dkDeviceCreate(&dm);
    DkImageLayoutMaker lm; dkImageLayoutMakerDefaults(&lm, dev);
    lm.flags = DkImageFlags_UsageRender | DkImageFlags_UsagePresent;
    lm.format = DkImageFormat_RGBA8_Unorm; lm.dimensions[0] = FB_W; lm.dimensions[1] = FB_H;
    DkImageLayout layout; dkImageLayoutInitialize(&layout, &lm);
    uint32_t fbSize = dkImageLayoutGetSize(&layout), fbAlign = dkImageLayoutGetAlignment(&layout);
    fbSize = (fbSize + fbAlign - 1) & ~(fbAlign - 1);
    DkMemBlockMaker mm; dkMemBlockMakerDefaults(&mm, dev, NUM_FB * fbSize);
    mm.flags = DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image;
    DkMemBlock fbMem = dkMemBlockCreate(&mm);
    DkImage fb[NUM_FB]; DkImage const* fbArray[NUM_FB];
    for (int i = 0; i < NUM_FB; i++) { dkImageInitialize(&fb[i], &layout, fbMem, i * fbSize); fbArray[i] = &fb[i]; }
    DkImageLayoutMaker zm; dkImageLayoutMakerDefaults(&zm, dev);
    zm.flags = DkImageFlags_UsageRender; zm.format = DkImageFormat_Z24S8; zm.dimensions[0] = FB_W; zm.dimensions[1] = FB_H;
    DkImageLayout zl; dkImageLayoutInitialize(&zl, &zm);
    DkMemBlockMaker zmm; dkMemBlockMakerDefaults(&zmm, dev, (dkImageLayoutGetSize(&zl) + 0xFFFF) & ~0xFFFF);
    zmm.flags = DkMemBlockFlags_GpuCached | DkMemBlockFlags_Image;
    DkMemBlock zMem = dkMemBlockCreate(&zmm);
    DkImage zimg; dkImageInitialize(&zimg, &zl, zMem, 0);
    DkSwapchainMaker sm; dkSwapchainMakerDefaults(&sm, dev, nwindowGetDefault(), fbArray, NUM_FB);
    DkSwapchain sc = dkSwapchainCreate(&sm);

    DkMemBlockMaker codeM; dkMemBlockMakerDefaults(&codeM, dev, 0x10000);
    codeM.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached | DkMemBlockFlags_Code;
    DkMemBlock codeMem = dkMemBlockCreate(&codeM);
    uint8_t *code = dkMemBlockGetCpuAddr(codeMem);
    memcpy(code, vsh_dksh, vsh_dksh_size);
    uint32_t fshOff = (vsh_dksh_size + DK_SHADER_CODE_ALIGNMENT - 1) & ~(DK_SHADER_CODE_ALIGNMENT - 1);
    memcpy(code + fshOff, fsh_dksh, fsh_dksh_size);
    DkShader vsh, fsh; DkShaderMaker shm;
    dkShaderMakerDefaults(&shm, codeMem, 0); dkShaderInitialize(&vsh, &shm);
    dkShaderMakerDefaults(&shm, codeMem, fshOff); dkShaderInitialize(&fsh, &shm);

    DkMemBlockMaker vm; dkMemBlockMakerDefaults(&vm, dev, 0x1000);
    vm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock data = dkMemBlockCreate(&vm);
    uint8_t *dp = dkMemBlockGetCpuAddr(data);
    memcpy(dp, verts, sizeof verts);
    memcpy(dp + 0x400, indices, sizeof indices);
    DkGpuAddr gp = dkMemBlockGetGpuAddr(data);
    DkGpuAddr ubo = gp + 0x800; // two 256-byte aligned uniform blocks

    DkMemBlockMaker cm; dkMemBlockMakerDefaults(&cm, dev, CMD_SIZE);
    cm.flags = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    DkMemBlock cmdMem = dkMemBlockCreate(&cm);
    DkCmdBufMaker cbm; dkCmdBufMakerDefaults(&cbm, dev);
    DkCmdBuf cb = dkCmdBufCreate(&cbm);
    DkQueueMaker qm; dkQueueMakerDefaults(&qm, dev); qm.flags = DkQueueFlags_Graphics;
    DkQueue q = dkQueueCreate(&qm);

    static const DkVtxAttribState attribs[] = {
        { 0, 0, offsetof(Vertex, pos), DkVtxAttribSize_3x32, DkVtxAttribType_Float, 0 },
        { 0, 0, offsetof(Vertex, color), DkVtxAttribSize_4x32, DkVtxAttribType_Float, 0 },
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
        DkRasterizerState rs; dkRasterizerStateDefaults(&rs); rs.cullMode = DkFace_Back;
        DkColorWriteState cws; dkColorWriteStateDefaults(&cws);
        DkDepthStencilState ds; dkDepthStencilStateDefaults(&ds);
        ds.depthTestEnable = true; ds.depthWriteEnable = true; ds.depthCompareOp = DkCompareOp_Less;
        dkCmdBufBindRasterizerState(cb, &rs);
        dkCmdBufBindColorWriteState(cb, &cws);
        dkCmdBufBindDepthStencilState(cb, &ds);
        DkColorState cs; dkColorStateDefaults(&cs);
        dkCmdBufBindColorState(cb, &cs);
        dkCmdBufBindVtxBuffer(cb, 0, gp, sizeof verts);
        dkCmdBufBindVtxAttribState(cb, attribs, 2);
        dkCmdBufBindVtxBufferState(cb, buffers, 1);

        // cube
        Mat4 mvp = mul(persp(1.0f, (float)FB_W / FB_H, 0.5f, 20.0f), mul(trans(0, 0, -5), mul(rot(frame * 0.02f + 0.5f, 0, 1, 0), rot(0.4f, 1, 0, 0))));
        dkCmdBufBindUniformBuffer(cb, DkStage_Vertex, 0, ubo, 0x100);
        dkCmdBufPushConstants(cb, ubo, 0x100, 0, sizeof mvp, &mvp);
        dkCmdBufBindIdxBuffer(cb, DkIdxFormat_Uint16, gp + 0x400);
        dkCmdBufDrawIndexed(cb, DkPrimitive_Triangles, 36, 1, 0, 0, 0);

        // blended overlay
        Mat4 id = ident();
        dkCmdBufBindUniformBuffer(cb, DkStage_Vertex, 0, ubo + 0x100, 0x100);
        dkCmdBufPushConstants(cb, ubo + 0x100, 0x100, 0, sizeof id, &id);
        ds.depthTestEnable = false; ds.depthWriteEnable = false;
        dkCmdBufBindDepthStencilState(cb, &ds);
        rs.cullMode = DkFace_None; dkCmdBufBindRasterizerState(cb, &rs);
        cs.blendEnableMask = 1; dkCmdBufBindColorState(cb, &cs);
        DkBlendState bs; dkBlendStateDefaults(&bs);
        bs.colorSrcFactor = DkBlendFactor_SrcAlpha; bs.colorDstFactor = DkBlendFactor_InvSrcAlpha;
        dkCmdBufBindBlendStates(cb, 0, &bs, 1);
        dkCmdBufDraw(cb, DkPrimitive_TriangleStrip, 4, 1, 8, 0);

        dkQueueSubmitCommands(q, dkCmdBufFinishList(cb));
        dkQueuePresentImage(q, sc, slot);
        if (frame % 30 == 0) { char b[64]; snprintf(b, sizeof b, "cube frame %d\n", frame); out(b); }
    }
    dkQueueWaitIdle(q);
    dkQueueDestroy(q); dkCmdBufDestroy(cb); dkMemBlockDestroy(cmdMem); dkMemBlockDestroy(data); dkMemBlockDestroy(codeMem);
    dkSwapchainDestroy(sc); dkMemBlockDestroy(zMem); dkMemBlockDestroy(fbMem); dkDeviceDestroy(dev);
    out("cube test done\n");
    return 0;
}
