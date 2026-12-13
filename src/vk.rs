//! Minimal Vulkan renderer (own FFI, no dependencies). Loaded at runtime from the system's
//! Vulkan loader (Linux / Android). Draws go into host images for the bound render target and
//! depth buffer; `flush` copies the results back into guest memory.
#![allow(non_snake_case, non_camel_case_types, dead_code, clippy::missing_transmute_annotations)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

type H = u64; // non-dispatchable handle
type D = usize; // dispatchable handle
type R = i32; // VkResult
type PFN = Option<unsafe extern "system" fn()>;

macro_rules! vkstruct {
    ($name:ident { $($f:ident : $t:ty),* $(,)? }) => {
        #[repr(C)] #[derive(Clone, Copy)] pub struct $name { $(pub $f: $t),* }
        impl Default for $name { fn default() -> Self { unsafe { std::mem::zeroed() } } }
    };
}

vkstruct!(ApplicationInfo { sType: u32, pNext: *const c_void, pApplicationName: *const u8, applicationVersion: u32, pEngineName: *const u8, engineVersion: u32, apiVersion: u32 });
vkstruct!(InstanceCreateInfo { sType: u32, pNext: *const c_void, flags: u32, pApplicationInfo: *const ApplicationInfo, enabledLayerCount: u32, ppEnabledLayerNames: *const *const u8, enabledExtensionCount: u32, ppEnabledExtensionNames: *const *const u8 });
vkstruct!(DeviceQueueCreateInfo { sType: u32, pNext: *const c_void, flags: u32, queueFamilyIndex: u32, queueCount: u32, pQueuePriorities: *const f32 });
vkstruct!(DeviceCreateInfo { sType: u32, pNext: *const c_void, flags: u32, queueCreateInfoCount: u32, pQueueCreateInfos: *const DeviceQueueCreateInfo, enabledLayerCount: u32, ppEnabledLayerNames: *const *const u8, enabledExtensionCount: u32, ppEnabledExtensionNames: *const *const u8, pEnabledFeatures: *const c_void });
vkstruct!(QueueFamilyProperties { queueFlags: u32, queueCount: u32, timestampValidBits: u32, gw: u32, gh: u32, gd: u32 });
vkstruct!(MemoryType { propertyFlags: u32, heapIndex: u32 });
vkstruct!(MemoryHeap { size: u64, flags: u32, _pad: u32 });
vkstruct!(MemoryProperties { memoryTypeCount: u32, memoryTypes: [MemoryType; 32], memoryHeapCount: u32, _pad: u32, memoryHeaps: [MemoryHeap; 16] });
vkstruct!(MemoryRequirements { size: u64, alignment: u64, memoryTypeBits: u32, _pad: u32 });
vkstruct!(MemoryAllocateInfo { sType: u32, pNext: *const c_void, allocationSize: u64, memoryTypeIndex: u32 });
vkstruct!(BufferCreateInfo { sType: u32, pNext: *const c_void, flags: u32, size: u64, usage: u32, sharingMode: u32, queueFamilyIndexCount: u32, pQueueFamilyIndices: *const u32 });
vkstruct!(Extent3D { width: u32, height: u32, depth: u32 });
vkstruct!(ImageCreateInfo { sType: u32, pNext: *const c_void, flags: u32, imageType: u32, format: u32, extent: Extent3D, mipLevels: u32, arrayLayers: u32, samples: u32, tiling: u32, usage: u32, sharingMode: u32, queueFamilyIndexCount: u32, pQueueFamilyIndices: *const u32, initialLayout: u32 });
vkstruct!(SubresourceRange { aspectMask: u32, baseMipLevel: u32, levelCount: u32, baseArrayLayer: u32, layerCount: u32 });
vkstruct!(ImageViewCreateInfo { sType: u32, pNext: *const c_void, flags: u32, image: H, viewType: u32, format: u32, components: [u32; 4], subresourceRange: SubresourceRange });
vkstruct!(ShaderModuleCreateInfo { sType: u32, pNext: *const c_void, flags: u32, codeSize: usize, pCode: *const u32 });
vkstruct!(PipelineShaderStageCreateInfo { sType: u32, pNext: *const c_void, flags: u32, stage: u32, module: H, pName: *const u8, pSpecializationInfo: *const c_void });
vkstruct!(VertexInputBindingDescription { binding: u32, stride: u32, inputRate: u32 });
vkstruct!(VertexInputAttributeDescription { location: u32, binding: u32, format: u32, offset: u32 });
vkstruct!(PipelineVertexInputStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, vertexBindingDescriptionCount: u32, pVertexBindingDescriptions: *const VertexInputBindingDescription, vertexAttributeDescriptionCount: u32, pVertexAttributeDescriptions: *const VertexInputAttributeDescription });
vkstruct!(PipelineInputAssemblyStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, topology: u32, primitiveRestartEnable: u32 });
vkstruct!(PipelineViewportStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, viewportCount: u32, pViewports: *const c_void, scissorCount: u32, pScissors: *const c_void });
vkstruct!(PipelineRasterizationStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, depthClampEnable: u32, rasterizerDiscardEnable: u32, polygonMode: u32, cullMode: u32, frontFace: u32, depthBiasEnable: u32, depthBiasConstantFactor: f32, depthBiasClamp: f32, depthBiasSlopeFactor: f32, lineWidth: f32 });
vkstruct!(PipelineMultisampleStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, rasterizationSamples: u32, sampleShadingEnable: u32, minSampleShading: f32, pSampleMask: *const u32, alphaToCoverageEnable: u32, alphaToOneEnable: u32 });
vkstruct!(StencilOpState { failOp: u32, passOp: u32, depthFailOp: u32, compareOp: u32, compareMask: u32, writeMask: u32, reference: u32 });
vkstruct!(PipelineDepthStencilStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, depthTestEnable: u32, depthWriteEnable: u32, depthCompareOp: u32, depthBoundsTestEnable: u32, stencilTestEnable: u32, front: StencilOpState, back: StencilOpState, minDepthBounds: f32, maxDepthBounds: f32 });
vkstruct!(PipelineColorBlendAttachmentState { blendEnable: u32, srcColorBlendFactor: u32, dstColorBlendFactor: u32, colorBlendOp: u32, srcAlphaBlendFactor: u32, dstAlphaBlendFactor: u32, alphaBlendOp: u32, colorWriteMask: u32 });
vkstruct!(PipelineColorBlendStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, logicOpEnable: u32, logicOp: u32, attachmentCount: u32, pAttachments: *const PipelineColorBlendAttachmentState, blendConstants: [f32; 4] });
vkstruct!(PipelineDynamicStateCreateInfo { sType: u32, pNext: *const c_void, flags: u32, dynamicStateCount: u32, pDynamicStates: *const u32 });
vkstruct!(GraphicsPipelineCreateInfo { sType: u32, pNext: *const c_void, flags: u32, stageCount: u32, pStages: *const PipelineShaderStageCreateInfo, pVertexInputState: *const PipelineVertexInputStateCreateInfo, pInputAssemblyState: *const PipelineInputAssemblyStateCreateInfo, pTessellationState: *const c_void, pViewportState: *const PipelineViewportStateCreateInfo, pRasterizationState: *const PipelineRasterizationStateCreateInfo, pMultisampleState: *const PipelineMultisampleStateCreateInfo, pDepthStencilState: *const PipelineDepthStencilStateCreateInfo, pColorBlendState: *const PipelineColorBlendStateCreateInfo, pDynamicState: *const PipelineDynamicStateCreateInfo, layout: H, renderPass: H, subpass: u32, basePipelineHandle: H, basePipelineIndex: i32 });
vkstruct!(PipelineLayoutCreateInfo { sType: u32, pNext: *const c_void, flags: u32, setLayoutCount: u32, pSetLayouts: *const H, pushConstantRangeCount: u32, pPushConstantRanges: *const c_void });
vkstruct!(SamplerCreateInfo { sType: u32, pNext: *const c_void, flags: u32, magFilter: u32, minFilter: u32, mipmapMode: u32, addressModeU: u32, addressModeV: u32, addressModeW: u32, mipLodBias: f32, anisotropyEnable: u32, maxAnisotropy: f32, compareEnable: u32, compareOp: u32, minLod: f32, maxLod: f32, borderColor: u32, unnormalizedCoordinates: u32 });
vkstruct!(DescriptorSetLayoutBinding { binding: u32, descriptorType: u32, descriptorCount: u32, stageFlags: u32, pImmutableSamplers: *const H });
vkstruct!(DescriptorSetLayoutCreateInfo { sType: u32, pNext: *const c_void, flags: u32, bindingCount: u32, pBindings: *const DescriptorSetLayoutBinding });
vkstruct!(DescriptorPoolSize { ty: u32, descriptorCount: u32 });
vkstruct!(DescriptorPoolCreateInfo { sType: u32, pNext: *const c_void, flags: u32, maxSets: u32, poolSizeCount: u32, pPoolSizes: *const DescriptorPoolSize });
vkstruct!(DescriptorSetAllocateInfo { sType: u32, pNext: *const c_void, descriptorPool: H, descriptorSetCount: u32, pSetLayouts: *const H });
vkstruct!(DescriptorImageInfo { sampler: H, imageView: H, imageLayout: u32 });
vkstruct!(DescriptorBufferInfo { buffer: H, offset: u64, range: u64 });
vkstruct!(WriteDescriptorSet { sType: u32, pNext: *const c_void, dstSet: H, dstBinding: u32, dstArrayElement: u32, descriptorCount: u32, descriptorType: u32, pImageInfo: *const DescriptorImageInfo, pBufferInfo: *const DescriptorBufferInfo, pTexelBufferView: *const H });
vkstruct!(FramebufferCreateInfo { sType: u32, pNext: *const c_void, flags: u32, renderPass: H, attachmentCount: u32, pAttachments: *const H, width: u32, height: u32, layers: u32 });
vkstruct!(AttachmentDescription { flags: u32, format: u32, samples: u32, loadOp: u32, storeOp: u32, stencilLoadOp: u32, stencilStoreOp: u32, initialLayout: u32, finalLayout: u32 });
vkstruct!(AttachmentReference { attachment: u32, layout: u32 });
vkstruct!(SubpassDescription { flags: u32, pipelineBindPoint: u32, inputAttachmentCount: u32, pInputAttachments: *const AttachmentReference, colorAttachmentCount: u32, pColorAttachments: *const AttachmentReference, pResolveAttachments: *const AttachmentReference, pDepthStencilAttachment: *const AttachmentReference, preserveAttachmentCount: u32, pPreserveAttachments: *const u32 });
vkstruct!(RenderPassCreateInfo { sType: u32, pNext: *const c_void, flags: u32, attachmentCount: u32, pAttachments: *const AttachmentDescription, subpassCount: u32, pSubpasses: *const SubpassDescription, dependencyCount: u32, pDependencies: *const c_void });
vkstruct!(CommandPoolCreateInfo { sType: u32, pNext: *const c_void, flags: u32, queueFamilyIndex: u32 });
vkstruct!(CommandBufferAllocateInfo { sType: u32, pNext: *const c_void, commandPool: H, level: u32, commandBufferCount: u32 });
vkstruct!(CommandBufferBeginInfo { sType: u32, pNext: *const c_void, flags: u32, pInheritanceInfo: *const c_void });
vkstruct!(Rect2D { x: i32, y: i32, width: u32, height: u32 });
vkstruct!(RenderPassBeginInfo { sType: u32, pNext: *const c_void, renderPass: H, framebuffer: H, renderArea: Rect2D, clearValueCount: u32, pClearValues: *const c_void });
vkstruct!(Viewport { x: f32, y: f32, width: f32, height: f32, minDepth: f32, maxDepth: f32 });
vkstruct!(MemoryBarrier { sType: u32, pNext: *const c_void, srcAccessMask: u32, dstAccessMask: u32 });
vkstruct!(ImageMemoryBarrier { sType: u32, pNext: *const c_void, srcAccessMask: u32, dstAccessMask: u32, oldLayout: u32, newLayout: u32, srcQueueFamilyIndex: u32, dstQueueFamilyIndex: u32, image: H, subresourceRange: SubresourceRange });
vkstruct!(BufferImageCopy { bufferOffset: u64, bufferRowLength: u32, bufferImageHeight: u32, aspectMask: u32, mipLevel: u32, baseArrayLayer: u32, layerCount: u32, ox: i32, oy: i32, oz: i32, extent: Extent3D });
vkstruct!(SubmitInfo { sType: u32, pNext: *const c_void, waitSemaphoreCount: u32, pWaitSemaphores: *const H, pWaitDstStageMask: *const u32, commandBufferCount: u32, pCommandBuffers: *const D, signalSemaphoreCount: u32, pSignalSemaphores: *const H });

/// Loaded function pointers.
struct Fns {
    get_instance_proc: unsafe extern "system" fn(D, *const u8) -> PFN,
    f: HashMap<&'static str, usize>,
}

macro_rules! call {
    ($fns:expr, $name:literal, fn($($t:ty),*) $(-> $r:ty)?, $($arg:expr),*) => {{
        let p = *$fns.f.get($name).unwrap_or_else(|| panic!("vulkan: {} not loaded", $name));
        let fp: unsafe extern "system" fn($($t),*) $(-> $r)? = std::mem::transmute(p);
        fp($($arg),*)
    }};
}

const INSTANCE_FNS: &[&str] = &[
    "vkEnumeratePhysicalDevices", "vkGetPhysicalDeviceQueueFamilyProperties", "vkGetPhysicalDeviceMemoryProperties",
    "vkGetPhysicalDeviceProperties", "vkCreateDevice", "vkGetDeviceProcAddr",
];
const DEVICE_FNS: &[&str] = &[
    "vkGetDeviceQueue", "vkCreateCommandPool", "vkAllocateCommandBuffers", "vkResetCommandPool", "vkBeginCommandBuffer",
    "vkEndCommandBuffer", "vkQueueSubmit", "vkQueueWaitIdle", "vkCreateBuffer", "vkDestroyBuffer",
    "vkGetBufferMemoryRequirements", "vkAllocateMemory", "vkFreeMemory", "vkBindBufferMemory", "vkMapMemory",
    "vkCreateImage", "vkDestroyImage", "vkGetImageMemoryRequirements", "vkBindImageMemory", "vkCreateImageView",
    "vkDestroyImageView", "vkCreateSampler", "vkDestroySampler", "vkCreateShaderModule", "vkCreatePipelineLayout",
    "vkCreateDescriptorSetLayout", "vkCreateDescriptorPool", "vkResetDescriptorPool", "vkAllocateDescriptorSets",
    "vkUpdateDescriptorSets", "vkCreateRenderPass", "vkCreateFramebuffer", "vkDestroyFramebuffer",
    "vkCreateGraphicsPipelines", "vkCmdBeginRenderPass", "vkCmdEndRenderPass", "vkCmdBindPipeline",
    "vkCmdBindDescriptorSets", "vkCmdBindVertexBuffers", "vkCmdSetViewport", "vkCmdSetScissor", "vkCmdDraw",
    "vkCmdCopyBufferToImage", "vkCmdCopyImageToBuffer", "vkCmdPipelineBarrier",
];

#[cfg(unix)]
unsafe fn load_lib() -> Option<*mut c_void> {
    for name in [&b"libvulkan.so.1\0"[..], &b"libvulkan.so\0"[..]] {
        let h = unsafe { libc::dlopen(name.as_ptr() as *const _, libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !h.is_null() { return Some(h); }
    }
    None
}

#[cfg(unix)]
unsafe fn sym(lib: *mut c_void, name: &[u8]) -> usize {
    unsafe { libc::dlsym(lib, name.as_ptr() as *const _) as usize }
}

#[cfg(not(unix))]
unsafe fn load_lib() -> Option<*mut c_void> { None }
#[cfg(not(unix))]
unsafe fn sym(_lib: *mut c_void, _name: &[u8]) -> usize { 0 }

fn cstr(s: &str) -> Vec<u8> { let mut v = s.as_bytes().to_vec(); v.push(0); v }

pub const FMT_RGBA8: u32 = 37;
pub const FMT_D32: u32 = 126;
const FMT_RGBA32F: u32 = 109;
const LAYOUT_GENERAL: u32 = 1;

/// Fixed-function state a pipeline is built for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct State {
    pub topology: u32,
    pub cull: u32,
    pub front_ccw: bool,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_op: u32,
    pub blend: bool,
    pub blend_f: [u32; 6], // color op, src, dst, alpha op, src, dst (Vulkan enums)
    pub has_depth: bool,
}

pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub linear: bool,
    pub wrap: [u32; 2], // Vulkan address modes
}

pub struct DrawCall<'a> {
    pub vs: &'a [u32],
    pub vs_key: u64,
    pub fs: &'a [u32],
    pub fs_key: u64,
    pub vs_iface: &'a crate::spirv::Iface,
    pub fs_iface: &'a crate::spirv::Iface,
    pub state: State,
    /// One record of 32 vec4 per vertex, in draw order.
    pub vertices: &'a [f32],
    pub vertex_count: u32,
    /// (binding, contents) for storage buffers.
    pub buffers: Vec<(u32, Vec<u8>)>,
    /// (binding, texture) for combined image samplers.
    pub textures: Vec<(u32, Texture)>,
    pub viewport: Viewport,
    pub scissor: Rect2D,
}

struct Pipe { pipeline: H, layout: H, set_layout: H }

struct Session {
    key: (u64, u64, u32, u32),
    width: u32,
    height: u32,
    color: (H, H, H), // image, memory, view
    depth: (H, H, H),
    fb: H,
    cmd: D,
    garbage_buffers: Vec<(H, H)>,
    garbage_images: Vec<(H, H, H, H)>, // image, mem, view, sampler
}

pub struct Vk {
    fns: Fns,
    instance: D,
    phys: D,
    device: D,
    queue: D,
    qfi: u32,
    mem_props: MemoryProperties,
    pool: H,
    desc_pool: H,
    render_pass_d: H,
    render_pass_c: H,
    shaders: HashMap<u64, H>,
    pipes: HashMap<(u64, u64, State), Pipe>,
    session: Option<Session>,
    pub name: String,
    pub draws: u64,
}

fn check(r: R, what: &str) -> Result<(), String> {
    if r == 0 { Ok(()) } else { Err(format!("vulkan: {what} failed ({r})")) }
}

impl Vk {
    /// Initializes Vulkan, or returns why it is unavailable.
    pub fn new() -> Result<Vk, String> {
        unsafe {
            let lib = load_lib().ok_or("no Vulkan loader on this system")?;
            let gip = sym(lib, b"vkGetInstanceProcAddr\0");
            if gip == 0 { return Err("vkGetInstanceProcAddr missing".into()); }
            let mut fns = Fns { get_instance_proc: std::mem::transmute(gip), f: HashMap::new() };
            let create_instance = (fns.get_instance_proc)(0, c"vkCreateInstance".as_ptr() as *const u8).ok_or("vkCreateInstance missing")?;
            let app = ApplicationInfo { sType: 0, pApplicationName: c"switchemu".as_ptr() as *const u8, apiVersion: (1 << 22) | (1 << 12), ..Default::default() };
            let ici = InstanceCreateInfo { sType: 1, pApplicationInfo: &app, ..Default::default() };
            let mut instance: D = 0;
            let ci: unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut D) -> R = std::mem::transmute(create_instance);
            check(ci(&ici, null(), &mut instance), "vkCreateInstance")?;
            for &n in INSTANCE_FNS {
                let c = cstr(n);
                let p = (fns.get_instance_proc)(instance, c.as_ptr()).ok_or(format!("{n} missing"))?;
                fns.f.insert(n, p as usize);
            }
            let mut count = 0u32;
            call!(fns, "vkEnumeratePhysicalDevices", fn(D, *mut u32, *mut D) -> R, instance, &mut count, null_mut());
            if count == 0 { return Err("no Vulkan devices".into()); }
            let mut devs = vec![0 as D; count as usize];
            call!(fns, "vkEnumeratePhysicalDevices", fn(D, *mut u32, *mut D) -> R, instance, &mut count, devs.as_mut_ptr());
            let phys = devs[0];
            let mut props = vec![0u8; 4096];
            call!(fns, "vkGetPhysicalDeviceProperties", fn(D, *mut u8), phys, props.as_mut_ptr());
            let name_bytes = &props[20..276];
            let name = String::from_utf8_lossy(&name_bytes[..name_bytes.iter().position(|&b| b == 0).unwrap_or(0)]).into_owned();
            let mut qc = 0u32;
            call!(fns, "vkGetPhysicalDeviceQueueFamilyProperties", fn(D, *mut u32, *mut QueueFamilyProperties), phys, &mut qc, null_mut());
            let mut qprops = vec![QueueFamilyProperties::default(); qc as usize];
            call!(fns, "vkGetPhysicalDeviceQueueFamilyProperties", fn(D, *mut u32, *mut QueueFamilyProperties), phys, &mut qc, qprops.as_mut_ptr());
            let qfi = qprops.iter().position(|q| q.queueFlags & 1 != 0).ok_or("no graphics queue")? as u32;
            let mut mem_props = MemoryProperties::default();
            call!(fns, "vkGetPhysicalDeviceMemoryProperties", fn(D, *mut MemoryProperties), phys, &mut mem_props);
            let prio = 1.0f32;
            let qci = DeviceQueueCreateInfo { sType: 2, queueFamilyIndex: qfi, queueCount: 1, pQueuePriorities: &prio, ..Default::default() };
            let dci = DeviceCreateInfo { sType: 3, queueCreateInfoCount: 1, pQueueCreateInfos: &qci, ..Default::default() };
            let mut device: D = 0;
            check(call!(fns, "vkCreateDevice", fn(D, *const DeviceCreateInfo, *const c_void, *mut D) -> R, phys, &dci, null(), &mut device), "vkCreateDevice")?;
            let gdp = *fns.f.get("vkGetDeviceProcAddr").unwrap();
            let gdp: unsafe extern "system" fn(D, *const u8) -> PFN = std::mem::transmute(gdp);
            for &n in DEVICE_FNS {
                let c = cstr(n);
                let p = gdp(device, c.as_ptr()).ok_or(format!("{n} missing"))?;
                fns.f.insert(n, p as usize);
            }
            let mut queue: D = 0;
            call!(fns, "vkGetDeviceQueue", fn(D, u32, u32, *mut D), device, qfi, 0, &mut queue);
            let mut vk = Vk {
                fns, instance, phys, device, queue, qfi, mem_props, pool: 0, desc_pool: 0, render_pass_d: 0, render_pass_c: 0,
                shaders: HashMap::new(), pipes: HashMap::new(), session: None, name, draws: 0,
            };
            let cpci = CommandPoolCreateInfo { sType: 39, flags: 2, queueFamilyIndex: qfi, ..Default::default() };
            check(call!(vk.fns, "vkCreateCommandPool", fn(D, *const CommandPoolCreateInfo, *const c_void, *mut H) -> R, device, &cpci, null(), &mut vk.pool), "command pool")?;
            let sizes = [DescriptorPoolSize { ty: 7, descriptorCount: 8192 }, DescriptorPoolSize { ty: 1, descriptorCount: 4096 }];
            let dpci = DescriptorPoolCreateInfo { sType: 33, maxSets: 1024, poolSizeCount: 2, pPoolSizes: sizes.as_ptr(), ..Default::default() };
            check(call!(vk.fns, "vkCreateDescriptorPool", fn(D, *const DescriptorPoolCreateInfo, *const c_void, *mut H) -> R, device, &dpci, null(), &mut vk.desc_pool), "descriptor pool")?;
            vk.render_pass_d = vk.make_render_pass(true)?;
            vk.render_pass_c = vk.make_render_pass(false)?;
            Ok(vk)
        }
    }

    unsafe fn make_render_pass(&mut self, depth: bool) -> Result<H, String> {
        let att = [
            AttachmentDescription { format: FMT_RGBA8, samples: 1, loadOp: 0, storeOp: 0, stencilLoadOp: 2, stencilStoreOp: 1, initialLayout: LAYOUT_GENERAL, finalLayout: LAYOUT_GENERAL, ..Default::default() },
            AttachmentDescription { format: FMT_D32, samples: 1, loadOp: 0, storeOp: 0, stencilLoadOp: 2, stencilStoreOp: 1, initialLayout: LAYOUT_GENERAL, finalLayout: LAYOUT_GENERAL, ..Default::default() },
        ];
        let cref = AttachmentReference { attachment: 0, layout: LAYOUT_GENERAL };
        let dref = AttachmentReference { attachment: 1, layout: LAYOUT_GENERAL };
        let sub = SubpassDescription { pipelineBindPoint: 0, colorAttachmentCount: 1, pColorAttachments: &cref, pDepthStencilAttachment: if depth { &dref } else { null() }, ..Default::default() };
        let rpci = RenderPassCreateInfo { sType: 38, attachmentCount: if depth { 2 } else { 1 }, pAttachments: att.as_ptr(), subpassCount: 1, pSubpasses: &sub, ..Default::default() };
        let mut rp = 0;
        unsafe { check(call!(self.fns, "vkCreateRenderPass", fn(D, *const RenderPassCreateInfo, *const c_void, *mut H) -> R, self.device, &rpci, null(), &mut rp), "render pass")?; }
        Ok(rp)
    }

    fn mem_type(&self, bits: u32, want: u32) -> Option<u32> {
        (0..self.mem_props.memoryTypeCount).find(|&i| bits >> i & 1 == 1 && self.mem_props.memoryTypes[i as usize].propertyFlags & want == want)
    }

    unsafe fn buffer(&mut self, size: u64, usage: u32) -> Result<(H, H, *mut u8), String> {
        unsafe {
            let bci = BufferCreateInfo { sType: 12, size: size.max(16), usage, ..Default::default() };
            let mut b = 0;
            check(call!(self.fns, "vkCreateBuffer", fn(D, *const BufferCreateInfo, *const c_void, *mut H) -> R, self.device, &bci, null(), &mut b), "buffer")?;
            let mut req = MemoryRequirements::default();
            call!(self.fns, "vkGetBufferMemoryRequirements", fn(D, H, *mut MemoryRequirements), self.device, b, &mut req);
            let ty = self.mem_type(req.memoryTypeBits, 6).ok_or("no host-visible memory")?;
            let mai = MemoryAllocateInfo { sType: 5, allocationSize: req.size, memoryTypeIndex: ty, ..Default::default() };
            let mut m = 0;
            check(call!(self.fns, "vkAllocateMemory", fn(D, *const MemoryAllocateInfo, *const c_void, *mut H) -> R, self.device, &mai, null(), &mut m), "memory")?;
            call!(self.fns, "vkBindBufferMemory", fn(D, H, H, u64) -> R, self.device, b, m, 0);
            let mut p: *mut c_void = null_mut();
            check(call!(self.fns, "vkMapMemory", fn(D, H, u64, u64, u32, *mut *mut c_void) -> R, self.device, m, 0, u64::MAX, 0, &mut p), "map")?;
            Ok((b, m, p as *mut u8))
        }
    }

    unsafe fn image(&mut self, w: u32, h: u32, format: u32, usage: u32, aspect: u32) -> Result<(H, H, H), String> {
        unsafe {
            let ici = ImageCreateInfo { sType: 14, imageType: 1, format, extent: Extent3D { width: w, height: h, depth: 1 }, mipLevels: 1, arrayLayers: 1, samples: 1, tiling: 0, usage, ..Default::default() };
            let mut img = 0;
            check(call!(self.fns, "vkCreateImage", fn(D, *const ImageCreateInfo, *const c_void, *mut H) -> R, self.device, &ici, null(), &mut img), "image")?;
            let mut req = MemoryRequirements::default();
            call!(self.fns, "vkGetImageMemoryRequirements", fn(D, H, *mut MemoryRequirements), self.device, img, &mut req);
            let ty = self.mem_type(req.memoryTypeBits, 1).or_else(|| self.mem_type(req.memoryTypeBits, 0)).ok_or("no image memory")?;
            let mai = MemoryAllocateInfo { sType: 5, allocationSize: req.size, memoryTypeIndex: ty, ..Default::default() };
            let mut m = 0;
            check(call!(self.fns, "vkAllocateMemory", fn(D, *const MemoryAllocateInfo, *const c_void, *mut H) -> R, self.device, &mai, null(), &mut m), "image memory")?;
            call!(self.fns, "vkBindImageMemory", fn(D, H, H, u64) -> R, self.device, img, m, 0);
            let vci = ImageViewCreateInfo { sType: 15, image: img, viewType: 1, format, subresourceRange: SubresourceRange { aspectMask: aspect, levelCount: 1, layerCount: 1, ..Default::default() }, ..Default::default() };
            let mut view = 0;
            check(call!(self.fns, "vkCreateImageView", fn(D, *const ImageViewCreateInfo, *const c_void, *mut H) -> R, self.device, &vci, null(), &mut view), "image view")?;
            Ok((img, m, view))
        }
    }

    unsafe fn barrier(&self, cmd: D) {
        let mb = MemoryBarrier { sType: 46, srcAccessMask: 0x1FFFF, dstAccessMask: 0x1FFFF, ..Default::default() };
        unsafe { call!(self.fns, "vkCmdPipelineBarrier", fn(D, u32, u32, u32, u32, *const MemoryBarrier, u32, *const c_void, u32, *const c_void), cmd, 0x10000, 0x10000, 0, 1, &mb, 0, null(), 0, null()); }
    }

    unsafe fn to_general(&self, cmd: D, img: H, aspect: u32) {
        let b = ImageMemoryBarrier { sType: 45, srcAccessMask: 0, dstAccessMask: 0x1FFFF, oldLayout: 0, newLayout: LAYOUT_GENERAL, srcQueueFamilyIndex: !0, dstQueueFamilyIndex: !0, image: img, subresourceRange: SubresourceRange { aspectMask: aspect, levelCount: 1, layerCount: 1, ..Default::default() }, ..Default::default() };
        unsafe { call!(self.fns, "vkCmdPipelineBarrier", fn(D, u32, u32, u32, u32, *const c_void, u32, *const c_void, u32, *const ImageMemoryBarrier), cmd, 0x10000, 0x10000, 0, 0, null(), 0, null(), 1, &b); }
    }

    pub fn has_session(&self, key: (u64, u64, u32, u32)) -> bool { self.session.as_ref().is_some_and(|s| s.key == key) }

    /// Starts rendering into a render target (+ optional depth) of the given size; `color` holds
    /// its current RGBA8 contents and `depth` its current depth values.
    pub fn begin(&mut self, key: (u64, u64, u32, u32), color: &[u8], depth: Option<&[f32]>) -> Result<(), String> {
        let (w, h) = (key.2, key.3);
        unsafe {
            let c = self.image(w, h, FMT_RGBA8, 0x10 | 0x1 | 0x2, 1)?;
            let d = if depth.is_some() { self.image(w, h, FMT_D32, 0x20 | 0x1 | 0x2, 2)? } else { (0, 0, 0) };
            let mut cmd: D = 0;
            let cbai = CommandBufferAllocateInfo { sType: 40, commandPool: self.pool, level: 0, commandBufferCount: 1, ..Default::default() };
            check(call!(self.fns, "vkAllocateCommandBuffers", fn(D, *const CommandBufferAllocateInfo, *mut D) -> R, self.device, &cbai, &mut cmd), "command buffer")?;
            let bi = CommandBufferBeginInfo { sType: 42, flags: 1, ..Default::default() };
            call!(self.fns, "vkBeginCommandBuffer", fn(D, *const CommandBufferBeginInfo) -> R, cmd, &bi);
            // upload current contents
            let csize = (w * h * 4) as u64;
            let (sb, sm, sp) = self.buffer(csize * 2, 0x1 | 0x2)?;
            std::ptr::copy_nonoverlapping(color.as_ptr(), sp, color.len().min(csize as usize));
            self.to_general(cmd, c.0, 1);
            let reg = BufferImageCopy { aspectMask: 1, layerCount: 1, extent: Extent3D { width: w, height: h, depth: 1 }, ..Default::default() };
            call!(self.fns, "vkCmdCopyBufferToImage", fn(D, H, H, u32, u32, *const BufferImageCopy), cmd, sb, c.0, LAYOUT_GENERAL, 1, &reg);
            if let Some(dv) = depth {
                std::ptr::copy_nonoverlapping(dv.as_ptr() as *const u8, sp.add(csize as usize), (dv.len() * 4).min(csize as usize));
                self.to_general(cmd, d.0, 2);
                let reg = BufferImageCopy { bufferOffset: csize, aspectMask: 2, layerCount: 1, extent: Extent3D { width: w, height: h, depth: 1 }, ..Default::default() };
                call!(self.fns, "vkCmdCopyBufferToImage", fn(D, H, H, u32, u32, *const BufferImageCopy), cmd, sb, d.0, LAYOUT_GENERAL, 1, &reg);
            }
            self.barrier(cmd);
            let atts = [c.2, d.2];
            let fci = FramebufferCreateInfo { sType: 37, renderPass: if depth.is_some() { self.render_pass_d } else { self.render_pass_c }, attachmentCount: if depth.is_some() { 2 } else { 1 }, pAttachments: atts.as_ptr(), width: w, height: h, layers: 1, ..Default::default() };
            let mut fb = 0;
            check(call!(self.fns, "vkCreateFramebuffer", fn(D, *const FramebufferCreateInfo, *const c_void, *mut H) -> R, self.device, &fci, null(), &mut fb), "framebuffer")?;
            self.session = Some(Session { key, width: w, height: h, color: c, depth: d, fb, cmd, garbage_buffers: vec![(sb, sm)], garbage_images: Vec::new() });
        }
        Ok(())
    }

    unsafe fn shader(&mut self, key: u64, code: &[u32]) -> Result<H, String> {
        if let Some(&m) = self.shaders.get(&key) { return Ok(m); }
        let smci = ShaderModuleCreateInfo { sType: 16, codeSize: code.len() * 4, pCode: code.as_ptr(), ..Default::default() };
        let mut m = 0;
        unsafe { check(call!(self.fns, "vkCreateShaderModule", fn(D, *const ShaderModuleCreateInfo, *const c_void, *mut H) -> R, self.device, &smci, null(), &mut m), "shader module")?; }
        self.shaders.insert(key, m);
        Ok(m)
    }

    unsafe fn pipeline(&mut self, dc: &DrawCall, has_depth: bool) -> Result<(H, H, H), String> {
        let key = (dc.vs_key, dc.fs_key, State { has_depth, ..dc.state });
        if let Some(p) = self.pipes.get(&key) { return Ok((p.pipeline, p.layout, p.set_layout)); }
        unsafe {
            let vsm = self.shader(dc.vs_key, dc.vs)?;
            let fsm = self.shader(dc.fs_key, dc.fs)?;
            // descriptor set layout from both interfaces
            let mut binds = Vec::new();
            for (st, iface, flag) in [(crate::spirv::Stage::Vertex, dc.vs_iface, 1u32), (crate::spirv::Stage::Fragment, dc.fs_iface, 0x10)] {
                for &c in &iface.cbufs { binds.push(DescriptorSetLayoutBinding { binding: crate::spirv::cbuf_binding(st, c), descriptorType: 7, descriptorCount: 1, stageFlags: flag, pImmutableSamplers: null() }); }
                for k in 0..iface.textures.len() { binds.push(DescriptorSetLayoutBinding { binding: crate::spirv::tex_binding(st, k), descriptorType: 1, descriptorCount: 1, stageFlags: flag, pImmutableSamplers: null() }); }
            }
            let dslci = DescriptorSetLayoutCreateInfo { sType: 32, bindingCount: binds.len() as u32, pBindings: binds.as_ptr(), ..Default::default() };
            let mut dsl = 0;
            check(call!(self.fns, "vkCreateDescriptorSetLayout", fn(D, *const DescriptorSetLayoutCreateInfo, *const c_void, *mut H) -> R, self.device, &dslci, null(), &mut dsl), "set layout")?;
            let plci = PipelineLayoutCreateInfo { sType: 30, setLayoutCount: 1, pSetLayouts: &dsl, ..Default::default() };
            let mut layout = 0;
            check(call!(self.fns, "vkCreatePipelineLayout", fn(D, *const PipelineLayoutCreateInfo, *const c_void, *mut H) -> R, self.device, &plci, null(), &mut layout), "pipeline layout")?;
            let main = c"main".as_ptr() as *const u8;
            let stages = [
                PipelineShaderStageCreateInfo { sType: 18, stage: 1, module: vsm, pName: main, ..Default::default() },
                PipelineShaderStageCreateInfo { sType: 18, stage: 0x10, module: fsm, pName: main, ..Default::default() },
            ];
            let vb = VertexInputBindingDescription { binding: 0, stride: 32 * 16, inputRate: 0 };
            let attrs: Vec<VertexInputAttributeDescription> = dc.vs_iface.inputs.iter().map(|&l| VertexInputAttributeDescription { location: l, binding: 0, format: FMT_RGBA32F, offset: l * 16 }).collect();
            let vi = PipelineVertexInputStateCreateInfo { sType: 19, vertexBindingDescriptionCount: 1, pVertexBindingDescriptions: &vb, vertexAttributeDescriptionCount: attrs.len() as u32, pVertexAttributeDescriptions: attrs.as_ptr(), ..Default::default() };
            let ia = PipelineInputAssemblyStateCreateInfo { sType: 20, topology: dc.state.topology, ..Default::default() };
            let vp = PipelineViewportStateCreateInfo { sType: 22, viewportCount: 1, scissorCount: 1, ..Default::default() };
            let rs = PipelineRasterizationStateCreateInfo { sType: 23, polygonMode: 0, cullMode: dc.state.cull, frontFace: if dc.state.front_ccw { 0 } else { 1 }, lineWidth: 1.0, ..Default::default() };
            let ms = PipelineMultisampleStateCreateInfo { sType: 24, rasterizationSamples: 1, ..Default::default() };
            let ds = PipelineDepthStencilStateCreateInfo { sType: 25, depthTestEnable: (has_depth && dc.state.depth_test) as u32, depthWriteEnable: (has_depth && dc.state.depth_write) as u32, depthCompareOp: if dc.state.depth_test { dc.state.depth_op } else { 7 }, maxDepthBounds: 1.0, ..Default::default() };
            let bf = dc.state.blend_f;
            let cba = PipelineColorBlendAttachmentState { blendEnable: dc.state.blend as u32, colorBlendOp: bf[0], srcColorBlendFactor: bf[1], dstColorBlendFactor: bf[2], alphaBlendOp: bf[3], srcAlphaBlendFactor: bf[4], dstAlphaBlendFactor: bf[5], colorWriteMask: 0xF };
            let cb = PipelineColorBlendStateCreateInfo { sType: 26, attachmentCount: 1, pAttachments: &cba, ..Default::default() };
            let dyn_states = [0u32, 1]; // viewport, scissor
            let dy = PipelineDynamicStateCreateInfo { sType: 27, dynamicStateCount: 2, pDynamicStates: dyn_states.as_ptr(), ..Default::default() };
            let gpci = GraphicsPipelineCreateInfo {
                sType: 28, stageCount: 2, pStages: stages.as_ptr(), pVertexInputState: &vi, pInputAssemblyState: &ia, pViewportState: &vp,
                pRasterizationState: &rs, pMultisampleState: &ms, pDepthStencilState: &ds, pColorBlendState: &cb, pDynamicState: &dy,
                layout, renderPass: if has_depth { self.render_pass_d } else { self.render_pass_c }, basePipelineIndex: -1, ..Default::default()
            };
            let mut pipe = 0;
            check(call!(self.fns, "vkCreateGraphicsPipelines", fn(D, H, u32, *const GraphicsPipelineCreateInfo, *const c_void, *mut H) -> R, self.device, 0, 1, &gpci, null(), &mut pipe), "graphics pipeline")?;
            self.pipes.insert(key, Pipe { pipeline: pipe, layout, set_layout: dsl });
            Ok((pipe, layout, dsl))
        }
    }

    /// Records one draw into the open session.
    pub fn draw(&mut self, dc: DrawCall) -> Result<(), String> {
        let has_depth = self.session.as_ref().ok_or("no session")?.depth.0 != 0;
        unsafe {
            let (pipe, layout, dsl) = self.pipeline(&dc, has_depth)?;
            let cmd = self.session.as_ref().unwrap().cmd;
            // vertex buffer
            let vbytes = (dc.vertices.len() * 4) as u64;
            let (vb, vm, vp) = self.buffer(vbytes, 0x80)?;
            std::ptr::copy_nonoverlapping(dc.vertices.as_ptr() as *const u8, vp, vbytes as usize);
            self.session.as_mut().unwrap().garbage_buffers.push((vb, vm));
            // descriptor set
            let mut set = 0;
            let dsai = DescriptorSetAllocateInfo { sType: 34, descriptorPool: self.desc_pool, descriptorSetCount: 1, pSetLayouts: &dsl, ..Default::default() };
            check(call!(self.fns, "vkAllocateDescriptorSets", fn(D, *const DescriptorSetAllocateInfo, *mut H) -> R, self.device, &dsai, &mut set), "descriptor set")?;
            let mut binfos = Vec::new();
            for (binding, data) in &dc.buffers {
                let (b, m, p) = self.buffer(data.len() as u64, 0x20)?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                self.session.as_mut().unwrap().garbage_buffers.push((b, m));
                binfos.push((*binding, DescriptorBufferInfo { buffer: b, offset: 0, range: u64::MAX }));
            }
            let mut iinfos = Vec::new();
            for (binding, tex) in &dc.textures {
                let img = self.image(tex.width, tex.height, FMT_RGBA8, 0x4 | 0x2, 1)?;
                let (sb, sm, sp) = self.buffer(tex.rgba.len() as u64, 0x1)?;
                std::ptr::copy_nonoverlapping(tex.rgba.as_ptr(), sp, tex.rgba.len());
                self.to_general(cmd, img.0, 1);
                let reg = BufferImageCopy { aspectMask: 1, layerCount: 1, extent: Extent3D { width: tex.width, height: tex.height, depth: 1 }, ..Default::default() };
                call!(self.fns, "vkCmdCopyBufferToImage", fn(D, H, H, u32, u32, *const BufferImageCopy), cmd, sb, img.0, LAYOUT_GENERAL, 1, &reg);
                let filt = if tex.linear { 1 } else { 0 };
                let sci = SamplerCreateInfo { sType: 31, magFilter: filt, minFilter: filt, addressModeU: tex.wrap[0], addressModeV: tex.wrap[1], addressModeW: 0, maxLod: 0.25, ..Default::default() };
                let mut smp = 0;
                check(call!(self.fns, "vkCreateSampler", fn(D, *const SamplerCreateInfo, *const c_void, *mut H) -> R, self.device, &sci, null(), &mut smp), "sampler")?;
                let s = self.session.as_mut().unwrap();
                s.garbage_buffers.push((sb, sm));
                s.garbage_images.push((img.0, img.1, img.2, smp));
                iinfos.push((*binding, DescriptorImageInfo { sampler: smp, imageView: img.2, imageLayout: LAYOUT_GENERAL }));
            }
            if !dc.textures.is_empty() { self.barrier(cmd); }
            let mut writes = Vec::new();
            for (b, info) in &binfos { writes.push(WriteDescriptorSet { sType: 35, dstSet: set, dstBinding: *b, descriptorCount: 1, descriptorType: 7, pBufferInfo: info, ..Default::default() }); }
            for (b, info) in &iinfos { writes.push(WriteDescriptorSet { sType: 35, dstSet: set, dstBinding: *b, descriptorCount: 1, descriptorType: 1, pImageInfo: info, ..Default::default() }); }
            call!(self.fns, "vkUpdateDescriptorSets", fn(D, u32, *const WriteDescriptorSet, u32, *const c_void), self.device, writes.len() as u32, writes.as_ptr(), 0, null());
            let s = self.session.as_ref().unwrap();
            let rpbi = RenderPassBeginInfo { sType: 43, renderPass: if has_depth { self.render_pass_d } else { self.render_pass_c }, framebuffer: s.fb, renderArea: Rect2D { x: 0, y: 0, width: s.width, height: s.height }, ..Default::default() };
            call!(self.fns, "vkCmdBeginRenderPass", fn(D, *const RenderPassBeginInfo, u32), cmd, &rpbi, 0);
            call!(self.fns, "vkCmdBindPipeline", fn(D, u32, H), cmd, 0, pipe);
            call!(self.fns, "vkCmdBindDescriptorSets", fn(D, u32, H, u32, u32, *const H, u32, *const u32), cmd, 0, layout, 0, 1, &set, 0, null());
            let off = 0u64;
            call!(self.fns, "vkCmdBindVertexBuffers", fn(D, u32, u32, *const H, *const u64), cmd, 0, 1, &vb, &off);
            call!(self.fns, "vkCmdSetViewport", fn(D, u32, u32, *const Viewport), cmd, 0, 1, &dc.viewport);
            call!(self.fns, "vkCmdSetScissor", fn(D, u32, u32, *const Rect2D), cmd, 0, 1, &dc.scissor);
            call!(self.fns, "vkCmdDraw", fn(D, u32, u32, u32, u32), cmd, dc.vertex_count, 1, 0, 0);
            call!(self.fns, "vkCmdEndRenderPass", fn(D), cmd);
            self.barrier(cmd);
        }
        self.draws += 1;
        Ok(())
    }

    /// Finishes the open session: returns (key, RGBA8 pixels, depth values).
    pub fn end(&mut self) -> Result<Option<((u64, u64, u32, u32), Vec<u8>, Option<Vec<f32>>)>, String> {
        let Some(s) = self.session.take() else { return Ok(None) };
        unsafe {
            let (w, h) = (s.width, s.height);
            let csize = (w * h * 4) as u64;
            let (rb, rm, rp) = self.buffer(csize * 2, 0x1 | 0x2)?;
            let reg = BufferImageCopy { aspectMask: 1, layerCount: 1, extent: Extent3D { width: w, height: h, depth: 1 }, ..Default::default() };
            call!(self.fns, "vkCmdCopyImageToBuffer", fn(D, H, u32, H, u32, *const BufferImageCopy), s.cmd, s.color.0, LAYOUT_GENERAL, rb, 1, &reg);
            if s.depth.0 != 0 {
                let reg = BufferImageCopy { bufferOffset: csize, aspectMask: 2, layerCount: 1, extent: Extent3D { width: w, height: h, depth: 1 }, ..Default::default() };
                call!(self.fns, "vkCmdCopyImageToBuffer", fn(D, H, u32, H, u32, *const BufferImageCopy), s.cmd, s.depth.0, LAYOUT_GENERAL, rb, 1, &reg);
            }
            self.barrier(s.cmd);
            call!(self.fns, "vkEndCommandBuffer", fn(D) -> R, s.cmd);
            let si = SubmitInfo { sType: 4, commandBufferCount: 1, pCommandBuffers: &s.cmd, ..Default::default() };
            check(call!(self.fns, "vkQueueSubmit", fn(D, u32, *const SubmitInfo, H) -> R, self.queue, 1, &si, 0), "submit")?;
            check(call!(self.fns, "vkQueueWaitIdle", fn(D) -> R, self.queue), "wait")?;
            let color = std::slice::from_raw_parts(rp, csize as usize).to_vec();
            let depth = if s.depth.0 != 0 {
                let p = rp.add(csize as usize) as *const f32;
                Some(std::slice::from_raw_parts(p, (w * h) as usize).to_vec())
            } else { None };
            // release everything of the session
            let dev = self.device;
            for (b, m) in s.garbage_buffers.iter().chain(std::iter::once(&(rb, rm))) {
                call!(self.fns, "vkDestroyBuffer", fn(D, H, *const c_void), dev, *b, null());
                call!(self.fns, "vkFreeMemory", fn(D, H, *const c_void), dev, *m, null());
            }
            for &(img, m, view, smp) in &s.garbage_images {
                call!(self.fns, "vkDestroySampler", fn(D, H, *const c_void), dev, smp, null());
                call!(self.fns, "vkDestroyImageView", fn(D, H, *const c_void), dev, view, null());
                call!(self.fns, "vkDestroyImage", fn(D, H, *const c_void), dev, img, null());
                call!(self.fns, "vkFreeMemory", fn(D, H, *const c_void), dev, m, null());
            }
            call!(self.fns, "vkDestroyFramebuffer", fn(D, H, *const c_void), dev, s.fb, null());
            for (img, m, view) in [s.color, s.depth] {
                if img == 0 { continue; }
                call!(self.fns, "vkDestroyImageView", fn(D, H, *const c_void), dev, view, null());
                call!(self.fns, "vkDestroyImage", fn(D, H, *const c_void), dev, img, null());
                call!(self.fns, "vkFreeMemory", fn(D, H, *const c_void), dev, m, null());
            }
            call!(self.fns, "vkResetCommandPool", fn(D, H, u32) -> R, dev, self.pool, 0);
            call!(self.fns, "vkResetDescriptorPool", fn(D, H, u32) -> R, dev, self.desc_pool, 0);
            Ok(Some((s.key, color, depth)))
        }
    }
}
