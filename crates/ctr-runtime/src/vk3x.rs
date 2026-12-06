//! 100% Pure-Rust Vulkan 1.1 Hardware Backend & Custom GPU Driver Loader (`calamansi-3ds-rs`).
//!
//! Dynamically loads either a user-selected custom Vulkan driver (`.so` or AdrenoTools `.zip`
//! Turnip package) or the system Vulkan loader (`libvulkan.so` / `vulkan-1.dll`) via `libloading`
//! with ZERO C/C++ emulator core `.so` dependencies.
//!
//! Executes PICA200 3D triangle batches on real Vulkan hardware using spec-validated SPIR-V 1.1
//! shaders (`shaders/pica_vert.spv` + `shaders/pica_frag.spv`) implementing all 6 TEV combiner
//! stages, 3 texture units, alpha test, hardware depth test, hardware alpha blending, and native
//! 1x-4x internal resolution rendering. Falls back gracefully to the optimized software rasterizer
//! whenever Vulkan is unavailable or the user selects Software mode.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use crate::pica_cmd::OutputVertex;
use libloading::Library;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::ptr;

const PICA_VERT_SPV: &[u8] = include_bytes!("shaders/pica_vert.spv");
const PICA_FRAG_SPV: &[u8] = include_bytes!("shaders/pica_frag.spv");
const PICA_FRAG_WBUF_SPV: &[u8] = include_bytes!("shaders/pica_frag_wbuf.spv");
const PRESENT_VERT_SPV: &[u8] = include_bytes!("shaders/present_vert.spv");
const PRESENT_FRAG_SPV: &[u8] = include_bytes!("shaders/present_frag.spv");

// ── Minimal Vulkan 1.1 C-ABI definitions (100% pure Rust, zero external C headers) ─────────

type VkResult = i32;
type VkBool32 = u32;
type VkFlags = u32;
type VkDeviceSize = u64;
type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkDevice = *mut c_void;
type VkQueue = *mut c_void;
type VkCommandPool = u64;
type VkCommandBuffer = *mut c_void;
type VkFence = u64;
type VkDeviceMemory = u64;
type VkBuffer = u64;
type VkImage = u64;
type VkImageView = u64;
type VkSampler = u64;
type VkShaderModule = u64;
type VkDescriptorSetLayout = u64;
type VkDescriptorPool = u64;
type VkDescriptorSet = u64;
type VkPipelineLayout = u64;
type VkRenderPass = u64;
type VkFramebuffer = u64;
type VkPipeline = u64;
type VkPipelineCache = u64;
type VkSemaphore = u64;
type VkSurfaceKHR = u64;
type VkSwapchainKHR = u64;

const VK_SUCCESS: VkResult = 0;
const VK_NULL_HANDLE: u64 = 0;
const VK_API_VERSION_1_1: u32 = (1 << 22) | (1 << 12);

// Structure types
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;
const VK_STRUCTURE_TYPE_SUBMIT_INFO: u32 = 4;
const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
const VK_STRUCTURE_TYPE_FENCE_CREATE_INFO: u32 = 8;
const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: u32 = 12;
const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: u32 = 14;
const VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO: u32 = 15;
const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: u32 = 16;
const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
const VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
const VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
const VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
const VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
const VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
const VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO: u32 = 25;
const VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
const VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO: u32 = 27;
const VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
const VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
const VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO: u32 = 31;
const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
const VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
const VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET: u32 = 35;
const VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO: u32 = 37;
const VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO: u32 = 38;
const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
const VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO: u32 = 43;
const VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO: u32 = 9;
const VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO: u32 = 17;
const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER: u32 = 45;
const VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR: u32 = 1000001000;
const VK_STRUCTURE_TYPE_PRESENT_INFO_KHR: u32 = 1000001001;
const VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR: u32 = 1000008000;
const VK_IMAGE_LAYOUT_PRESENT_SRC_KHR: u32 = 1000001002;
const VK_SUBOPTIMAL_KHR: VkResult = 1000001003;
const VK_ERROR_OUT_OF_DATE_KHR: VkResult = -1000001004;
const VK_FORMAT_B8G8R8A8_UNORM: u32 = 44;

// Formats
const VK_FORMAT_R8G8B8A8_UNORM: u32 = 37;
const VK_FORMAT_R32G32_SFLOAT: u32 = 103;
const VK_FORMAT_R32G32B32A32_SFLOAT: u32 = 109;
const VK_FORMAT_D32_SFLOAT: u32 = 126;

// Image layouts
const VK_IMAGE_LAYOUT_UNDEFINED: u32 = 0;
const VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL: u32 = 2;
const VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL: u32 = 3;
const VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: u32 = 5;
const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u32 = 6;
const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: u32 = 7;

// Memory property flags
const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: u32 = 0x01;
const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: u32 = 0x02;
const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: u32 = 0x04;

// Buffer usage flags
const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: u32 = 0x01;
const VK_BUFFER_USAGE_TRANSFER_DST_BIT: u32 = 0x02;
const VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT: u32 = 0x10;
const VK_BUFFER_USAGE_VERTEX_BUFFER_BIT: u32 = 0x80;

// Image usage flags
const VK_IMAGE_USAGE_TRANSFER_SRC_BIT: u32 = 0x01;
const VK_IMAGE_USAGE_TRANSFER_DST_BIT: u32 = 0x02;
const VK_IMAGE_USAGE_SAMPLED_BIT: u32 = 0x04;
const VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT: u32 = 0x10;
const VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT: u32 = 0x20;

// Aspect flags
const VK_IMAGE_ASPECT_COLOR_BIT: u32 = 0x01;
const VK_IMAGE_ASPECT_DEPTH_BIT: u32 = 0x02;

// Pipeline stage flags
const VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT: u32 = 0x0001;
const VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT: u32 = 0x0080;
const VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT: u32 = 0x0400;
const VK_PIPELINE_STAGE_TRANSFER_BIT: u32 = 0x1000;
const VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT: u32 = 0x2000;
const VK_PIPELINE_STAGE_HOST_BIT: u32 = 0x4000;
const VK_PIPELINE_STAGE_ALL_COMMANDS_BIT: u32 = 0x10000;

// Access flags
const VK_ACCESS_SHADER_READ_BIT: u32 = 0x0020;
const VK_ACCESS_COLOR_ATTACHMENT_READ_BIT: u32 = 0x0080;
const VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT: u32 = 0x0100;
const VK_ACCESS_TRANSFER_READ_BIT: u32 = 0x0800;
const VK_ACCESS_TRANSFER_WRITE_BIT: u32 = 0x1000;
const VK_ACCESS_HOST_READ_BIT: u32 = 0x2000;

#[repr(C)]
struct VkApplicationInfo {
    sType: u32,
    pNext: *const c_void,
    pApplicationName: *const c_char,
    applicationVersion: u32,
    pEngineName: *const c_char,
    engineVersion: u32,
    apiVersion: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    pApplicationInfo: *const VkApplicationInfo,
    enabledLayerCount: u32,
    ppEnabledLayerNames: *const *const c_char,
    enabledExtensionCount: u32,
    ppEnabledExtensionNames: *const *const c_char,
}

#[repr(C)]
struct VkPhysicalDeviceProperties {
    apiVersion: u32,
    driverVersion: u32,
    vendorID: u32,
    deviceID: u32,
    deviceType: u32,
    deviceName: [c_char; 256],
    pipelineCacheUUID: [u8; 16],
    limits: [u8; 504],
    sparseProperties: [u32; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkQueueFamilyProperties {
    queueFlags: VkFlags,
    queueCount: u32,
    timestampValidBits: u32,
    minImageTransferGranularity: [u32; 3],
}

#[repr(C)]
struct VkMemoryType {
    propertyFlags: VkFlags,
    heapIndex: u32,
}

#[repr(C)]
struct VkMemoryHeap {
    size: VkDeviceSize,
    flags: VkFlags,
}

#[repr(C)]
struct VkPhysicalDeviceMemoryProperties {
    memoryTypeCount: u32,
    memoryTypes: [VkMemoryType; 32],
    memoryHeapCount: u32,
    memoryHeaps: [VkMemoryHeap; 16],
}

#[repr(C)]
struct VkDeviceQueueCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    queueFamilyIndex: u32,
    queueCount: u32,
    pQueuePriorities: *const f32,
}

#[repr(C)]
struct VkDeviceCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    queueCreateInfoCount: u32,
    pQueueCreateInfos: *const VkDeviceQueueCreateInfo,
    enabledLayerCount: u32,
    ppEnabledLayerNames: *const *const c_char,
    enabledExtensionCount: u32,
    ppEnabledExtensionNames: *const *const c_char,
    pEnabledFeatures: *const c_void,
}

#[repr(C)]
struct VkCommandPoolCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    queueFamilyIndex: u32,
}

#[repr(C)]
struct VkCommandBufferAllocateInfo {
    sType: u32,
    pNext: *const c_void,
    commandPool: VkCommandPool,
    level: u32,
    commandBufferCount: u32,
}

#[repr(C)]
struct VkCommandBufferBeginInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    pInheritanceInfo: *const c_void,
}

#[repr(C)]
struct VkFenceCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
}

#[repr(C)]
struct VkSubmitInfo {
    sType: u32,
    pNext: *const c_void,
    waitSemaphoreCount: u32,
    pWaitSemaphores: *const VkSemaphore,
    pWaitDstStageMask: *const VkFlags,
    commandBufferCount: u32,
    pCommandBuffers: *const VkCommandBuffer,
    signalSemaphoreCount: u32,
    pSignalSemaphores: *const VkSemaphore,
}

#[repr(C)]
struct VkBufferCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    size: VkDeviceSize,
    usage: VkFlags,
    sharingMode: u32,
    queueFamilyIndexCount: u32,
    pQueueFamilyIndices: *const u32,
}

#[repr(C)]
struct VkMemoryRequirements {
    size: VkDeviceSize,
    alignment: VkDeviceSize,
    memoryTypeBits: u32,
}

#[repr(C)]
struct VkMemoryAllocateInfo {
    sType: u32,
    pNext: *const c_void,
    allocationSize: VkDeviceSize,
    memoryTypeIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtent3D {
    width: u32,
    height: u32,
    depth: u32,
}

#[repr(C)]
struct VkImageCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    imageType: u32,
    format: u32,
    extent: VkExtent3D,
    mipLevels: u32,
    arrayLayers: u32,
    samples: u32,
    tiling: u32,
    usage: VkFlags,
    sharingMode: u32,
    queueFamilyIndexCount: u32,
    pQueueFamilyIndices: *const u32,
    initialLayout: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkImageSubresourceRange {
    aspectMask: VkFlags,
    baseMipLevel: u32,
    levelCount: u32,
    baseArrayLayer: u32,
    layerCount: u32,
}

#[repr(C)]
struct VkImageViewCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    image: VkImage,
    viewType: u32,
    format: u32,
    components: [u32; 4],
    subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
struct VkSamplerCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    magFilter: u32,
    minFilter: u32,
    mipmapMode: u32,
    addressModeU: u32,
    addressModeV: u32,
    addressModeW: u32,
    mipLodBias: f32,
    anisotropyEnable: VkBool32,
    maxAnisotropy: f32,
    compareEnable: VkBool32,
    compareOp: u32,
    minLod: f32,
    maxLod: f32,
    borderColor: u32,
    unnormalizedCoordinates: VkBool32,
}

#[repr(C)]
struct VkShaderModuleCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    codeSize: usize,
    pCode: *const u32,
}

#[repr(C)]
struct VkDescriptorSetLayoutBinding {
    binding: u32,
    descriptorType: u32,
    descriptorCount: u32,
    stageFlags: VkFlags,
    pImmutableSamplers: *const VkSampler,
}

#[repr(C)]
struct VkDescriptorSetLayoutCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    bindingCount: u32,
    pBindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
struct VkDescriptorPoolSize {
    ty: u32,
    descriptorCount: u32,
}

#[repr(C)]
struct VkDescriptorPoolCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    maxSets: u32,
    poolSizeCount: u32,
    pPoolSizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
struct VkDescriptorSetAllocateInfo {
    sType: u32,
    pNext: *const c_void,
    descriptorPool: VkDescriptorPool,
    descriptorSetCount: u32,
    pSetLayouts: *const VkDescriptorSetLayout,
}

#[repr(C)]
struct VkDescriptorBufferInfo {
    buffer: VkBuffer,
    offset: VkDeviceSize,
    range: VkDeviceSize,
}

#[repr(C)]
struct VkDescriptorImageInfo {
    sampler: VkSampler,
    imageView: VkImageView,
    imageLayout: u32,
}

#[repr(C)]
struct VkWriteDescriptorSet {
    sType: u32,
    pNext: *const c_void,
    dstSet: VkDescriptorSet,
    dstBinding: u32,
    dstArrayElement: u32,
    descriptorCount: u32,
    descriptorType: u32,
    pImageInfo: *const VkDescriptorImageInfo,
    pBufferInfo: *const VkDescriptorBufferInfo,
    pTexelBufferView: *const u64,
}

#[repr(C)]
struct VkPipelineLayoutCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    setLayoutCount: u32,
    pSetLayouts: *const VkDescriptorSetLayout,
    pushConstantRangeCount: u32,
    pPushConstantRanges: *const VkPushConstantRange,
}

#[repr(C)]
struct VkAttachmentDescription {
    flags: VkFlags,
    format: u32,
    samples: u32,
    loadOp: u32,
    storeOp: u32,
    stencilLoadOp: u32,
    stencilStoreOp: u32,
    initialLayout: u32,
    finalLayout: u32,
}

#[repr(C)]
struct VkAttachmentReference {
    attachment: u32,
    layout: u32,
}

#[repr(C)]
struct VkSubpassDescription {
    flags: VkFlags,
    pipelineBindPoint: u32,
    inputAttachmentCount: u32,
    pInputAttachments: *const VkAttachmentReference,
    colorAttachmentCount: u32,
    pColorAttachments: *const VkAttachmentReference,
    pResolveAttachments: *const VkAttachmentReference,
    pDepthStencilAttachment: *const VkAttachmentReference,
    preserveAttachmentCount: u32,
    pPreserveAttachments: *const u32,
}

#[repr(C)]
struct VkSubpassDependency {
    srcSubpass: u32,
    dstSubpass: u32,
    srcStageMask: VkFlags,
    dstStageMask: VkFlags,
    srcAccessMask: VkFlags,
    dstAccessMask: VkFlags,
    dependencyFlags: VkFlags,
}

#[repr(C)]
struct VkRenderPassCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    attachmentCount: u32,
    pAttachments: *const VkAttachmentDescription,
    subpassCount: u32,
    pSubpasses: *const VkSubpassDescription,
    dependencyCount: u32,
    pDependencies: *const VkSubpassDependency,
}

#[repr(C)]
struct VkFramebufferCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    renderPass: VkRenderPass,
    attachmentCount: u32,
    pAttachments: *const VkImageView,
    width: u32,
    height: u32,
    layers: u32,
}

#[repr(C)]
struct VkPipelineShaderStageCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    stage: VkFlags,
    module: VkShaderModule,
    pName: *const c_char,
    pSpecializationInfo: *const c_void,
}

#[repr(C)]
struct VkVertexInputBindingDescription {
    binding: u32,
    stride: u32,
    inputRate: u32,
}

#[repr(C)]
struct VkVertexInputAttributeDescription {
    location: u32,
    binding: u32,
    format: u32,
    offset: u32,
}

#[repr(C)]
struct VkPipelineVertexInputStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    vertexBindingDescriptionCount: u32,
    pVertexBindingDescriptions: *const VkVertexInputBindingDescription,
    vertexAttributeDescriptionCount: u32,
    pVertexAttributeDescriptions: *const VkVertexInputAttributeDescription,
}

#[repr(C)]
struct VkPipelineInputAssemblyStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    topology: u32,
    primitiveRestartEnable: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkViewport {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    minDepth: f32,
    maxDepth: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkRect2D {
    offset: [i32; 2],
    extent: [u32; 2],
}

#[repr(C)]
struct VkPipelineViewportStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    viewportCount: u32,
    pViewports: *const VkViewport,
    scissorCount: u32,
    pScissors: *const VkRect2D,
}

#[repr(C)]
struct VkPipelineRasterizationStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    depthClampEnable: VkBool32,
    rasterizerDiscardEnable: VkBool32,
    polygonMode: u32,
    cullMode: VkFlags,
    frontFace: u32,
    depthBiasEnable: VkBool32,
    depthBiasConstantFactor: f32,
    depthBiasClamp: f32,
    depthBiasSlopeFactor: f32,
    lineWidth: f32,
}

#[repr(C)]
struct VkPipelineMultisampleStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    rasterizationSamples: u32,
    sampleShadingEnable: VkBool32,
    minSampleShading: f32,
    pSampleMask: *const u32,
    alphaToCoverageEnable: VkBool32,
    alphaToOneEnable: VkBool32,
}

#[repr(C)]
struct VkStencilOpState {
    failOp: u32,
    passOp: u32,
    depthFailOp: u32,
    compareOp: u32,
    compareMask: u32,
    writeMask: u32,
    reference: u32,
}

#[repr(C)]
struct VkPipelineDepthStencilStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    depthTestEnable: VkBool32,
    depthWriteEnable: VkBool32,
    depthCompareOp: u32,
    depthBoundsTestEnable: VkBool32,
    stencilTestEnable: VkBool32,
    front: VkStencilOpState,
    back: VkStencilOpState,
    minDepthBounds: f32,
    maxDepthBounds: f32,
}

#[repr(C)]
struct VkPipelineColorBlendAttachmentState {
    blendEnable: VkBool32,
    srcColorBlendFactor: u32,
    dstColorBlendFactor: u32,
    colorBlendOp: u32,
    srcAlphaBlendFactor: u32,
    dstAlphaBlendFactor: u32,
    alphaBlendOp: u32,
    colorWriteMask: VkFlags,
}

#[repr(C)]
struct VkPipelineColorBlendStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    logicOpEnable: VkBool32,
    logicOp: u32,
    attachmentCount: u32,
    pAttachments: *const VkPipelineColorBlendAttachmentState,
    blendConstants: [f32; 4],
}

#[repr(C)]
struct VkPipelineDynamicStateCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    dynamicStateCount: u32,
    pDynamicStates: *const u32,
}

#[repr(C)]
struct VkGraphicsPipelineCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    stageCount: u32,
    pStages: *const VkPipelineShaderStageCreateInfo,
    pVertexInputState: *const VkPipelineVertexInputStateCreateInfo,
    pInputAssemblyState: *const VkPipelineInputAssemblyStateCreateInfo,
    pTessellationState: *const c_void,
    pViewportState: *const VkPipelineViewportStateCreateInfo,
    pRasterizationState: *const VkPipelineRasterizationStateCreateInfo,
    pMultisampleState: *const VkPipelineMultisampleStateCreateInfo,
    pDepthStencilState: *const VkPipelineDepthStencilStateCreateInfo,
    pColorBlendState: *const VkPipelineColorBlendStateCreateInfo,
    pDynamicState: *const VkPipelineDynamicStateCreateInfo,
    layout: VkPipelineLayout,
    renderPass: VkRenderPass,
    subpass: u32,
    basePipelineHandle: VkPipeline,
    basePipelineIndex: i32,
}

#[repr(C)]
struct VkRenderPassBeginInfo {
    sType: u32,
    pNext: *const c_void,
    renderPass: VkRenderPass,
    framebuffer: VkFramebuffer,
    renderArea: VkRect2D,
    clearValueCount: u32,
    pClearValues: *const [f32; 4],
}

#[repr(C)]
struct VkImageMemoryBarrier {
    sType: u32,
    pNext: *const c_void,
    srcAccessMask: VkFlags,
    dstAccessMask: VkFlags,
    oldLayout: u32,
    newLayout: u32,
    srcQueueFamilyIndex: u32,
    dstQueueFamilyIndex: u32,
    image: VkImage,
    subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
struct VkImageSubresourceLayers {
    aspectMask: VkFlags,
    mipLevel: u32,
    baseArrayLayer: u32,
    layerCount: u32,
}

#[repr(C)]
struct VkPipelineCacheCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    initialDataSize: usize,
    pInitialData: *const c_void,
}

#[repr(C)]
struct VkSemaphoreCreateInfo {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
}

#[repr(C)]
struct VkPushConstantRange {
    stageFlags: VkFlags,
    offset: u32,
    size: u32,
}

#[repr(C)]
struct VkImageBlit {
    srcSubresource: VkImageSubresourceLayers,
    srcOffsets: [[i32; 3]; 2],
    dstSubresource: VkImageSubresourceLayers,
    dstOffsets: [[i32; 3]; 2],
}

#[repr(C)]
struct VkAndroidSurfaceCreateInfoKHR {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    window: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkSurfaceCapabilitiesKHR {
    minImageCount: u32,
    maxImageCount: u32,
    currentExtent: [u32; 2],
    minImageExtent: [u32; 2],
    maxImageExtent: [u32; 2],
    maxImageArrayLayers: u32,
    supportedTransforms: u32,
    currentTransform: u32,
    supportedCompositeAlpha: u32,
    supportedUsageFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkSurfaceFormatKHR {
    format: u32,
    colorSpace: u32,
}

#[repr(C)]
struct VkSwapchainCreateInfoKHR {
    sType: u32,
    pNext: *const c_void,
    flags: VkFlags,
    surface: VkSurfaceKHR,
    minImageCount: u32,
    imageFormat: u32,
    imageColorSpace: u32,
    imageExtent: [u32; 2],
    imageArrayLayers: u32,
    imageUsage: VkFlags,
    imageSharingMode: u32,
    queueFamilyIndexCount: u32,
    pQueueFamilyIndices: *const u32,
    preTransform: u32,
    compositeAlpha: u32,
    presentMode: u32,
    clipped: VkBool32,
    oldSwapchain: VkSwapchainKHR,
}

#[repr(C)]
struct VkPresentInfoKHR {
    sType: u32,
    pNext: *const c_void,
    waitSemaphoreCount: u32,
    pWaitSemaphores: *const VkSemaphore,
    swapchainCount: u32,
    pSwapchains: *const VkSwapchainKHR,
    pImageIndices: *const u32,
    pResults: *mut VkResult,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PresentPushConstants {
    dst_rect: [f32; 4],
    flags: u32,
    pad: [u32; 3],
}

#[repr(C)]
struct VkBufferImageCopy {
    bufferOffset: VkDeviceSize,
    bufferRowLength: u32,
    bufferImageHeight: u32,
    imageSubresource: VkImageSubresourceLayers,
    imageOffset: [i32; 3],
    imageExtent: VkExtent3D,
}

// ── Function pointer types ────────────────────────────────────────────────────────────────

type PFN_vkGetInstanceProcAddr = unsafe extern "system" fn(VkInstance, *const c_char) -> *const c_void;
type PFN_vkCreateInstance = unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
type PFN_vkDestroyInstance = unsafe extern "system" fn(VkInstance, *const c_void);
type PFN_vkEnumeratePhysicalDevices = unsafe extern "system" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
type PFN_vkGetPhysicalDeviceProperties = unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties);
type PFN_vkGetPhysicalDeviceQueueFamilyProperties = unsafe extern "system" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
type PFN_vkGetPhysicalDeviceMemoryProperties = unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
type PFN_vkCreateDevice = unsafe extern "system" fn(VkPhysicalDevice, *const VkDeviceCreateInfo, *const c_void, *mut VkDevice) -> VkResult;
type PFN_vkDestroyDevice = unsafe extern "system" fn(VkDevice, *const c_void);
type PFN_vkGetDeviceQueue = unsafe extern "system" fn(VkDevice, u32, u32, *mut VkQueue);
type PFN_vkDeviceWaitIdle = unsafe extern "system" fn(VkDevice) -> VkResult;
type PFN_vkCreateCommandPool = unsafe extern "system" fn(VkDevice, *const VkCommandPoolCreateInfo, *const c_void, *mut VkCommandPool) -> VkResult;
type PFN_vkDestroyCommandPool = unsafe extern "system" fn(VkDevice, VkCommandPool, *const c_void);
type PFN_vkAllocateCommandBuffers = unsafe extern "system" fn(VkDevice, *const VkCommandBufferAllocateInfo, *mut VkCommandBuffer) -> VkResult;
type PFN_vkResetCommandBuffer = unsafe extern "system" fn(VkCommandBuffer, VkFlags) -> VkResult;
type PFN_vkBeginCommandBuffer = unsafe extern "system" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
type PFN_vkEndCommandBuffer = unsafe extern "system" fn(VkCommandBuffer) -> VkResult;
type PFN_vkQueueSubmit = unsafe extern "system" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult;
type PFN_vkCreateFence = unsafe extern "system" fn(VkDevice, *const VkFenceCreateInfo, *const c_void, *mut VkFence) -> VkResult;
type PFN_vkDestroyFence = unsafe extern "system" fn(VkDevice, VkFence, *const c_void);
type PFN_vkWaitForFences = unsafe extern "system" fn(VkDevice, u32, *const VkFence, VkBool32, u64) -> VkResult;
type PFN_vkResetFences = unsafe extern "system" fn(VkDevice, u32, *const VkFence) -> VkResult;
type PFN_vkCreateBuffer = unsafe extern "system" fn(VkDevice, *const VkBufferCreateInfo, *const c_void, *mut VkBuffer) -> VkResult;
type PFN_vkDestroyBuffer = unsafe extern "system" fn(VkDevice, VkBuffer, *const c_void);
type PFN_vkGetBufferMemoryRequirements = unsafe extern "system" fn(VkDevice, VkBuffer, *mut VkMemoryRequirements);
type PFN_vkBindBufferMemory = unsafe extern "system" fn(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize) -> VkResult;
type PFN_vkCreateImage = unsafe extern "system" fn(VkDevice, *const VkImageCreateInfo, *const c_void, *mut VkImage) -> VkResult;
type PFN_vkDestroyImage = unsafe extern "system" fn(VkDevice, VkImage, *const c_void);
type PFN_vkGetImageMemoryRequirements = unsafe extern "system" fn(VkDevice, VkImage, *mut VkMemoryRequirements);
type PFN_vkBindImageMemory = unsafe extern "system" fn(VkDevice, VkImage, VkDeviceMemory, VkDeviceSize) -> VkResult;
type PFN_vkAllocateMemory = unsafe extern "system" fn(VkDevice, *const VkMemoryAllocateInfo, *const c_void, *mut VkDeviceMemory) -> VkResult;
type PFN_vkFreeMemory = unsafe extern "system" fn(VkDevice, VkDeviceMemory, *const c_void);
type PFN_vkMapMemory = unsafe extern "system" fn(VkDevice, VkDeviceMemory, VkDeviceSize, VkDeviceSize, VkFlags, *mut *mut c_void) -> VkResult;
type PFN_vkUnmapMemory = unsafe extern "system" fn(VkDevice, VkDeviceMemory);
type PFN_vkCreateImageView = unsafe extern "system" fn(VkDevice, *const VkImageViewCreateInfo, *const c_void, *mut VkImageView) -> VkResult;
type PFN_vkDestroyImageView = unsafe extern "system" fn(VkDevice, VkImageView, *const c_void);
type PFN_vkCreateSampler = unsafe extern "system" fn(VkDevice, *const VkSamplerCreateInfo, *const c_void, *mut VkSampler) -> VkResult;
type PFN_vkDestroySampler = unsafe extern "system" fn(VkDevice, VkSampler, *const c_void);
type PFN_vkCreateShaderModule = unsafe extern "system" fn(VkDevice, *const VkShaderModuleCreateInfo, *const c_void, *mut VkShaderModule) -> VkResult;
type PFN_vkDestroyShaderModule = unsafe extern "system" fn(VkDevice, VkShaderModule, *const c_void);
type PFN_vkCreateDescriptorSetLayout = unsafe extern "system" fn(VkDevice, *const VkDescriptorSetLayoutCreateInfo, *const c_void, *mut VkDescriptorSetLayout) -> VkResult;
type PFN_vkDestroyDescriptorSetLayout = unsafe extern "system" fn(VkDevice, VkDescriptorSetLayout, *const c_void);
type PFN_vkCreateDescriptorPool = unsafe extern "system" fn(VkDevice, *const VkDescriptorPoolCreateInfo, *const c_void, *mut VkDescriptorPool) -> VkResult;
type PFN_vkDestroyDescriptorPool = unsafe extern "system" fn(VkDevice, VkDescriptorPool, *const c_void);
type PFN_vkResetDescriptorPool = unsafe extern "system" fn(VkDevice, VkDescriptorPool, VkFlags) -> VkResult;
type PFN_vkAllocateDescriptorSets = unsafe extern "system" fn(VkDevice, *const VkDescriptorSetAllocateInfo, *mut VkDescriptorSet) -> VkResult;
type PFN_vkUpdateDescriptorSets = unsafe extern "system" fn(VkDevice, u32, *const VkWriteDescriptorSet, u32, *const c_void);
type PFN_vkCreatePipelineLayout = unsafe extern "system" fn(VkDevice, *const VkPipelineLayoutCreateInfo, *const c_void, *mut VkPipelineLayout) -> VkResult;
type PFN_vkDestroyPipelineLayout = unsafe extern "system" fn(VkDevice, VkPipelineLayout, *const c_void);
type PFN_vkCreateRenderPass = unsafe extern "system" fn(VkDevice, *const VkRenderPassCreateInfo, *const c_void, *mut VkRenderPass) -> VkResult;
type PFN_vkDestroyRenderPass = unsafe extern "system" fn(VkDevice, VkRenderPass, *const c_void);
type PFN_vkCreateFramebuffer = unsafe extern "system" fn(VkDevice, *const VkFramebufferCreateInfo, *const c_void, *mut VkFramebuffer) -> VkResult;
type PFN_vkDestroyFramebuffer = unsafe extern "system" fn(VkDevice, VkFramebuffer, *const c_void);
type PFN_vkCreateGraphicsPipelines = unsafe extern "system" fn(VkDevice, u64, u32, *const VkGraphicsPipelineCreateInfo, *const c_void, *mut VkPipeline) -> VkResult;
type PFN_vkDestroyPipeline = unsafe extern "system" fn(VkDevice, VkPipeline, *const c_void);
type PFN_vkCmdPipelineBarrier = unsafe extern "system" fn(VkCommandBuffer, VkFlags, VkFlags, VkFlags, u32, *const c_void, u32, *const c_void, u32, *const VkImageMemoryBarrier);
type PFN_vkCmdCopyBufferToImage = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkImage, u32, u32, *const VkBufferImageCopy);
type PFN_vkCmdCopyImageToBuffer = unsafe extern "system" fn(VkCommandBuffer, VkImage, u32, VkBuffer, u32, *const VkBufferImageCopy);
type PFN_vkCmdClearColorImage = unsafe extern "system" fn(VkCommandBuffer, VkImage, u32, *const [f32; 4], u32, *const VkImageSubresourceRange);
type PFN_vkCmdClearDepthStencilImage = unsafe extern "system" fn(VkCommandBuffer, VkImage, u32, *const [f32; 2], u32, *const VkImageSubresourceRange);
type PFN_vkCmdBeginRenderPass = unsafe extern "system" fn(VkCommandBuffer, *const VkRenderPassBeginInfo, u32);
type PFN_vkCmdEndRenderPass = unsafe extern "system" fn(VkCommandBuffer);
type PFN_vkCmdBindPipeline = unsafe extern "system" fn(VkCommandBuffer, u32, VkPipeline);
type PFN_vkCmdSetViewport = unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkViewport);
type PFN_vkCmdSetScissor = unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkRect2D);
type PFN_vkCmdBindDescriptorSets = unsafe extern "system" fn(VkCommandBuffer, u32, VkPipelineLayout, u32, u32, *const VkDescriptorSet, u32, *const u32);
type PFN_vkCmdBindVertexBuffers = unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkBuffer, *const VkDeviceSize);
type PFN_vkCmdDraw = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32);

type PFN_vkCreatePipelineCache = unsafe extern "C" fn(VkDevice, *const VkPipelineCacheCreateInfo, *const c_void, *mut VkPipelineCache) -> VkResult;
type PFN_vkDestroyPipelineCache = unsafe extern "C" fn(VkDevice, VkPipelineCache, *const c_void);
type PFN_vkGetPipelineCacheData = unsafe extern "C" fn(VkDevice, VkPipelineCache, *mut usize, *mut c_void) -> VkResult;
type PFN_vkCmdBlitImage = unsafe extern "C" fn(VkCommandBuffer, VkImage, u32, VkImage, u32, u32, *const VkImageBlit, u32);
type PFN_vkCmdPushConstants = unsafe extern "C" fn(VkCommandBuffer, VkPipelineLayout, VkFlags, u32, u32, *const c_void);
type PFN_vkCreateSemaphore = unsafe extern "C" fn(VkDevice, *const VkSemaphoreCreateInfo, *const c_void, *mut VkSemaphore) -> VkResult;
type PFN_vkDestroySemaphore = unsafe extern "C" fn(VkDevice, VkSemaphore, *const c_void);
type PFN_vkCreateAndroidSurfaceKHR = unsafe extern "C" fn(VkInstance, *const VkAndroidSurfaceCreateInfoKHR, *const c_void, *mut VkSurfaceKHR) -> VkResult;
type PFN_vkDestroySurfaceKHR = unsafe extern "C" fn(VkInstance, VkSurfaceKHR, *const c_void);
type PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR = unsafe extern "C" fn(VkPhysicalDevice, VkSurfaceKHR, *mut VkSurfaceCapabilitiesKHR) -> VkResult;
type PFN_vkGetPhysicalDeviceSurfaceFormatsKHR = unsafe extern "C" fn(VkPhysicalDevice, VkSurfaceKHR, *mut u32, *mut VkSurfaceFormatKHR) -> VkResult;
type PFN_vkCreateSwapchainKHR = unsafe extern "C" fn(VkDevice, *const VkSwapchainCreateInfoKHR, *const c_void, *mut VkSwapchainKHR) -> VkResult;
type PFN_vkDestroySwapchainKHR = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void);
type PFN_vkGetSwapchainImagesKHR = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut u32, *mut VkImage) -> VkResult;
type PFN_vkAcquireNextImageKHR = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u64, VkSemaphore, VkFence, *mut u32) -> VkResult;
type PFN_vkQueuePresentKHR = unsafe extern "C" fn(VkQueue, *const VkPresentInfoKHR) -> VkResult;

struct VkFns {
    create_pipeline_cache: PFN_vkCreatePipelineCache,
    destroy_pipeline_cache: PFN_vkDestroyPipelineCache,
    get_pipeline_cache_data: PFN_vkGetPipelineCacheData,
    cmd_blit_image: PFN_vkCmdBlitImage,
    cmd_push_constants: PFN_vkCmdPushConstants,
    create_semaphore: PFN_vkCreateSemaphore,
    destroy_semaphore: PFN_vkDestroySemaphore,
    create_android_surface_khr: Option<PFN_vkCreateAndroidSurfaceKHR>,
    destroy_surface_khr: Option<PFN_vkDestroySurfaceKHR>,
    get_surface_caps_khr: Option<PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR>,
    get_surface_formats_khr: Option<PFN_vkGetPhysicalDeviceSurfaceFormatsKHR>,
    create_swapchain_khr: Option<PFN_vkCreateSwapchainKHR>,
    destroy_swapchain_khr: Option<PFN_vkDestroySwapchainKHR>,
    get_swapchain_images_khr: Option<PFN_vkGetSwapchainImagesKHR>,
    acquire_next_image_khr: Option<PFN_vkAcquireNextImageKHR>,
    queue_present_khr: Option<PFN_vkQueuePresentKHR>,
    destroy_instance: PFN_vkDestroyInstance,
    enumerate_physical_devices: PFN_vkEnumeratePhysicalDevices,
    get_physical_device_properties: PFN_vkGetPhysicalDeviceProperties,
    get_physical_device_queue_family_properties: PFN_vkGetPhysicalDeviceQueueFamilyProperties,
    get_physical_device_memory_properties: PFN_vkGetPhysicalDeviceMemoryProperties,
    create_device: PFN_vkCreateDevice,
    destroy_device: PFN_vkDestroyDevice,
    get_device_queue: PFN_vkGetDeviceQueue,
    device_wait_idle: PFN_vkDeviceWaitIdle,
    create_command_pool: PFN_vkCreateCommandPool,
    destroy_command_pool: PFN_vkDestroyCommandPool,
    allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    reset_command_buffer: PFN_vkResetCommandBuffer,
    begin_command_buffer: PFN_vkBeginCommandBuffer,
    end_command_buffer: PFN_vkEndCommandBuffer,
    queue_submit: PFN_vkQueueSubmit,
    create_fence: PFN_vkCreateFence,
    destroy_fence: PFN_vkDestroyFence,
    wait_for_fences: PFN_vkWaitForFences,
    reset_fences: PFN_vkResetFences,
    create_buffer: PFN_vkCreateBuffer,
    destroy_buffer: PFN_vkDestroyBuffer,
    get_buffer_memory_requirements: PFN_vkGetBufferMemoryRequirements,
    bind_buffer_memory: PFN_vkBindBufferMemory,
    create_image: PFN_vkCreateImage,
    destroy_image: PFN_vkDestroyImage,
    get_image_memory_requirements: PFN_vkGetImageMemoryRequirements,
    bind_image_memory: PFN_vkBindImageMemory,
    allocate_memory: PFN_vkAllocateMemory,
    free_memory: PFN_vkFreeMemory,
    map_memory: PFN_vkMapMemory,
    unmap_memory: PFN_vkUnmapMemory,
    create_image_view: PFN_vkCreateImageView,
    destroy_image_view: PFN_vkDestroyImageView,
    create_sampler: PFN_vkCreateSampler,
    destroy_sampler: PFN_vkDestroySampler,
    create_shader_module: PFN_vkCreateShaderModule,
    destroy_shader_module: PFN_vkDestroyShaderModule,
    create_descriptor_set_layout: PFN_vkCreateDescriptorSetLayout,
    destroy_descriptor_set_layout: PFN_vkDestroyDescriptorSetLayout,
    create_descriptor_pool: PFN_vkCreateDescriptorPool,
    destroy_descriptor_pool: PFN_vkDestroyDescriptorPool,
    reset_descriptor_pool: PFN_vkResetDescriptorPool,
    allocate_descriptor_sets: PFN_vkAllocateDescriptorSets,
    update_descriptor_sets: PFN_vkUpdateDescriptorSets,
    create_pipeline_layout: PFN_vkCreatePipelineLayout,
    destroy_pipeline_layout: PFN_vkDestroyPipelineLayout,
    create_render_pass: PFN_vkCreateRenderPass,
    destroy_render_pass: PFN_vkDestroyRenderPass,
    create_framebuffer: PFN_vkCreateFramebuffer,
    destroy_framebuffer: PFN_vkDestroyFramebuffer,
    create_graphics_pipelines: PFN_vkCreateGraphicsPipelines,
    destroy_pipeline: PFN_vkDestroyPipeline,
    cmd_pipeline_barrier: PFN_vkCmdPipelineBarrier,
    cmd_copy_buffer_to_image: PFN_vkCmdCopyBufferToImage,
    cmd_copy_image_to_buffer: PFN_vkCmdCopyImageToBuffer,
    cmd_clear_color_image: PFN_vkCmdClearColorImage,
    cmd_clear_depth_stencil_image: PFN_vkCmdClearDepthStencilImage,
    cmd_begin_render_pass: PFN_vkCmdBeginRenderPass,
    cmd_end_render_pass: PFN_vkCmdEndRenderPass,
    cmd_bind_pipeline: PFN_vkCmdBindPipeline,
    cmd_set_viewport: PFN_vkCmdSetViewport,
    cmd_set_scissor: PFN_vkCmdSetScissor,
    cmd_bind_descriptor_sets: PFN_vkCmdBindDescriptorSets,
    cmd_bind_vertex_buffers: PFN_vkCmdBindVertexBuffers,
    cmd_draw: PFN_vkCmdDraw,
}

macro_rules! load_vk_fn {
    ($get_proc:expr, $inst:expr, $name:literal, $ty:ty) => {{
        let cname = CString::new($name).unwrap();
        let p = unsafe { ($get_proc)($inst, cname.as_ptr()) };
        if p.is_null() {
            return Err(format!("Missing Vulkan symbol: {}", $name));
        }
        unsafe { std::mem::transmute::<*const c_void, $ty>(p) }
    }};
}

// ── GPU Shader Data Structures ────────────────────────────────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPicaVertex {
    pub pos: [f32; 4],
    pub color: [f32; 4],
    pub tc0: [f32; 4],
    pub tc12: [f32; 4],
}

impl VkPicaVertex {
    #[inline]
    pub fn from_output(v: &OutputVertex) -> Self {
        Self {
            pos: v.pos,
            color: v.color,
            tc0: [v.tc0[0], v.tc0[1], v.tc0_w, 0.0],
            tc12: [v.tc1[0], v.tc1[1], v.tc2[0], v.tc2[1]],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPicaUbo {
    pub stage_cfg: [[u32; 4]; 6],
    pub stage_const: [[f32; 4]; 6],
    pub buf_init: [f32; 4],
    pub flags: [u32; 4],
    pub depth_params: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VkPipelineKey {
    pub cull_mode: u32,
    pub depth_test_en: bool,
    pub depth_write_en: bool,
    pub depth_func: u32,
    pub w_buffering: bool,
    pub blend_en: bool,
    pub blend_reg: u32,
    pub blend_const: u32,
    pub color_mask: u32,
}

impl VkPipelineKey {
    pub fn to_hex(&self) -> String {
        let flags = (u32::from(self.depth_test_en))
            | (u32::from(self.depth_write_en) << 1)
            | (u32::from(self.w_buffering) << 2)
            | (u32::from(self.blend_en) << 3);
        format!(
            "{:02x}:{:02x}:{:02x}:{:08x}:{:08x}:{:02x}",
            self.cull_mode & 0xFF,
            flags,
            self.depth_func & 0xFF,
            self.blend_reg,
            self.blend_const,
            self.color_mask & 0xFF
        )
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        let parts: Vec<&str> = s.trim().split(':').collect();
        if parts.len() != 6 {
            return None;
        }
        let cull_mode = u32::from_str_radix(parts[0], 16).ok()?;
        let flags = u32::from_str_radix(parts[1], 16).ok()?;
        let depth_func = u32::from_str_radix(parts[2], 16).ok()?;
        let blend_reg = u32::from_str_radix(parts[3], 16).ok()?;
        let blend_const = u32::from_str_radix(parts[4], 16).ok()?;
        let color_mask = u32::from_str_radix(parts[5], 16).ok()?;
        Some(Self {
            cull_mode,
            depth_test_en: (flags & 1) != 0,
            depth_write_en: (flags & 2) != 0,
            depth_func,
            w_buffering: (flags & 4) != 0,
            blend_en: (flags & 8) != 0,
            blend_reg,
            blend_const,
            color_mask,
        })
    }
}

pub struct VkDrawBatch<'a> {
    pub fb_vaddr: u32,
    pub depth_vaddr: u32,
    pub fb_w: u32,
    pub fb_h: u32,
    pub fb_fmt: u32,
    pub vp_x: f32,
    pub vp_y: f32,
    pub half_x: f32,
    pub half_y: f32,
    pub scissor_mode: u32,
    pub scissor_rect: [i32; 4], // min_x, min_y, max_x, max_y
    pub pipeline_key: VkPipelineKey,
    pub ubo: VkPicaUbo,
    pub tex_keys: [Option<(u32, u32, u32, u32, u64)>; 3],
    pub tex_rgba: [Option<std::sync::Arc<Vec<u8>>>; 3],
    pub vertices: &'a [VkPicaVertex],
}

struct VkBlitScratch {
    width: u32,
    height: u32,
    img: VkImage,
    mem: VkDeviceMemory,
}

struct VkDisplaySlot {
    width: u32,
    height: u32,
    img: VkImage,
    mem: VkDeviceMemory,
    view: VkImageView,
    from_gpu_rt: bool,
    flip_v: bool,
    valid: bool,
}

struct VkDisplaySwapchain {
    native_window: *mut c_void,
    surface: VkSurfaceKHR,
    swapchain: VkSwapchainKHR,
    format: u32,
    extent: [u32; 2],
    render_pass: VkRenderPass,
    pipeline: VkPipeline,
    images: Vec<VkImage>,
    views: Vec<VkImageView>,
    framebuffers: Vec<VkFramebuffer>,
    img_avail_sem: VkSemaphore,
    render_done_sem: VkSemaphore,
    fence: VkFence,
    cmd_buf: VkCommandBuffer,
    desc_pool: VkDescriptorPool,
    desc_set: VkDescriptorSet,
    vtx_buf: VkBuffer,
    vtx_mem: VkDeviceMemory,
    vtx_ptr: *mut u8,
    needs_recreate: bool,
}

struct VkRenderTarget {
    width: u32,
    height: u32,
    scale: u32,
    phys_w: u32,
    phys_h: u32,
    fb_fmt: u32,
    depth_vaddr: u32,
    color_img: VkImage,
    color_mem: VkDeviceMemory,
    color_view: VkImageView,
    depth_img: VkImage,
    depth_mem: VkDeviceMemory,
    depth_view: VkImageView,
    framebuffer: VkFramebuffer,
    color_layout: u32,
    depth_layout: u32,
    dirty: bool,
}

struct VkCachedTexture {
    fingerprint: u64,
    width: u32,
    height: u32,
    img: VkImage,
    mem: VkDeviceMemory,
    view: VkImageView,
}

#[derive(Debug, Clone)]
pub struct VkDeviceSummary {
    pub device_name: String,
    pub api_version: String,
    pub driver_label: String,
    pub used_custom_driver: bool,
}

/// Real Pure-Rust Vulkan 1.1 hardware renderer for PICA200 3D batches.
pub struct VulkanPicaBackend {
    _lib: Library,
    fns: VkFns,
    instance: VkInstance,
    _phys: VkPhysicalDevice,
    device: VkDevice,
    queue: VkQueue,
    mem_props: VkPhysicalDeviceMemoryProperties,
    cmd_pool: VkCommandPool,
    cmd_buf: VkCommandBuffer,
    fence: VkFence,
    render_pass: VkRenderPass,
    desc_layout: VkDescriptorSetLayout,
    desc_pool: VkDescriptorPool,
    pipe_layout: VkPipelineLayout,
    vert_mod: VkShaderModule,
    frag_mod: VkShaderModule,
    frag_wbuf_mod: VkShaderModule,
    sampler_nearest: VkSampler,
    sampler_linear: VkSampler,
    dummy_tex: VkCachedTexture,
    // Persistent mapped ring buffers (vertex + UBO + texture upload/readback)
    vtx_buf: VkBuffer,
    vtx_mem: VkDeviceMemory,
    vtx_ptr: *mut u8,
    vtx_cap: usize,
    vtx_cursor: usize,
    ubo_buf: VkBuffer,
    ubo_mem: VkDeviceMemory,
    ubo_ptr: *mut u8,
    ubo_cap: usize,
    ubo_cursor: usize,
    staging_buf: VkBuffer,
    staging_mem: VkDeviceMemory,
    staging_ptr: *mut u8,
    staging_cap: usize,
    staging_cursor: usize,
    desc_used: u32,
    cmd_recording: bool,
    active_rp_fb: Option<u32>,
    // Caches
    pipelines: HashMap<VkPipelineKey, VkPipeline>,
    targets: HashMap<u32, VkRenderTarget>,
    textures: HashMap<(u32, u32, u32, u32), VkCachedTexture>,
    res_scale: u32,
    wsi_enabled: bool,
    pipeline_cache: VkPipelineCache,
    pipeline_cache_dir: PathBuf,
    present_vert_mod: VkShaderModule,
    present_frag_mod: VkShaderModule,
    present_desc_layout: VkDescriptorSetLayout,
    present_pipe_layout: VkPipelineLayout,
    present_desc_pool: VkDescriptorPool,
    blit_scratch: Option<VkBlitScratch>,
    display_slots: [Option<VkDisplaySlot>; 2],
    swapchains: [Option<VkDisplaySwapchain>; 2],
    pub summary: VkDeviceSummary,
    pub gpu_draws: u64,
    pub gpu_readbacks: u64,
    pub gpu_direct_presents: u64,
}

// Vulkan handles are exclusively accessed under `PureRust3dsCore`'s single-owner mutex.
unsafe impl Send for VulkanPicaBackend {}

/// Probe available Vulkan GPU/driver (without holding a live backend) for Settings UI telemetry.
pub fn probe_vulkan_summary(custom_driver: Option<&Path>, cache_dir: &Path) -> Option<VkDeviceSummary> {
    VulkanPicaBackend::try_init(custom_driver, cache_dir)
        .ok()
        .map(|b| b.summary.clone())
}

impl VulkanPicaBackend {
    /// Initialize Vulkan 1.1 on either a user-selected custom driver (`.zip`/`.so`) or system `libvulkan`.
    pub fn try_init(custom_driver: Option<&Path>, cache_dir: &Path) -> Result<Self, String> {
        if let Some(drv_path) = custom_driver.filter(|p| !p.as_os_str().is_empty()) {
            if let Ok((so_path, meta_label)) = prepare_custom_driver_so(drv_path, cache_dir) {
                if let Ok(backend) = Self::init_from_library(&so_path, &meta_label, true, cache_dir) {
                    return Ok(backend);
                }
            }
        }
        #[cfg(target_os = "windows")]
        let sys_lib = Path::new("vulkan-1.dll");
        #[cfg(target_os = "macos")]
        let sys_lib = Path::new("libMoltenVK.dylib");
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let sys_lib = Path::new("libvulkan.so");

        Self::init_from_library(sys_lib, "System Vulkan", false, cache_dir)
    }

    fn init_from_library(lib_path: &Path, driver_label: &str, is_custom: bool, cache_dir: &Path) -> Result<Self, String> {
        let lib = unsafe { Library::new(lib_path) }
            .map_err(|e| format!("dlopen {} failed: {e}", lib_path.display()))?;

        let get_proc: PFN_vkGetInstanceProcAddr = unsafe {
            lib.get::<PFN_vkGetInstanceProcAddr>(b"vkGetInstanceProcAddr\0")
                .or_else(|_| lib.get::<PFN_vkGetInstanceProcAddr>(b"vk_icdGetInstanceProcAddr\0"))
                .map(|s| *s)
                .map_err(|e| format!("vkGetInstanceProcAddr not found: {e}"))?
        };

        let create_instance: PFN_vkCreateInstance =
            load_vk_fn!(get_proc, ptr::null_mut(), "vkCreateInstance", PFN_vkCreateInstance);

        let app_name = CString::new("CalamansiRS-3DS").unwrap();
        let eng_name = CString::new("PICA200-VK").unwrap();
        let app_info = VkApplicationInfo {
            sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            pNext: ptr::null(),
            pApplicationName: app_name.as_ptr(),
            applicationVersion: 1,
            pEngineName: eng_name.as_ptr(),
            engineVersion: 1,
            apiVersion: VK_API_VERSION_1_1,
        };
        let ext_surface = CString::new("VK_KHR_surface").unwrap();
        let ext_android = CString::new("VK_KHR_android_surface").unwrap();
        let wsi_exts = [ext_surface.as_ptr(), ext_android.as_ptr()];
        let mut instance: VkInstance = ptr::null_mut();
        #[allow(unused_mut)]
        let mut wsi_enabled = false;
        #[cfg(target_os = "android")]
        {
            let inst_wsi = VkInstanceCreateInfo {
                sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                pApplicationInfo: &app_info,
                enabledLayerCount: 0,
                ppEnabledLayerNames: ptr::null(),
                enabledExtensionCount: wsi_exts.len() as u32,
                ppEnabledExtensionNames: wsi_exts.as_ptr(),
            };
            if unsafe { create_instance(&inst_wsi, ptr::null(), &mut instance) } == VK_SUCCESS && !instance.is_null() {
                wsi_enabled = true;
            }
        }
        let _ = &wsi_exts;
        if instance.is_null() {
            let inst_ci = VkInstanceCreateInfo {
                sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                pApplicationInfo: &app_info,
                enabledLayerCount: 0,
                ppEnabledLayerNames: ptr::null(),
                enabledExtensionCount: 0,
                ppEnabledExtensionNames: ptr::null(),
            };
            let rc = unsafe { create_instance(&inst_ci, ptr::null(), &mut instance) };
            if rc != VK_SUCCESS || instance.is_null() {
                return Err(format!("vkCreateInstance failed ({rc})"));
            }
        }

        macro_rules! load_opt_vk_fn {
            ($name:literal, $ty:ty) => {{
                let cname = CString::new($name).unwrap();
                let p = unsafe { get_proc(instance, cname.as_ptr()) };
                if p.is_null() {
                    None
                } else {
                    Some(unsafe { std::mem::transmute::<*const c_void, $ty>(p) })
                }
            }};
        }

        let fns = VkFns {
            create_pipeline_cache: load_vk_fn!(get_proc, instance, "vkCreatePipelineCache", PFN_vkCreatePipelineCache),
            destroy_pipeline_cache: load_vk_fn!(get_proc, instance, "vkDestroyPipelineCache", PFN_vkDestroyPipelineCache),
            get_pipeline_cache_data: load_vk_fn!(get_proc, instance, "vkGetPipelineCacheData", PFN_vkGetPipelineCacheData),
            cmd_blit_image: load_vk_fn!(get_proc, instance, "vkCmdBlitImage", PFN_vkCmdBlitImage),
            cmd_push_constants: load_vk_fn!(get_proc, instance, "vkCmdPushConstants", PFN_vkCmdPushConstants),
            create_semaphore: load_vk_fn!(get_proc, instance, "vkCreateSemaphore", PFN_vkCreateSemaphore),
            destroy_semaphore: load_vk_fn!(get_proc, instance, "vkDestroySemaphore", PFN_vkDestroySemaphore),
            create_android_surface_khr: if wsi_enabled { load_opt_vk_fn!("vkCreateAndroidSurfaceKHR", PFN_vkCreateAndroidSurfaceKHR) } else { None },
            destroy_surface_khr: if wsi_enabled { load_opt_vk_fn!("vkDestroySurfaceKHR", PFN_vkDestroySurfaceKHR) } else { None },
            get_surface_caps_khr: if wsi_enabled { load_opt_vk_fn!("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR) } else { None },
            get_surface_formats_khr: if wsi_enabled { load_opt_vk_fn!("vkGetPhysicalDeviceSurfaceFormatsKHR", PFN_vkGetPhysicalDeviceSurfaceFormatsKHR) } else { None },
            create_swapchain_khr: if wsi_enabled { load_opt_vk_fn!("vkCreateSwapchainKHR", PFN_vkCreateSwapchainKHR) } else { None },
            destroy_swapchain_khr: if wsi_enabled { load_opt_vk_fn!("vkDestroySwapchainKHR", PFN_vkDestroySwapchainKHR) } else { None },
            get_swapchain_images_khr: if wsi_enabled { load_opt_vk_fn!("vkGetSwapchainImagesKHR", PFN_vkGetSwapchainImagesKHR) } else { None },
            acquire_next_image_khr: if wsi_enabled { load_opt_vk_fn!("vkAcquireNextImageKHR", PFN_vkAcquireNextImageKHR) } else { None },
            queue_present_khr: if wsi_enabled { load_opt_vk_fn!("vkQueuePresentKHR", PFN_vkQueuePresentKHR) } else { None },
            destroy_instance: load_vk_fn!(get_proc, instance, "vkDestroyInstance", PFN_vkDestroyInstance),
            enumerate_physical_devices: load_vk_fn!(get_proc, instance, "vkEnumeratePhysicalDevices", PFN_vkEnumeratePhysicalDevices),
            get_physical_device_properties: load_vk_fn!(get_proc, instance, "vkGetPhysicalDeviceProperties", PFN_vkGetPhysicalDeviceProperties),
            get_physical_device_queue_family_properties: load_vk_fn!(get_proc, instance, "vkGetPhysicalDeviceQueueFamilyProperties", PFN_vkGetPhysicalDeviceQueueFamilyProperties),
            get_physical_device_memory_properties: load_vk_fn!(get_proc, instance, "vkGetPhysicalDeviceMemoryProperties", PFN_vkGetPhysicalDeviceMemoryProperties),
            create_device: load_vk_fn!(get_proc, instance, "vkCreateDevice", PFN_vkCreateDevice),
            destroy_device: load_vk_fn!(get_proc, instance, "vkDestroyDevice", PFN_vkDestroyDevice),
            get_device_queue: load_vk_fn!(get_proc, instance, "vkGetDeviceQueue", PFN_vkGetDeviceQueue),
            device_wait_idle: load_vk_fn!(get_proc, instance, "vkDeviceWaitIdle", PFN_vkDeviceWaitIdle),
            create_command_pool: load_vk_fn!(get_proc, instance, "vkCreateCommandPool", PFN_vkCreateCommandPool),
            destroy_command_pool: load_vk_fn!(get_proc, instance, "vkDestroyCommandPool", PFN_vkDestroyCommandPool),
            allocate_command_buffers: load_vk_fn!(get_proc, instance, "vkAllocateCommandBuffers", PFN_vkAllocateCommandBuffers),
            reset_command_buffer: load_vk_fn!(get_proc, instance, "vkResetCommandBuffer", PFN_vkResetCommandBuffer),
            begin_command_buffer: load_vk_fn!(get_proc, instance, "vkBeginCommandBuffer", PFN_vkBeginCommandBuffer),
            end_command_buffer: load_vk_fn!(get_proc, instance, "vkEndCommandBuffer", PFN_vkEndCommandBuffer),
            queue_submit: load_vk_fn!(get_proc, instance, "vkQueueSubmit", PFN_vkQueueSubmit),
            create_fence: load_vk_fn!(get_proc, instance, "vkCreateFence", PFN_vkCreateFence),
            destroy_fence: load_vk_fn!(get_proc, instance, "vkDestroyFence", PFN_vkDestroyFence),
            wait_for_fences: load_vk_fn!(get_proc, instance, "vkWaitForFences", PFN_vkWaitForFences),
            reset_fences: load_vk_fn!(get_proc, instance, "vkResetFences", PFN_vkResetFences),
            create_buffer: load_vk_fn!(get_proc, instance, "vkCreateBuffer", PFN_vkCreateBuffer),
            destroy_buffer: load_vk_fn!(get_proc, instance, "vkDestroyBuffer", PFN_vkDestroyBuffer),
            get_buffer_memory_requirements: load_vk_fn!(get_proc, instance, "vkGetBufferMemoryRequirements", PFN_vkGetBufferMemoryRequirements),
            bind_buffer_memory: load_vk_fn!(get_proc, instance, "vkBindBufferMemory", PFN_vkBindBufferMemory),
            create_image: load_vk_fn!(get_proc, instance, "vkCreateImage", PFN_vkCreateImage),
            destroy_image: load_vk_fn!(get_proc, instance, "vkDestroyImage", PFN_vkDestroyImage),
            get_image_memory_requirements: load_vk_fn!(get_proc, instance, "vkGetImageMemoryRequirements", PFN_vkGetImageMemoryRequirements),
            bind_image_memory: load_vk_fn!(get_proc, instance, "vkBindImageMemory", PFN_vkBindImageMemory),
            allocate_memory: load_vk_fn!(get_proc, instance, "vkAllocateMemory", PFN_vkAllocateMemory),
            free_memory: load_vk_fn!(get_proc, instance, "vkFreeMemory", PFN_vkFreeMemory),
            map_memory: load_vk_fn!(get_proc, instance, "vkMapMemory", PFN_vkMapMemory),
            unmap_memory: load_vk_fn!(get_proc, instance, "vkUnmapMemory", PFN_vkUnmapMemory),
            create_image_view: load_vk_fn!(get_proc, instance, "vkCreateImageView", PFN_vkCreateImageView),
            destroy_image_view: load_vk_fn!(get_proc, instance, "vkDestroyImageView", PFN_vkDestroyImageView),
            create_sampler: load_vk_fn!(get_proc, instance, "vkCreateSampler", PFN_vkCreateSampler),
            destroy_sampler: load_vk_fn!(get_proc, instance, "vkDestroySampler", PFN_vkDestroySampler),
            create_shader_module: load_vk_fn!(get_proc, instance, "vkCreateShaderModule", PFN_vkCreateShaderModule),
            destroy_shader_module: load_vk_fn!(get_proc, instance, "vkDestroyShaderModule", PFN_vkDestroyShaderModule),
            create_descriptor_set_layout: load_vk_fn!(get_proc, instance, "vkCreateDescriptorSetLayout", PFN_vkCreateDescriptorSetLayout),
            destroy_descriptor_set_layout: load_vk_fn!(get_proc, instance, "vkDestroyDescriptorSetLayout", PFN_vkDestroyDescriptorSetLayout),
            create_descriptor_pool: load_vk_fn!(get_proc, instance, "vkCreateDescriptorPool", PFN_vkCreateDescriptorPool),
            destroy_descriptor_pool: load_vk_fn!(get_proc, instance, "vkDestroyDescriptorPool", PFN_vkDestroyDescriptorPool),
            reset_descriptor_pool: load_vk_fn!(get_proc, instance, "vkResetDescriptorPool", PFN_vkResetDescriptorPool),
            allocate_descriptor_sets: load_vk_fn!(get_proc, instance, "vkAllocateDescriptorSets", PFN_vkAllocateDescriptorSets),
            update_descriptor_sets: load_vk_fn!(get_proc, instance, "vkUpdateDescriptorSets", PFN_vkUpdateDescriptorSets),
            create_pipeline_layout: load_vk_fn!(get_proc, instance, "vkCreatePipelineLayout", PFN_vkCreatePipelineLayout),
            destroy_pipeline_layout: load_vk_fn!(get_proc, instance, "vkDestroyPipelineLayout", PFN_vkDestroyPipelineLayout),
            create_render_pass: load_vk_fn!(get_proc, instance, "vkCreateRenderPass", PFN_vkCreateRenderPass),
            destroy_render_pass: load_vk_fn!(get_proc, instance, "vkDestroyRenderPass", PFN_vkDestroyRenderPass),
            create_framebuffer: load_vk_fn!(get_proc, instance, "vkCreateFramebuffer", PFN_vkCreateFramebuffer),
            destroy_framebuffer: load_vk_fn!(get_proc, instance, "vkDestroyFramebuffer", PFN_vkDestroyFramebuffer),
            create_graphics_pipelines: load_vk_fn!(get_proc, instance, "vkCreateGraphicsPipelines", PFN_vkCreateGraphicsPipelines),
            destroy_pipeline: load_vk_fn!(get_proc, instance, "vkDestroyPipeline", PFN_vkDestroyPipeline),
            cmd_pipeline_barrier: load_vk_fn!(get_proc, instance, "vkCmdPipelineBarrier", PFN_vkCmdPipelineBarrier),
            cmd_copy_buffer_to_image: load_vk_fn!(get_proc, instance, "vkCmdCopyBufferToImage", PFN_vkCmdCopyBufferToImage),
            cmd_copy_image_to_buffer: load_vk_fn!(get_proc, instance, "vkCmdCopyImageToBuffer", PFN_vkCmdCopyImageToBuffer),
            cmd_clear_color_image: load_vk_fn!(get_proc, instance, "vkCmdClearColorImage", PFN_vkCmdClearColorImage),
            cmd_clear_depth_stencil_image: load_vk_fn!(get_proc, instance, "vkCmdClearDepthStencilImage", PFN_vkCmdClearDepthStencilImage),
            cmd_begin_render_pass: load_vk_fn!(get_proc, instance, "vkCmdBeginRenderPass", PFN_vkCmdBeginRenderPass),
            cmd_end_render_pass: load_vk_fn!(get_proc, instance, "vkCmdEndRenderPass", PFN_vkCmdEndRenderPass),
            cmd_bind_pipeline: load_vk_fn!(get_proc, instance, "vkCmdBindPipeline", PFN_vkCmdBindPipeline),
            cmd_set_viewport: load_vk_fn!(get_proc, instance, "vkCmdSetViewport", PFN_vkCmdSetViewport),
            cmd_set_scissor: load_vk_fn!(get_proc, instance, "vkCmdSetScissor", PFN_vkCmdSetScissor),
            cmd_bind_descriptor_sets: load_vk_fn!(get_proc, instance, "vkCmdBindDescriptorSets", PFN_vkCmdBindDescriptorSets),
            cmd_bind_vertex_buffers: load_vk_fn!(get_proc, instance, "vkCmdBindVertexBuffers", PFN_vkCmdBindVertexBuffers),
            cmd_draw: load_vk_fn!(get_proc, instance, "vkCmdDraw", PFN_vkCmdDraw),
        };

        let mut phys_count = 0u32;
        unsafe { (fns.enumerate_physical_devices)(instance, &mut phys_count, ptr::null_mut()) };
        if phys_count == 0 {
            unsafe { (fns.destroy_instance)(instance, ptr::null()) };
            return Err("No Vulkan physical devices found".to_owned());
        }
        let mut phys_list = vec![ptr::null_mut(); phys_count as usize];
        unsafe { (fns.enumerate_physical_devices)(instance, &mut phys_count, phys_list.as_mut_ptr()) };
        let phys = phys_list[0];

        let mut props: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
        unsafe { (fns.get_physical_device_properties)(phys, &mut props) };
        let device_name = unsafe { CStr::from_ptr(props.deviceName.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_owned();
        let api_major = (props.apiVersion >> 22) & 0x7F;
        let api_minor = (props.apiVersion >> 12) & 0x3FF;
        let api_patch = props.apiVersion & 0xFFF;
        let api_version = format!("{api_major}.{api_minor}.{api_patch}");

        let mut qf_count = 0u32;
        unsafe { (fns.get_physical_device_queue_family_properties)(phys, &mut qf_count, ptr::null_mut()) };
        let mut qfs = vec![unsafe { std::mem::zeroed::<VkQueueFamilyProperties>() }; qf_count as usize];
        unsafe { (fns.get_physical_device_queue_family_properties)(phys, &mut qf_count, qfs.as_mut_ptr()) };
        let queue_family = qfs
            .iter()
            .position(|q| (q.queueFlags & 1) != 0)
            .ok_or_else(|| "No graphics queue family".to_owned())? as u32;

        let mut mem_props: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        unsafe { (fns.get_physical_device_memory_properties)(phys, &mut mem_props) };

        let prio = 1.0f32;
        let q_ci = VkDeviceQueueCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            queueFamilyIndex: queue_family,
            queueCount: 1,
            pQueuePriorities: &prio,
        };
        let ext_swapchain = CString::new("VK_KHR_swapchain").unwrap();
        let dev_exts = [ext_swapchain.as_ptr()];
        let dev_ci = VkDeviceCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            queueCreateInfoCount: 1,
            pQueueCreateInfos: &q_ci,
            enabledLayerCount: 0,
            ppEnabledLayerNames: ptr::null(),
            enabledExtensionCount: if wsi_enabled { 1 } else { 0 },
            ppEnabledExtensionNames: if wsi_enabled { dev_exts.as_ptr() } else { ptr::null() },
            pEnabledFeatures: ptr::null(),
        };
        let mut device: VkDevice = ptr::null_mut();
        let rc = unsafe { (fns.create_device)(phys, &dev_ci, ptr::null(), &mut device) };
        if rc != VK_SUCCESS || device.is_null() {
            unsafe { (fns.destroy_instance)(instance, ptr::null()) };
            return Err(format!("vkCreateDevice failed ({rc})"));
        }
        let mut queue: VkQueue = ptr::null_mut();
        unsafe { (fns.get_device_queue)(device, queue_family, 0, &mut queue) };

        let cp_ci = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0x02, // RESET_COMMAND_BUFFER_BIT
            queueFamilyIndex: queue_family,
        };
        let mut cmd_pool = VK_NULL_HANDLE;
        if unsafe { (fns.create_command_pool)(device, &cp_ci, ptr::null(), &mut cmd_pool) } != VK_SUCCESS {
            return Err("vkCreateCommandPool failed".to_owned());
        }
        let cb_ai = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: ptr::null(),
            commandPool: cmd_pool,
            level: 0,
            commandBufferCount: 1,
        };
        let mut cmd_buf: VkCommandBuffer = ptr::null_mut();
        if unsafe { (fns.allocate_command_buffers)(device, &cb_ai, &mut cmd_buf) } != VK_SUCCESS {
            return Err("vkAllocateCommandBuffers failed".to_owned());
        }
        let fence_ci = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
        };
        let mut fence = VK_NULL_HANDLE;
        if unsafe { (fns.create_fence)(device, &fence_ci, ptr::null(), &mut fence) } != VK_SUCCESS {
            return Err("vkCreateFence failed".to_owned());
        }

        // RenderPass: 1 RGBA8 color + 1 D32_SFLOAT depth, LOAD_OP_LOAD / STORE_OP_STORE
        let attachments = [
            VkAttachmentDescription {
                flags: 0,
                format: VK_FORMAT_R8G8B8A8_UNORM,
                samples: 1,
                loadOp: 0,  // LOAD
                storeOp: 0, // STORE
                stencilLoadOp: 2,
                stencilStoreOp: 1,
                initialLayout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                finalLayout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            },
            VkAttachmentDescription {
                flags: 0,
                format: VK_FORMAT_D32_SFLOAT,
                samples: 1,
                loadOp: 0,  // LOAD
                storeOp: 0, // STORE
                stencilLoadOp: 2,
                stencilStoreOp: 1,
                initialLayout: VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                finalLayout: VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            },
        ];
        let color_ref = VkAttachmentReference {
            attachment: 0,
            layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
        };
        let depth_ref = VkAttachmentReference {
            attachment: 1,
            layout: VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
        };
        let subpass = VkSubpassDescription {
            flags: 0,
            pipelineBindPoint: 0,
            inputAttachmentCount: 0,
            pInputAttachments: ptr::null(),
            colorAttachmentCount: 1,
            pColorAttachments: &color_ref,
            pResolveAttachments: ptr::null(),
            pDepthStencilAttachment: &depth_ref,
            preserveAttachmentCount: 0,
            pPreserveAttachments: ptr::null(),
        };
        let rp_ci = VkRenderPassCreateInfo {
            sType: VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            attachmentCount: 2,
            pAttachments: attachments.as_ptr(),
            subpassCount: 1,
            pSubpasses: &subpass,
            dependencyCount: 0,
            pDependencies: ptr::null(),
        };
        let mut render_pass = VK_NULL_HANDLE;
        if unsafe { (fns.create_render_pass)(device, &rp_ci, ptr::null(), &mut render_pass) } != VK_SUCCESS {
            return Err("vkCreateRenderPass failed".to_owned());
        }

        // Descriptor set layout: binding 0 = UBO, bindings 1..3 = combined image samplers
        let bindings = [
            VkDescriptorSetLayoutBinding {
                binding: 0,
                descriptorType: 6, // UNIFORM_BUFFER
                descriptorCount: 1,
                stageFlags: 0x11, // VERTEX | FRAGMENT
                pImmutableSamplers: ptr::null(),
            },
            VkDescriptorSetLayoutBinding {
                binding: 1,
                descriptorType: 1, // COMBINED_IMAGE_SAMPLER
                descriptorCount: 1,
                stageFlags: 0x10, // FRAGMENT
                pImmutableSamplers: ptr::null(),
            },
            VkDescriptorSetLayoutBinding {
                binding: 2,
                descriptorType: 1,
                descriptorCount: 1,
                stageFlags: 0x10,
                pImmutableSamplers: ptr::null(),
            },
            VkDescriptorSetLayoutBinding {
                binding: 3,
                descriptorType: 1,
                descriptorCount: 1,
                stageFlags: 0x10,
                pImmutableSamplers: ptr::null(),
            },
        ];
        let dsl_ci = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            bindingCount: bindings.len() as u32,
            pBindings: bindings.as_ptr(),
        };
        let mut desc_layout = VK_NULL_HANDLE;
        if unsafe { (fns.create_descriptor_set_layout)(device, &dsl_ci, ptr::null(), &mut desc_layout) } != VK_SUCCESS {
            return Err("vkCreateDescriptorSetLayout failed".to_owned());
        }

        let pool_sizes = [
            VkDescriptorPoolSize { ty: 6, descriptorCount: 4096 },
            VkDescriptorPoolSize { ty: 1, descriptorCount: 12288 },
        ];
        let dp_ci = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            maxSets: 4096,
            poolSizeCount: pool_sizes.len() as u32,
            pPoolSizes: pool_sizes.as_ptr(),
        };
        let mut desc_pool = VK_NULL_HANDLE;
        if unsafe { (fns.create_descriptor_pool)(device, &dp_ci, ptr::null(), &mut desc_pool) } != VK_SUCCESS {
            return Err("vkCreateDescriptorPool failed".to_owned());
        }

        let pl_ci = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &desc_layout,
            pushConstantRangeCount: 0,
            pPushConstantRanges: ptr::null(),
        };
        let mut pipe_layout = VK_NULL_HANDLE;
        if unsafe { (fns.create_pipeline_layout)(device, &pl_ci, ptr::null(), &mut pipe_layout) } != VK_SUCCESS {
            return Err("vkCreatePipelineLayout failed".to_owned());
        }

        let vert_mod = create_shader_module(&fns, device, PICA_VERT_SPV)?;
        let frag_mod = create_shader_module(&fns, device, PICA_FRAG_SPV)?;
        let frag_wbuf_mod = create_shader_module(&fns, device, PICA_FRAG_WBUF_SPV)?;
        let sampler_nearest = create_sampler(&fns, device, 0)?;
        let sampler_linear = create_sampler(&fns, device, 1)?;

        let vtx_cap = 8 * 1024 * 1024;
        let (vtx_buf, vtx_mem, vtx_ptr) = create_host_buffer(
            &fns,
            device,
            &mem_props,
            vtx_cap,
            VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
        )?;
        let ubo_cap = 1024 * 1024;
        let (ubo_buf, ubo_mem, ubo_ptr) = create_host_buffer(
            &fns,
            device,
            &mem_props,
            ubo_cap,
            VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
        )?;
        let staging_cap = 16 * 1024 * 1024;
        let (staging_buf, staging_mem, staging_ptr) = create_host_buffer(
            &fns,
            device,
            &mem_props,
            staging_cap,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        )?;

        // Load persistent VkPipelineCache (if present in cache_dir)
        let _ = fs::create_dir_all(cache_dir);
        let init_cache_bytes = fs::read(cache_dir.join("vk_pipeline_cache.bin")).unwrap_or_default();
        let pc_ci = VkPipelineCacheCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            initialDataSize: init_cache_bytes.len(),
            pInitialData: if init_cache_bytes.is_empty() { ptr::null() } else { init_cache_bytes.as_ptr() as *const c_void },
        };
        let mut pipeline_cache = VK_NULL_HANDLE;
        let _ = unsafe { (fns.create_pipeline_cache)(device, &pc_ci, ptr::null(), &mut pipeline_cache) };

        // Present shaders + pipeline layout + descriptor layout/pool for direct Android swapchain
        let present_vert_mod = create_shader_module(&fns, device, PRESENT_VERT_SPV)?;
        let present_frag_mod = create_shader_module(&fns, device, PRESENT_FRAG_SPV)?;
        let p_bind = VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: 1, // COMBINED_IMAGE_SAMPLER
            descriptorCount: 1,
            stageFlags: 0x10, // FRAGMENT
            pImmutableSamplers: ptr::null(),
        };
        let p_dsl_ci = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            bindingCount: 1,
            pBindings: &p_bind,
        };
        let mut present_desc_layout = VK_NULL_HANDLE;
        if unsafe { (fns.create_descriptor_set_layout)(device, &p_dsl_ci, ptr::null(), &mut present_desc_layout) } != VK_SUCCESS {
            return Err("vkCreateDescriptorSetLayout (present) failed".to_owned());
        }
        let p_pl_ci = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &present_desc_layout,
            pushConstantRangeCount: 0,
            pPushConstantRanges: ptr::null(),
        };
        let mut present_pipe_layout = VK_NULL_HANDLE;
        if unsafe { (fns.create_pipeline_layout)(device, &p_pl_ci, ptr::null(), &mut present_pipe_layout) } != VK_SUCCESS {
            return Err("vkCreatePipelineLayout (present) failed".to_owned());
        }
        let p_dp_sz = VkDescriptorPoolSize { ty: 1, descriptorCount: 16 };
        let p_dp_ci = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            maxSets: 16,
            poolSizeCount: 1,
            pPoolSizes: &p_dp_sz,
        };
        let mut present_desc_pool = VK_NULL_HANDLE;
        if unsafe { (fns.create_descriptor_pool)(device, &p_dp_ci, ptr::null(), &mut present_desc_pool) } != VK_SUCCESS {
            return Err("vkCreateDescriptorPool (present) failed".to_owned());
        }

        let mut backend = Self {
            _lib: lib,
            fns,
            instance,
            _phys: phys,
            device,
            queue,
            mem_props,
            cmd_pool,
            cmd_buf,
            fence,
            render_pass,
            desc_layout,
            desc_pool,
            pipe_layout,
            vert_mod,
            frag_mod,
            frag_wbuf_mod,
            sampler_nearest,
            sampler_linear,
            dummy_tex: VkCachedTexture {
                fingerprint: 0,
                width: 1,
                height: 1,
                img: VK_NULL_HANDLE,
                mem: VK_NULL_HANDLE,
                view: VK_NULL_HANDLE,
            },
            vtx_buf,
            vtx_mem,
            vtx_ptr,
            vtx_cap,
            vtx_cursor: 0,
            ubo_buf,
            ubo_mem,
            ubo_ptr,
            ubo_cap,
            ubo_cursor: 0,
            staging_buf,
            staging_mem,
            staging_ptr,
            staging_cap,
            staging_cursor: 0,
            desc_used: 0,
            cmd_recording: false,
            active_rp_fb: None,
            pipelines: HashMap::new(),
            targets: HashMap::new(),
            textures: HashMap::new(),
            summary: VkDeviceSummary {
                device_name,
                api_version,
                driver_label: driver_label.to_owned(),
                used_custom_driver: is_custom,
            },
            res_scale: 3,
            wsi_enabled,
            pipeline_cache,
            pipeline_cache_dir: cache_dir.to_path_buf(),
            present_vert_mod,
            present_frag_mod,
            present_desc_layout,
            present_pipe_layout,
            present_desc_pool,
            blit_scratch: None,
            display_slots: [None, None],
            swapchains: [None, None],
            gpu_draws: 0,
            gpu_readbacks: 0,
            gpu_direct_presents: 0,
        };
        backend.dummy_tex = backend.upload_texture_image(1, 1, 0, &[255, 255, 255, 255])?;
        backend.flush_commands()?;
        Ok(backend)
    }

    pub fn display_label(&self) -> String {
        format!(
            "Vulkan {} | {} ({})",
            self.summary.api_version, self.summary.device_name, self.summary.driver_label
        )
    }

    pub fn find_render_target_dims(&self, fb_vaddr: u32) -> Option<(u32, u32)> {
        self.targets.get(&fb_vaddr).map(|rt| (rt.width, rt.height))
    }

    /// Clear a Vulkan render target color buffer (or depth buffer if `addr` matches `rt.depth_vaddr`).
    /// Returns `true` if `addr` matched a tracked Vulkan color/depth render target.
    pub fn clear_target(&mut self, addr: u32, r: f32, g: f32, b: f32, a: f32, depth_val: f32) -> bool {
        if let Some((color_img, depth_img, cur_c, cur_d)) = self.targets.get_mut(&addr).map(|rt| {
            let ci = rt.color_img;
            let di = rt.depth_img;
            let cc = rt.color_layout;
            let cd = rt.depth_layout;
            rt.color_layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
            rt.depth_layout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
            rt.dirty = true;
            (ci, di, cc, cd)
        }) {
            if self.ensure_cmd_open().is_ok() {
                self.end_active_render_pass();
                let cb = self.cmd_buf;
                transition_image(&self.fns, cb, color_img, VK_IMAGE_ASPECT_COLOR_BIT, cur_c, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
                let clear_col = [r, g, b, a];
                let range_c = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
                unsafe { (self.fns.cmd_clear_color_image)(cb, color_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear_col, 1, &range_c) };
                transition_image(&self.fns, cb, color_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);

                transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, cur_d, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
                let clear_d = [1.0f32, 0.0f32];
                let range_d = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_DEPTH_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
                unsafe { (self.fns.cmd_clear_depth_stencil_image)(cb, depth_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear_d, 1, &range_d) };
                transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
            }
            return true;
        }
        // Also clear depth attachment if a game calls MemoryFill directly on `depth_vaddr`
        let matching_depths: Vec<(VkImage, u32)> = self
            .targets
            .values_mut()
            .filter(|rt| rt.depth_vaddr == addr && addr != 0)
            .map(|rt| {
                let prev = rt.depth_layout;
                rt.depth_layout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
                (rt.depth_img, prev)
            })
            .collect();
        if !matching_depths.is_empty() && self.ensure_cmd_open().is_ok() {
            self.end_active_render_pass();
            let cb = self.cmd_buf;
            let clear_d = [depth_val.clamp(0.0, 1.0), 0.0f32];
            let range_d = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_DEPTH_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
            for (depth_img, cur_d) in matching_depths {
                transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, cur_d, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
                unsafe { (self.fns.cmd_clear_depth_stencil_image)(cb, depth_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear_d, 1, &range_d) };
                transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
            }
            return true;
        }
        false
    }

    /// Record one PICA200 draw batch into the batched Vulkan command buffer (zero fence stalls!).
    pub fn draw_batch(&mut self, batch: &VkDrawBatch<'_>, linear_filter: bool) -> Result<(), String> {
        if batch.vertices.is_empty() || batch.fb_w == 0 || batch.fb_h == 0 {
            return Ok(());
        }
        let vtx_bytes = batch.vertices.len() * std::mem::size_of::<VkPicaVertex>();
        if vtx_bytes > self.vtx_cap {
            return Err("vertex batch exceeds Vulkan buffer".to_owned());
        }
        let ubo_stride = (std::mem::size_of::<VkPicaUbo>() + 255) & !255;

        // Flush pending commands only when ring buffers or descriptor pool near capacity
        if self.vtx_cursor + vtx_bytes > self.vtx_cap
            || self.ubo_cursor + ubo_stride > self.ubo_cap
            || self.desc_used >= 4000
        {
            self.flush_commands()?;
        }

        // 1. Ensure render target exists
        self.ensure_render_target(batch.fb_vaddr, batch.depth_vaddr, batch.fb_w, batch.fb_h, batch.fb_fmt)?;

        // 2. Ensure bound textures are uploaded to GPU (GPU-to-GPU RTT + in-place dynamic updates!)
        let mut tex_views = [self.dummy_tex.view; 3];
        for i in 0..3 {
            if let Some((va, tw, th, fmt, fp)) = &batch.tex_keys[i] {
                if batch.tex_rgba[i].is_none() && *va != batch.fb_vaddr {
                    if let Some((img, view, cur_layout)) = self.targets.get_mut(va).map(|rt| {
                        let prev = rt.color_layout;
                        rt.color_layout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
                        (rt.color_img, rt.color_view, prev)
                    }) {
                        if cur_layout != VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL {
                            self.ensure_cmd_open()?;
                            self.end_active_render_pass();
                            transition_image(
                                &self.fns,
                                self.cmd_buf,
                                img,
                                VK_IMAGE_ASPECT_COLOR_BIT,
                                cur_layout,
                                VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                            );
                        }
                        tex_views[i] = view;
                        continue;
                    }
                }
                if let Some(rgba) = &batch.tex_rgba[i] {
                    let key = (*va, *tw, *th, *fmt);
                    let existing = self.textures.get(&key).map(|t| (t.fingerprint, t.img, t.view));
                    match existing {
                        Some((old_fp, _, view)) if old_fp == *fp => {
                            tex_views[i] = view;
                        }
                        Some((_, img, view)) => {
                            // In-place GPU texture update inside open command buffer (NO flush, NO vkAllocateMemory!)
                            self.update_texture_image_in_place(img, *tw, *th, rgba)?;
                            if let Some(t) = self.textures.get_mut(&key) {
                                t.fingerprint = *fp;
                            }
                            tex_views[i] = view;
                        }
                        None => {
                            if self.textures.len() >= 384 {
                                self.flush_commands()?;
                                self.clear_texture_cache();
                            }
                            let tex = self.upload_texture_image(*tw, *th, *fp, rgba)?;
                            tex_views[i] = tex.view;
                            self.textures.insert(key, tex);
                        }
                    }
                }
            }
        }

        // 3. Get/create graphics pipeline for exact PICA200 ROP state
        let pipeline = self.ensure_pipeline(batch.pipeline_key)?;

        // Re-check ring-buffer room in case step 1/2 flushed or we are near end
        if self.vtx_cursor + vtx_bytes > self.vtx_cap
            || self.ubo_cursor + ubo_stride > self.ubo_cap
            || self.desc_used >= 4000
        {
            self.flush_commands()?;
        }

        // 4. Append vertices + UBO into persistent host-coherent ring buffers
        let vtx_off = self.vtx_cursor;
        let ubo_off = self.ubo_cursor;
        self.vtx_cursor += vtx_bytes;
        self.ubo_cursor += ubo_stride;
        unsafe {
            ptr::copy_nonoverlapping(
                batch.vertices.as_ptr() as *const u8,
                self.vtx_ptr.add(vtx_off),
                vtx_bytes,
            );
            ptr::copy_nonoverlapping(
                (&batch.ubo as *const VkPicaUbo) as *const u8,
                self.ubo_ptr.add(ubo_off),
                std::mem::size_of::<VkPicaUbo>(),
            );
        }

        // 5. Allocate + update descriptor set from pool (reset only on flush)
        let ds_ai = VkDescriptorSetAllocateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: ptr::null(),
            descriptorPool: self.desc_pool,
            descriptorSetCount: 1,
            pSetLayouts: &self.desc_layout,
        };
        let mut desc_set = VK_NULL_HANDLE;
        if unsafe { (self.fns.allocate_descriptor_sets)(self.device, &ds_ai, &mut desc_set) } != VK_SUCCESS {
            return Err("vkAllocateDescriptorSets failed".to_owned());
        }
        self.desc_used += 1;
        let sampler = if linear_filter { self.sampler_linear } else { self.sampler_nearest };
        let buf_info = VkDescriptorBufferInfo {
            buffer: self.ubo_buf,
            offset: ubo_off as u64,
            range: std::mem::size_of::<VkPicaUbo>() as u64,
        };
        let img_infos = [
            VkDescriptorImageInfo {
                sampler,
                imageView: tex_views[0],
                imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            },
            VkDescriptorImageInfo {
                sampler,
                imageView: tex_views[1],
                imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            },
            VkDescriptorImageInfo {
                sampler,
                imageView: tex_views[2],
                imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            },
        ];
        let writes = [
            VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: ptr::null(),
                dstSet: desc_set,
                dstBinding: 0,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: 6,
                pImageInfo: ptr::null(),
                pBufferInfo: &buf_info,
                pTexelBufferView: ptr::null(),
            },
            VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: ptr::null(),
                dstSet: desc_set,
                dstBinding: 1,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: 1,
                pImageInfo: &img_infos[0],
                pBufferInfo: ptr::null(),
                pTexelBufferView: ptr::null(),
            },
            VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: ptr::null(),
                dstSet: desc_set,
                dstBinding: 2,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: 1,
                pImageInfo: &img_infos[1],
                pBufferInfo: ptr::null(),
                pTexelBufferView: ptr::null(),
            },
            VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: ptr::null(),
                dstSet: desc_set,
                dstBinding: 3,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: 1,
                pImageInfo: &img_infos[2],
                pBufferInfo: ptr::null(),
                pTexelBufferView: ptr::null(),
            },
        ];
        unsafe {
            (self.fns.update_descriptor_sets)(self.device, writes.len() as u32, writes.as_ptr(), 0, ptr::null());
        }

        // 6. Record draw into the open batched command buffer (reusing active render pass!)
        let (fb, rt_w, rt_h, rt_scale, color_img, cur_color_layout) = {
            let rt = self.targets.get_mut(&batch.fb_vaddr).unwrap();
            let prev = rt.color_layout;
            rt.color_layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
            rt.dirty = true;
            (rt.framebuffer, rt.phys_w, rt.phys_h, rt.scale, rt.color_img, prev)
        };
        if cur_color_layout != VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL {
            self.ensure_cmd_open()?;
            self.end_active_render_pass();
            transition_image(
                &self.fns,
                self.cmd_buf,
                color_img,
                VK_IMAGE_ASPECT_COLOR_BIT,
                cur_color_layout,
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            );
        }

        let sf = rt_scale as f32;
        let si = rt_scale as i32;
        let vp = VkViewport {
            x: batch.vp_x * sf,
            y: (rt_h as f32) - (batch.vp_y + batch.half_y * 2.0) * sf,
            width: (batch.half_x * 2.0 * sf).max(1.0),
            height: (batch.half_y * 2.0 * sf).max(1.0),
            minDepth: 0.0,
            maxDepth: 1.0,
        };
        let scissor = if batch.scissor_mode == 3 {
            let x0 = (batch.scissor_rect[0] * si).clamp(0, rt_w as i32);
            let x1 = ((batch.scissor_rect[2] + 1) * si).clamp(x0, rt_w as i32);
            let y_top = (rt_h as i32 - (batch.scissor_rect[3] + 1) * si).clamp(0, rt_h as i32);
            let y_bot = (rt_h as i32 - batch.scissor_rect[1] * si).clamp(y_top, rt_h as i32);
            VkRect2D {
                offset: [x0, y_top],
                extent: [(x1 - x0) as u32, (y_bot - y_top) as u32],
            }
        } else {
            VkRect2D {
                offset: [0, 0],
                extent: [rt_w, rt_h],
            }
        };

        self.ensure_cmd_open()?;
        if self.active_rp_fb != Some(batch.fb_vaddr) {
            self.end_active_render_pass();
            let rp_bi = VkRenderPassBeginInfo {
                sType: VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                pNext: ptr::null(),
                renderPass: self.render_pass,
                framebuffer: fb,
                renderArea: VkRect2D {
                    offset: [0, 0],
                    extent: [rt_w, rt_h],
                },
                clearValueCount: 0,
                pClearValues: ptr::null(),
            };
            unsafe {
                (self.fns.cmd_begin_render_pass)(self.cmd_buf, &rp_bi, 0);
            }
            self.active_rp_fb = Some(batch.fb_vaddr);
        }

        let cb = self.cmd_buf;
        let vtx_off64 = vtx_off as u64;
        let vert_count = batch.vertices.len() as u32;
        unsafe {
            (self.fns.cmd_bind_pipeline)(cb, 0, pipeline);
            (self.fns.cmd_set_viewport)(cb, 0, 1, &vp);
            (self.fns.cmd_set_scissor)(cb, 0, 1, &scissor);
            (self.fns.cmd_bind_descriptor_sets)(cb, 0, self.pipe_layout, 0, 1, &desc_set, 0, ptr::null());
            (self.fns.cmd_bind_vertex_buffers)(cb, 0, 1, &self.vtx_buf, &vtx_off64);
            (self.fns.cmd_draw)(cb, vert_count, 1, 0, 0);
        }
        self.gpu_draws = self.gpu_draws.wrapping_add(1);
        Ok(())
    }

    /// Zero-copy borrowed readback directly from persistent mapped Vulkan staging memory!
    pub fn readback_target_slice(&mut self, fb_vaddr: u32) -> Option<(u32, u32, &[u8])> {
        let (w, h, _, slice) = self.readback_target_slice_with_fmt(fb_vaddr)?;
        Some((w, h, slice))
    }

    /// Zero-copy borrowed 1x readback (GPU-downscaled via `vkCmdBlitImage` when `rt.scale > 1`).
    pub fn readback_target_slice_with_fmt(&mut self, fb_vaddr: u32) -> Option<(u32, u32, u32, &[u8])> {
        let (target_key, img, cur_layout, w, h, phys_w, phys_h, fb_fmt, row_offset) = if let Some(rt) = self.targets.get(&fb_vaddr) {
            if !rt.dirty {
                return None;
            }
            (fb_vaddr, rt.color_img, rt.color_layout, rt.width, rt.height, rt.phys_w, rt.phys_h, rt.fb_fmt, 0u32)
        } else {
            let mut found = None;
            for (&base, rt) in &self.targets {
                if !rt.dirty || fb_vaddr < base {
                    continue;
                }
                let byte_off = (fb_vaddr - base) as usize;
                let row_bytes = (rt.width as usize) * 4;
                let total_bytes = row_bytes * (rt.height as usize);
                if row_bytes > 0 && byte_off < total_bytes && (byte_off % row_bytes) == 0 {
                    let ro = (byte_off / row_bytes) as u32;
                    found = Some((base, rt.color_img, rt.color_layout, rt.width, rt.height, rt.phys_w, rt.phys_h, rt.fb_fmt, ro));
                    break;
                }
            }
            found?
        };
        if let Some(rt) = self.targets.get_mut(&target_key) {
            if row_offset == 0 {
                rt.dirty = false;
            }
            rt.color_layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
        }
        let byte_len = (w as usize) * (h as usize) * 4;
        if byte_len == 0 || byte_len > self.staging_cap {
            return None;
        }
        let mut readback_off = (self.staging_cursor + 15) & !15;
        if readback_off + byte_len > self.staging_cap {
            self.flush_commands().ok()?;
            readback_off = 0;
        }
        self.ensure_cmd_open().ok()?;
        self.end_active_render_pass();

        let copy = VkBufferImageCopy {
            bufferOffset: readback_off as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: [0, 0, 0],
            imageExtent: VkExtent3D { width: w, height: h, depth: 1 },
        };
        let cb = self.cmd_buf;
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, cur_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        if phys_w == w && phys_h == h {
            unsafe {
                (self.fns.cmd_copy_image_to_buffer)(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, self.staging_buf, 1, &copy);
            }
        } else {
            // Fast GPU hardware linear downscale (`phys_w x phys_h -> w x h`) before staging readback!
            let scratch_img = self.ensure_blit_scratch(w, h).ok()?;
            transition_image(&self.fns, cb, scratch_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
            let blit = VkImageBlit {
                srcSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
                srcOffsets: [[0, 0, 0], [phys_w as i32, phys_h as i32, 1]],
                dstSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
                dstOffsets: [[0, 0, 0], [w as i32, h as i32, 1]],
            };
            unsafe {
                (self.fns.cmd_blit_image)(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, scratch_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &blit, 1);
            }
            transition_image(&self.fns, cb, scratch_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
            unsafe {
                (self.fns.cmd_copy_image_to_buffer)(cb, scratch_img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, self.staging_buf, 1, &copy);
            }
        }
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
        self.staging_cursor = readback_off + byte_len;
        self.flush_commands().ok()?;

        let sub_h = h.saturating_sub(row_offset);
        let sub_start = readback_off + (row_offset as usize) * (w as usize) * 4;
        let sub_bytes = (sub_h as usize) * (w as usize) * 4;
        self.gpu_readbacks = self.gpu_readbacks.wrapping_add(1);
        let slice = unsafe { std::slice::from_raw_parts(self.staging_ptr.add(sub_start), sub_bytes) };
        Some((w, sub_h, fb_fmt, slice))
    }

    /// Read back a display slot at its FULL native GPU resolution (e.g. 720x1200 at 3x) for verification dumps.
    pub fn readback_display_slot_full_res(&mut self, slot: usize) -> Option<(u32, u32, bool, bool, Vec<u8>)> {
        let ds = self.display_slots.get(slot)?.as_ref()?;
        if !ds.valid {
            return None;
        }
        let (img, w, h, from_gpu_rt, flip_v) = (ds.img, ds.width, ds.height, ds.from_gpu_rt, ds.flip_v);
        let byte_len = (w as usize) * (h as usize) * 4;
        if byte_len == 0 || byte_len > self.staging_cap {
            return None;
        }
        self.flush_commands().ok()?;
        self.ensure_cmd_open().ok()?;
        let cb = self.cmd_buf;
        let copy = VkBufferImageCopy {
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            imageOffset: [0, 0, 0],
            imageExtent: VkExtent3D { width: w, height: h, depth: 1 },
        };
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        unsafe {
            (self.fns.cmd_copy_image_to_buffer)(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, self.staging_buf, 1, &copy);
        }
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        self.flush_commands().ok()?;
        let data = unsafe { std::slice::from_raw_parts(self.staging_ptr, byte_len).to_vec() };
        Some((w, h, from_gpu_rt, flip_v, data))
    }

    /// Flush all queued Vulkan clears, texture uploads, and draws, and read back a dirty target
    /// (or sub-region offset inside one, e.g. Superstar Saga bottom screen) as linear RGBA8.
    pub fn readback_target(&mut self, fb_vaddr: u32) -> Option<(u32, u32, Vec<u8>)> {
        let (w, h, slice) = self.readback_target_slice(fb_vaddr)?;
        Some((w, h, slice.to_vec()))
    }

    fn ensure_render_target(&mut self, fb_vaddr: u32, depth_vaddr: u32, w: u32, h: u32, fb_fmt: u32) -> Result<(), String> {
        let scale = self.res_scale.clamp(1, 4);
        let phys_w = (w.saturating_mul(scale)).min(2048).max(1);
        let phys_h = (h.saturating_mul(scale)).min(2048).max(1);
        if let Some(rt) = self.targets.get_mut(&fb_vaddr) {
            if rt.width == w && rt.height == h && rt.scale == scale {
                rt.fb_fmt = fb_fmt;
                if depth_vaddr != 0 {
                    rt.depth_vaddr = depth_vaddr;
                }
                return Ok(());
            }
        }
        if self.targets.contains_key(&fb_vaddr) {
            self.flush_commands()?;
            if let Some(old) = self.targets.remove(&fb_vaddr) {
                self.destroy_render_target(old);
            }
        }
        if self.targets.len() >= 12 {
            self.flush_commands()?;
            if let Some(&k) = self.targets.keys().next() {
                if let Some(old) = self.targets.remove(&k) {
                    self.destroy_render_target(old);
                }
            }
        }

        let (color_img, color_mem, color_view) = create_image_2d(
            &self.fns,
            self.device,
            &self.mem_props,
            phys_w,
            phys_h,
            VK_FORMAT_R8G8B8A8_UNORM,
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
                | VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
        )?;
        let (depth_img, depth_mem, depth_view) = create_image_2d(
            &self.fns,
            self.device,
            &self.mem_props,
            phys_w,
            phys_h,
            VK_FORMAT_D32_SFLOAT,
            VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            VK_IMAGE_ASPECT_DEPTH_BIT,
        )?;
        let views = [color_view, depth_view];
        let fb_ci = VkFramebufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            renderPass: self.render_pass,
            attachmentCount: 2,
            pAttachments: views.as_ptr(),
            width: phys_w,
            height: phys_h,
            layers: 1,
        };
        let mut framebuffer = VK_NULL_HANDLE;
        if unsafe { (self.fns.create_framebuffer)(self.device, &fb_ci, ptr::null(), &mut framebuffer) } != VK_SUCCESS {
            return Err("vkCreateFramebuffer failed".to_owned());
        }

        // Record initial layout transitions + clears directly into batched command buffer
        self.ensure_cmd_open()?;
        self.end_active_render_pass();
        let cb = self.cmd_buf;
        transition_image(&self.fns, cb, color_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        let clear_col = [0.0f32, 0.0, 0.0, 1.0];
        let rc = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
        unsafe { (self.fns.cmd_clear_color_image)(cb, color_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear_col, 1, &rc) };
        transition_image(&self.fns, cb, color_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);

        transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        let clear_d = [1.0f32, 0.0];
        let rd = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_DEPTH_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
        unsafe { (self.fns.cmd_clear_depth_stencil_image)(cb, depth_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear_d, 1, &rd) };
        transition_image(&self.fns, cb, depth_img, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);

        self.targets.insert(
            fb_vaddr,
            VkRenderTarget {
                width: w,
                height: h,
                scale,
                phys_w,
                phys_h,
                fb_fmt,
                depth_vaddr,
                color_img,
                color_mem,
                color_view,
                depth_img,
                depth_mem,
                depth_view,
                framebuffer,
                color_layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                depth_layout: VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                dirty: false,
            },
        );
        Ok(())
    }

    fn upload_texture_image(&mut self, w: u32, h: u32, fp: u64, rgba: &[u8]) -> Result<VkCachedTexture, String> {
        let byte_len = (w as usize) * (h as usize) * 4;
        if byte_len == 0 || byte_len > self.staging_cap || rgba.len() < byte_len {
            return Err("texture exceeds staging capacity".to_owned());
        }
        let mut off = (self.staging_cursor + 15) & !15;
        if off + byte_len > self.staging_cap {
            self.flush_commands()?;
            off = 0;
        }
        let (img, mem, view) = create_image_2d(
            &self.fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R8G8B8A8_UNORM,
            VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
        )?;
        unsafe {
            ptr::copy_nonoverlapping(rgba.as_ptr(), self.staging_ptr.add(off), byte_len);
        }
        self.staging_cursor = off + byte_len;

        self.ensure_cmd_open()?;
        self.end_active_render_pass();
        let cb = self.cmd_buf;
        let copy = VkBufferImageCopy {
            bufferOffset: off as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: [0, 0, 0],
            imageExtent: VkExtent3D { width: w, height: h, depth: 1 },
        };
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        unsafe {
            (self.fns.cmd_copy_buffer_to_image)(cb, self.staging_buf, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &copy);
        }
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        Ok(VkCachedTexture { fingerprint: fp, width: w, height: h, img, mem, view })
    }

    /// Update an already-allocated Vulkan texture image in-place without flushing or reallocating.
    fn update_texture_image_in_place(&mut self, img: VkImage, w: u32, h: u32, rgba: &[u8]) -> Result<(), String> {
        let byte_len = (w as usize) * (h as usize) * 4;
        if byte_len == 0 || byte_len > self.staging_cap || rgba.len() < byte_len {
            return Err("texture exceeds staging capacity".to_owned());
        }
        let mut off = (self.staging_cursor + 15) & !15;
        if off + byte_len > self.staging_cap {
            self.flush_commands()?;
            off = 0;
        }
        unsafe {
            ptr::copy_nonoverlapping(rgba.as_ptr(), self.staging_ptr.add(off), byte_len);
        }
        self.staging_cursor = off + byte_len;

        self.ensure_cmd_open()?;
        self.end_active_render_pass();
        let cb = self.cmd_buf;
        let copy = VkBufferImageCopy {
            bufferOffset: off as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: [0, 0, 0],
            imageExtent: VkExtent3D { width: w, height: h, depth: 1 },
        };
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        unsafe {
            (self.fns.cmd_copy_buffer_to_image)(cb, self.staging_buf, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &copy);
        }
        transition_image(&self.fns, cb, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        Ok(())
    }

    fn ensure_pipeline(&mut self, key: VkPipelineKey) -> Result<VkPipeline, String> {
        if let Some(&p) = self.pipelines.get(&key) {
            return Ok(p);
        }
        let entry = CString::new("main").unwrap();
        let stages = [
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: 0x01, // VERTEX
                module: self.vert_mod,
                pName: entry.as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: 0x10, // FRAGMENT
                module: if key.w_buffering { self.frag_wbuf_mod } else { self.frag_mod },
                pName: entry.as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
        ];
        let vtx_binding = VkVertexInputBindingDescription {
            binding: 0,
            stride: std::mem::size_of::<VkPicaVertex>() as u32,
            inputRate: 0,
        };
        let vtx_attrs = [
            VkVertexInputAttributeDescription { location: 0, binding: 0, format: VK_FORMAT_R32G32B32A32_SFLOAT, offset: 0 },
            VkVertexInputAttributeDescription { location: 1, binding: 0, format: VK_FORMAT_R32G32B32A32_SFLOAT, offset: 16 },
            VkVertexInputAttributeDescription { location: 2, binding: 0, format: VK_FORMAT_R32G32B32A32_SFLOAT, offset: 32 },
            VkVertexInputAttributeDescription { location: 3, binding: 0, format: VK_FORMAT_R32G32B32A32_SFLOAT, offset: 48 },
        ];
        let vi = VkPipelineVertexInputStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            vertexBindingDescriptionCount: 1,
            pVertexBindingDescriptions: &vtx_binding,
            vertexAttributeDescriptionCount: vtx_attrs.len() as u32,
            pVertexAttributeDescriptions: vtx_attrs.as_ptr(),
        };
        let ia = VkPipelineInputAssemblyStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            topology: 3, // TRIANGLE_LIST
            primitiveRestartEnable: 0,
        };
        let vp_state = VkPipelineViewportStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            viewportCount: 1,
            pViewports: ptr::null(),
            scissorCount: 1,
            pScissors: ptr::null(),
        };
        let vk_cull = match key.cull_mode & 3 {
            1 => 1, // FRONT (discard CCW in Y-down, keep CW)
            2 => 2, // BACK (discard CW in Y-down, keep CCW)
            _ => 0, // NONE
        };
        let rast = VkPipelineRasterizationStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthClampEnable: 0,
            rasterizerDiscardEnable: 0,
            polygonMode: 0,
            cullMode: vk_cull,
            frontFace: 0, // COUNTER_CLOCKWISE
            depthBiasEnable: 0,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let ms = VkPipelineMultisampleStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            rasterizationSamples: 1,
            sampleShadingEnable: 0,
            minSampleShading: 1.0,
            pSampleMask: ptr::null(),
            alphaToCoverageEnable: 0,
            alphaToOneEnable: 0,
        };
        let ds = VkPipelineDepthStencilStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthTestEnable: u32::from(key.depth_test_en),
            depthWriteEnable: u32::from(key.depth_write_en),
            depthCompareOp: pica_to_vk_compare(key.depth_func),
            depthBoundsTestEnable: 0,
            stencilTestEnable: 0,
            front: unsafe { std::mem::zeroed() },
            back: unsafe { std::mem::zeroed() },
            minDepthBounds: 0.0,
            maxDepthBounds: 1.0,
        };
        let cb_att = VkPipelineColorBlendAttachmentState {
            blendEnable: u32::from(key.blend_en),
            srcColorBlendFactor: pica_to_vk_blend_factor((key.blend_reg >> 16) & 0xF),
            dstColorBlendFactor: pica_to_vk_blend_factor((key.blend_reg >> 20) & 0xF),
            colorBlendOp: pica_to_vk_blend_op(key.blend_reg & 7),
            srcAlphaBlendFactor: pica_to_vk_blend_factor((key.blend_reg >> 24) & 0xF),
            dstAlphaBlendFactor: pica_to_vk_blend_factor((key.blend_reg >> 28) & 0xF),
            alphaBlendOp: pica_to_vk_blend_op((key.blend_reg >> 8) & 7),
            colorWriteMask: key.color_mask & 0xF,
        };
        let cb = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            logicOpEnable: 0,
            logicOp: 3,
            attachmentCount: 1,
            pAttachments: &cb_att,
            blendConstants: [
                ((key.blend_const & 0xFF) as f32) / 255.0,
                (((key.blend_const >> 8) & 0xFF) as f32) / 255.0,
                (((key.blend_const >> 16) & 0xFF) as f32) / 255.0,
                (((key.blend_const >> 24) & 0xFF) as f32) / 255.0,
            ],
        };
        let dyn_states = [0u32, 1u32]; // VIEWPORT, SCISSOR
        let dyn_ci = VkPipelineDynamicStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            dynamicStateCount: 2,
            pDynamicStates: dyn_states.as_ptr(),
        };
        let gp_ci = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            stageCount: 2,
            pStages: stages.as_ptr(),
            pVertexInputState: &vi,
            pInputAssemblyState: &ia,
            pTessellationState: ptr::null(),
            pViewportState: &vp_state,
            pRasterizationState: &rast,
            pMultisampleState: &ms,
            pDepthStencilState: &ds,
            pColorBlendState: &cb,
            pDynamicState: &dyn_ci,
            layout: self.pipe_layout,
            renderPass: self.render_pass,
            subpass: 0,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipe = VK_NULL_HANDLE;
        let rc = unsafe {
            (self.fns.create_graphics_pipelines)(self.device, self.pipeline_cache, 1, &gp_ci, ptr::null(), &mut pipe)
        };
        if rc != VK_SUCCESS || pipe == VK_NULL_HANDLE {
            return Err(format!("vkCreateGraphicsPipelines failed ({rc})"));
        }
        self.pipelines.insert(key, pipe);
        Ok(pipe)
    }

    fn ensure_cmd_open(&mut self) -> Result<(), String> {
        if self.cmd_recording {
            return Ok(());
        }
        unsafe {
            (self.fns.reset_command_buffer)(self.cmd_buf, 0);
            let bi = VkCommandBufferBeginInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                pNext: ptr::null(),
                flags: 0x01, // ONE_TIME_SUBMIT_BIT
                pInheritanceInfo: ptr::null(),
            };
            if (self.fns.begin_command_buffer)(self.cmd_buf, &bi) != VK_SUCCESS {
                return Err("vkBeginCommandBuffer failed".to_owned());
            }
        }
        self.cmd_recording = true;
        Ok(())
    }

    #[inline]
    fn end_active_render_pass(&mut self) {
        if self.active_rp_fb.take().is_some() {
            unsafe { (self.fns.cmd_end_render_pass)(self.cmd_buf) };
        }
    }

    /// Submit all batched Vulkan commands once and wait for completion.
    pub fn flush_commands(&mut self) -> Result<(), String> {
        if !self.cmd_recording {
            return Ok(());
        }
        self.end_active_render_pass();
        unsafe {
            if (self.fns.end_command_buffer)(self.cmd_buf) != VK_SUCCESS {
                self.cmd_recording = false;
                return Err("vkEndCommandBuffer failed".to_owned());
            }
            (self.fns.reset_fences)(self.device, 1, &self.fence);
            let si = VkSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
                pNext: ptr::null(),
                waitSemaphoreCount: 0,
                pWaitSemaphores: ptr::null(),
                pWaitDstStageMask: ptr::null(),
                commandBufferCount: 1,
                pCommandBuffers: &self.cmd_buf,
                signalSemaphoreCount: 0,
                pSignalSemaphores: ptr::null(),
            };
            if (self.fns.queue_submit)(self.queue, 1, &si, self.fence) != VK_SUCCESS {
                self.cmd_recording = false;
                return Err("vkQueueSubmit failed".to_owned());
            }
            (self.fns.wait_for_fences)(self.device, 1, &self.fence, 1, 2_000_000_000);
            (self.fns.reset_descriptor_pool)(self.device, self.desc_pool, 0);
        }
        self.cmd_recording = false;
        self.vtx_cursor = 0;
        self.ubo_cursor = 0;
        self.staging_cursor = 0;
        self.desc_used = 0;
        Ok(())
    }

    fn destroy_render_target(&self, rt: VkRenderTarget) {
        unsafe {
            (self.fns.destroy_framebuffer)(self.device, rt.framebuffer, ptr::null());
            (self.fns.destroy_image_view)(self.device, rt.color_view, ptr::null());
            (self.fns.destroy_image)(self.device, rt.color_img, ptr::null());
            (self.fns.free_memory)(self.device, rt.color_mem, ptr::null());
            (self.fns.destroy_image_view)(self.device, rt.depth_view, ptr::null());
            (self.fns.destroy_image)(self.device, rt.depth_img, ptr::null());
            (self.fns.free_memory)(self.device, rt.depth_mem, ptr::null());
        }
    }

    fn destroy_cached_texture(&self, t: VkCachedTexture) {
        unsafe {
            if t.view != VK_NULL_HANDLE { (self.fns.destroy_image_view)(self.device, t.view, ptr::null()); }
            if t.img != VK_NULL_HANDLE { (self.fns.destroy_image)(self.device, t.img, ptr::null()); }
            if t.mem != VK_NULL_HANDLE { (self.fns.free_memory)(self.device, t.mem, ptr::null()); }
        }
    }

    fn clear_texture_cache(&mut self) {
        let old: Vec<VkCachedTexture> = self.textures.drain().map(|(_, v)| v).collect();
        for t in old {
            self.destroy_cached_texture(t);
        }
    }
    pub fn resolution_scale(&self) -> u32 {
        self.res_scale
    }

    pub fn set_resolution_scale(&mut self, scale: u32) {
        let clamped = scale.clamp(1, 4);
        if self.res_scale == clamped {
            return;
        }
        let _ = self.flush_commands();
        let old: Vec<VkRenderTarget> = self.targets.drain().map(|(_, v)| v).collect();
        for rt in old {
            self.destroy_render_target(rt);
        }
        self.res_scale = clamped;
    }

    pub fn pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    pub fn has_live_surface(&self) -> bool {
        self.swapchains.iter().any(|s| s.is_some())
    }

    /// Pre-warm Vulkan graphics pipelines from a title's `vk_pipelines.keys` list (zero stutter!).
    pub fn prewarm_pipeline_keys(&mut self, keys: &[VkPipelineKey]) -> u32 {
        let mut built = 0u32;
        for &k in keys {
            if !self.pipelines.contains_key(&k) && self.ensure_pipeline(k).is_ok() {
                built += 1;
            }
        }
        built
    }

    /// Save persistent `VkPipelineCache` binary AND human-readable `vk_pipelines.keys` to `dir`.
    pub fn save_pipeline_cache_and_keys(&self, dir: &Path) {
        let _ = fs::create_dir_all(dir);
        if self.pipeline_cache != VK_NULL_HANDLE {
            let mut sz: usize = 0;
            let rc = unsafe { (self.fns.get_pipeline_cache_data)(self.device, self.pipeline_cache, &mut sz, ptr::null_mut()) };
            if rc == VK_SUCCESS && sz > 0 && sz <= 32 * 1024 * 1024 {
                let mut buf = vec![0u8; sz];
                if unsafe { (self.fns.get_pipeline_cache_data)(self.device, self.pipeline_cache, &mut sz, buf.as_mut_ptr() as *mut c_void) } == VK_SUCCESS {
                    buf.truncate(sz);
                    let _ = fs::write(dir.join("vk_pipeline_cache.bin"), &buf);
                }
            }
        }
        let mut lines: Vec<String> = self.pipelines.keys().map(VkPipelineKey::to_hex).collect();
        lines.sort();
        lines.dedup();
        if !lines.is_empty() {
            let _ = fs::write(dir.join("vk_pipelines.keys"), lines.join("\n") + "\n");
        }
    }

    fn ensure_blit_scratch(&mut self, w: u32, h: u32) -> Result<VkImage, String> {
        if let Some(ref s) = self.blit_scratch {
            if s.width == w && s.height == h {
                return Ok(s.img);
            }
        }
        if let Some(old) = self.blit_scratch.take() {
            unsafe {
                (self.fns.destroy_image)(self.device, old.img, ptr::null());
                (self.fns.free_memory)(self.device, old.mem, ptr::null());
            }
        }
        let (img, mem, view) = create_image_2d(
            &self.fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R8G8B8A8_UNORM,
            VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
        )?;
        unsafe { (self.fns.destroy_image_view)(self.device, view, ptr::null()) };
        self.blit_scratch = Some(VkBlitScratch { width: w, height: h, img, mem });
        Ok(img)
    }

    fn ensure_display_slot(&mut self, slot: usize, w: u32, h: u32) -> Result<VkImage, String> {
        if let Some(ref ds) = self.display_slots[slot] {
            if ds.width == w && ds.height == h {
                return Ok(ds.img);
            }
        }
        let _ = self.flush_commands();
        if let Some(old) = self.display_slots[slot].take() {
            unsafe {
                (self.fns.destroy_image_view)(self.device, old.view, ptr::null());
                (self.fns.destroy_image)(self.device, old.img, ptr::null());
                (self.fns.free_memory)(self.device, old.mem, ptr::null());
            }
        }
        let (img, mem, view) = create_image_2d(
            &self.fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R8G8B8A8_UNORM,
            VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
            VK_IMAGE_ASPECT_COLOR_BIT,
        )?;
        self.display_slots[slot] = Some(VkDisplaySlot {
            width: w,
            height: h,
            img,
            mem,
            view,
            from_gpu_rt: false,
            flip_v: false,
            valid: false,
        });
        Ok(img)
    }

    /// ZERO-READBACK GPU-to-GPU 3x display snapshot (`vkCmdBlitImage` inside the active command buffer!).
    pub fn snapshot_target_for_display(&mut self, slot: usize, fb_vaddr: u32, flip_v: bool) -> bool {
        if slot >= 2 {
            return false;
        }
        let Some((src_img, src_layout, phys_w, phys_h)) = self.targets.get(&fb_vaddr).map(|rt| {
            (rt.color_img, rt.color_layout, rt.phys_w, rt.phys_h)
        }) else {
            return false;
        };
        let Ok(dst_img) = self.ensure_display_slot(slot, phys_w, phys_h) else {
            return false;
        };
        if self.ensure_cmd_open().is_err() {
            return false;
        }
        self.end_active_render_pass();
        let cb = self.cmd_buf;
        transition_image(&self.fns, cb, src_img, VK_IMAGE_ASPECT_COLOR_BIT, src_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        transition_image(&self.fns, cb, dst_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        let blit = VkImageBlit {
            srcSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            srcOffsets: [[0, 0, 0], [phys_w as i32, phys_h as i32, 1]],
            dstSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            dstOffsets: [[0, 0, 0], [phys_w as i32, phys_h as i32, 1]],
        };
        unsafe {
            (self.fns.cmd_blit_image)(cb, src_img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, dst_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &blit, 0);
        }
        transition_image(&self.fns, cb, src_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
        transition_image(&self.fns, cb, dst_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        if let Some(rt) = self.targets.get_mut(&fb_vaddr) {
            rt.color_layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
            rt.dirty = false;
        }
        if let Some(ds) = self.display_slots[slot].as_mut() {
            ds.from_gpu_rt = true;
            ds.flip_v = flip_v;
            ds.valid = true;
        }
        true
    }

    /// Upload a CPU-rendered 2D / Y2R landscape screen (`400x240` or `320x240` RGBA8) to a display slot.
    pub fn upload_2d_display_slot(&mut self, slot: usize, w: u32, h: u32, rgba: &[u8]) {
        if slot >= 2 || w == 0 || h == 0 {
            return;
        }
        let byte_len = (w as usize) * (h as usize) * 4;
        if byte_len == 0 || byte_len > self.staging_cap || rgba.len() < byte_len {
            return;
        }
        let Ok(dst_img) = self.ensure_display_slot(slot, w, h) else {
            return;
        };
        let mut off = (self.staging_cursor + 15) & !15;
        if off + byte_len > self.staging_cap {
            if self.flush_commands().is_err() {
                return;
            }
            off = 0;
        }
        unsafe {
            ptr::copy_nonoverlapping(rgba.as_ptr(), self.staging_ptr.add(off), byte_len);
        }
        self.staging_cursor = off + byte_len;
        if self.ensure_cmd_open().is_err() {
            return;
        }
        self.end_active_render_pass();
        let cb = self.cmd_buf;
        let copy = VkBufferImageCopy {
            bufferOffset: off as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            imageOffset: [0, 0, 0],
            imageExtent: VkExtent3D { width: w, height: h, depth: 1 },
        };
        transition_image(&self.fns, cb, dst_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        unsafe {
            (self.fns.cmd_copy_buffer_to_image)(cb, self.staging_buf, dst_img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &copy);
        }
        transition_image(&self.fns, cb, dst_img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        if let Some(ds) = self.display_slots[slot].as_mut() {
            ds.from_gpu_rt = false;
            ds.flip_v = false;
            ds.valid = true;
        }
    }

    fn destroy_swapchain(&self, sc: VkDisplaySwapchain) {
        unsafe {
            let _ = (self.fns.device_wait_idle)(self.device);
            for fb in sc.framebuffers {
                (self.fns.destroy_framebuffer)(self.device, fb, ptr::null());
            }
            for v in sc.views {
                (self.fns.destroy_image_view)(self.device, v, ptr::null());
            }
            if sc.pipeline != VK_NULL_HANDLE {
                (self.fns.destroy_pipeline)(self.device, sc.pipeline, ptr::null());
            }
            if sc.render_pass != VK_NULL_HANDLE {
                (self.fns.destroy_render_pass)(self.device, sc.render_pass, ptr::null());
            }
            if sc.img_avail_sem != VK_NULL_HANDLE {
                (self.fns.destroy_semaphore)(self.device, sc.img_avail_sem, ptr::null());
            }
            if sc.render_done_sem != VK_NULL_HANDLE {
                (self.fns.destroy_semaphore)(self.device, sc.render_done_sem, ptr::null());
            }
            if sc.fence != VK_NULL_HANDLE {
                (self.fns.destroy_fence)(self.device, sc.fence, ptr::null());
            }
            if sc.desc_pool != VK_NULL_HANDLE {
                (self.fns.destroy_descriptor_pool)(self.device, sc.desc_pool, ptr::null());
            }
            if sc.vtx_mem != VK_NULL_HANDLE {
                (self.fns.unmap_memory)(self.device, sc.vtx_mem);
                (self.fns.destroy_buffer)(self.device, sc.vtx_buf, ptr::null());
                (self.fns.free_memory)(self.device, sc.vtx_mem, ptr::null());
            }
            if let Some(f) = self.fns.destroy_swapchain_khr {
                if sc.swapchain != VK_NULL_HANDLE {
                    f(self.device, sc.swapchain, ptr::null());
                }
            }
            if let Some(f) = self.fns.destroy_surface_khr {
                if sc.surface != VK_NULL_HANDLE {
                    f(self.instance, sc.surface, ptr::null());
                }
            }
        }
    }

    /// Attach or detach an Android `ANativeWindow` for direct zero-readback Vulkan swapchain presentation.
    pub fn set_android_surface(&mut self, slot: usize, native_window: *mut c_void, req_w: u32, req_h: u32) -> Result<(), String> {
        if slot >= 2 {
            return Ok(());
        }
        let _ = self.flush_commands();
        if let Some(old) = self.swapchains[slot].take() {
            self.destroy_swapchain(old);
        }
        if native_window.is_null() || !self.wsi_enabled {
            return Ok(());
        }
        let sc = self.create_android_swapchain(native_window, req_w, req_h)?;
        self.swapchains[slot] = Some(sc);
        Ok(())
    }

    fn create_android_swapchain(&self, native_window: *mut c_void, req_w: u32, req_h: u32) -> Result<VkDisplaySwapchain, String> {
        let create_surf = self.fns.create_android_surface_khr.ok_or("no vkCreateAndroidSurfaceKHR")?;
        let get_caps = self.fns.get_surface_caps_khr.ok_or("no vkGetPhysicalDeviceSurfaceCapabilitiesKHR")?;
        let get_fmts = self.fns.get_surface_formats_khr.ok_or("no vkGetPhysicalDeviceSurfaceFormatsKHR")?;
        let create_sc = self.fns.create_swapchain_khr.ok_or("no vkCreateSwapchainKHR")?;
        let get_imgs = self.fns.get_swapchain_images_khr.ok_or("no vkGetSwapchainImagesKHR")?;

        let surf_ci = VkAndroidSurfaceCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR,
            pNext: ptr::null(),
            flags: 0,
            window: native_window,
        };
        let mut surface = VK_NULL_HANDLE;
        let rc = unsafe { create_surf(self.instance, &surf_ci, ptr::null(), &mut surface) };
        if rc != VK_SUCCESS || surface == VK_NULL_HANDLE {
            return Err(format!("vkCreateAndroidSurfaceKHR failed ({rc})"));
        }

        let mut caps = VkSurfaceCapabilitiesKHR::default();
        if unsafe { get_caps(self._phys, surface, &mut caps) } != VK_SUCCESS {
            return Err("vkGetPhysicalDeviceSurfaceCapabilitiesKHR failed".to_owned());
        }

        let mut fmt_count = 0u32;
        unsafe { get_fmts(self._phys, surface, &mut fmt_count, ptr::null_mut()) };
        let mut fmts = vec![VkSurfaceFormatKHR::default(); fmt_count.max(1) as usize];
        if fmt_count > 0 {
            unsafe { get_fmts(self._phys, surface, &mut fmt_count, fmts.as_mut_ptr()) };
        }
        let chosen = fmts
            .iter()
            .copied()
            .find(|f| f.format == VK_FORMAT_R8G8B8A8_UNORM)
            .or_else(|| fmts.iter().copied().find(|f| f.format == VK_FORMAT_B8G8R8A8_UNORM))
            .unwrap_or(VkSurfaceFormatKHR { format: VK_FORMAT_R8G8B8A8_UNORM, colorSpace: 0 });

        let extent = if req_w > 0 && req_h > 0 {
            [
                req_w.clamp(caps.minImageExtent[0].max(1), caps.maxImageExtent[0].max(1)),
                req_h.clamp(caps.minImageExtent[1].max(1), caps.maxImageExtent[1].max(1)),
            ]
        } else if caps.currentExtent[0] != u32::MAX && caps.currentExtent[0] > 0 && caps.currentExtent[1] > 0 {
            caps.currentExtent
        } else {
            [1280, 720]
        };
        let mut img_count = caps.minImageCount.max(3);
        if caps.maxImageCount > 0 && img_count > caps.maxImageCount {
            img_count = caps.maxImageCount;
        }
        let comp_alpha = if (caps.supportedCompositeAlpha & 1) != 0 {
            1 // OPAQUE
        } else if (caps.supportedCompositeAlpha & 8) != 0 {
            8 // INHERIT
        } else {
            1
        };
        let sc_ci = VkSwapchainCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
            pNext: ptr::null(),
            flags: 0,
            surface,
            minImageCount: img_count,
            imageFormat: chosen.format,
            imageColorSpace: chosen.colorSpace,
            imageExtent: extent,
            imageArrayLayers: 1,
            imageUsage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            imageSharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: ptr::null(),
            preTransform: 1, // VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR (let SurfaceFlinger rotate cleanly!)
            compositeAlpha: comp_alpha,
            presentMode: 2, // VK_PRESENT_MODE_FIFO_KHR (smooth tear-free vsync)
            clipped: 1,
            oldSwapchain: VK_NULL_HANDLE,
        };
        let mut swapchain = VK_NULL_HANDLE;
        let rc = unsafe { create_sc(self.device, &sc_ci, ptr::null(), &mut swapchain) };
        if rc != VK_SUCCESS || swapchain == VK_NULL_HANDLE {
            return Err(format!("vkCreateSwapchainKHR failed ({rc})"));
        }

        let mut sc_img_cnt = 0u32;
        unsafe { get_imgs(self.device, swapchain, &mut sc_img_cnt, ptr::null_mut()) };
        let mut images = vec![VK_NULL_HANDLE; sc_img_cnt as usize];
        unsafe { get_imgs(self.device, swapchain, &mut sc_img_cnt, images.as_mut_ptr()) };

        // Swapchain present render pass (LOAD_OP_CLEAR pure OLED black -> PRESENT_SRC_KHR)
        let att = VkAttachmentDescription {
            flags: 0,
            format: chosen.format,
            samples: 1,
            loadOp: 1, // CLEAR
            storeOp: 0, // STORE
            stencilLoadOp: 2,
            stencilStoreOp: 1,
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
            finalLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        };
        let col_ref = VkAttachmentReference { attachment: 0, layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        let subpass = VkSubpassDescription {
            flags: 0,
            pipelineBindPoint: 0,
            inputAttachmentCount: 0,
            pInputAttachments: ptr::null(),
            colorAttachmentCount: 1,
            pColorAttachments: &col_ref,
            pResolveAttachments: ptr::null(),
            pDepthStencilAttachment: ptr::null(),
            preserveAttachmentCount: 0,
            pPreserveAttachments: ptr::null(),
        };
        let deps = [
            VkSubpassDependency {
                srcSubpass: !0u32, // VK_SUBPASS_EXTERNAL
                dstSubpass: 0,
                srcStageMask: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                dstStageMask: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                srcAccessMask: 0,
                dstAccessMask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
                dependencyFlags: 0,
            },
            VkSubpassDependency {
                srcSubpass: 0,
                dstSubpass: !0u32, // VK_SUBPASS_EXTERNAL
                srcStageMask: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                dstStageMask: VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
                srcAccessMask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
                dstAccessMask: 0,
                dependencyFlags: 0,
            },
        ];
        let rp_ci = VkRenderPassCreateInfo {
            sType: VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            attachmentCount: 1,
            pAttachments: &att,
            subpassCount: 1,
            pSubpasses: &subpass,
            dependencyCount: deps.len() as u32,
            pDependencies: deps.as_ptr(),
        };
        let mut render_pass = VK_NULL_HANDLE;
        if unsafe { (self.fns.create_render_pass)(self.device, &rp_ci, ptr::null(), &mut render_pass) } != VK_SUCCESS {
            return Err("vkCreateRenderPass (present) failed".to_owned());
        }

        // Present graphics pipeline (4-vertex triangle strip, no vertex buffer!)
        let entry = CString::new("main").unwrap();
        let stages = [
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: 0x01,
                module: self.present_vert_mod,
                pName: entry.as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: 0x10,
                module: self.present_frag_mod,
                pName: entry.as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
        ];
        let vtx_binding = VkVertexInputBindingDescription {
            binding: 0,
            stride: 16, // [f32; 4] = (x, y, u, v)
            inputRate: 0,
        };
        let vtx_attrs = [
            VkVertexInputAttributeDescription { location: 0, binding: 0, format: VK_FORMAT_R32G32_SFLOAT, offset: 0 },
            VkVertexInputAttributeDescription { location: 1, binding: 0, format: VK_FORMAT_R32G32_SFLOAT, offset: 8 },
        ];
        let vi = VkPipelineVertexInputStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            vertexBindingDescriptionCount: 1,
            pVertexBindingDescriptions: &vtx_binding,
            vertexAttributeDescriptionCount: vtx_attrs.len() as u32,
            pVertexAttributeDescriptions: vtx_attrs.as_ptr(),
        };
        let ia = VkPipelineInputAssemblyStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            topology: 3, // VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST (matches proven draw_batch!)
            primitiveRestartEnable: 0,
        };
        let vp_state = VkPipelineViewportStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            viewportCount: 1,
            pViewports: ptr::null(),
            scissorCount: 1,
            pScissors: ptr::null(),
        };
        let rast = VkPipelineRasterizationStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthClampEnable: 0,
            rasterizerDiscardEnable: 0,
            polygonMode: 0,
            cullMode: 0,
            frontFace: 0,
            depthBiasEnable: 0,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let ms = VkPipelineMultisampleStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            rasterizationSamples: 1,
            sampleShadingEnable: 0,
            minSampleShading: 1.0,
            pSampleMask: ptr::null(),
            alphaToCoverageEnable: 0,
            alphaToOneEnable: 0,
        };
        let cb_att = VkPipelineColorBlendAttachmentState {
            blendEnable: 0,
            srcColorBlendFactor: 1,
            dstColorBlendFactor: 0,
            colorBlendOp: 0,
            srcAlphaBlendFactor: 1,
            dstAlphaBlendFactor: 0,
            alphaBlendOp: 0,
            colorWriteMask: 0xF,
        };
        let cb = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            logicOpEnable: 0,
            logicOp: 3,
            attachmentCount: 1,
            pAttachments: &cb_att,
            blendConstants: [0.0; 4],
        };
        let dyn_states = [0u32, 1u32];
        let dyn_ci = VkPipelineDynamicStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            dynamicStateCount: 2,
            pDynamicStates: dyn_states.as_ptr(),
        };
        let ds_state = VkPipelineDepthStencilStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthTestEnable: 0,
            depthWriteEnable: 0,
            depthCompareOp: 7,
            depthBoundsTestEnable: 0,
            stencilTestEnable: 0,
            front: unsafe { std::mem::zeroed() },
            back: unsafe { std::mem::zeroed() },
            minDepthBounds: 0.0,
            maxDepthBounds: 1.0,
        };
        let gp_ci = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            stageCount: 2,
            pStages: stages.as_ptr(),
            pVertexInputState: &vi,
            pInputAssemblyState: &ia,
            pTessellationState: ptr::null(),
            pViewportState: &vp_state,
            pRasterizationState: &rast,
            pMultisampleState: &ms,
            pDepthStencilState: &ds_state,
            pColorBlendState: &cb,
            pDynamicState: &dyn_ci,
            layout: self.present_pipe_layout,
            renderPass: render_pass,
            subpass: 0,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        if unsafe { (self.fns.create_graphics_pipelines)(self.device, self.pipeline_cache, 1, &gp_ci, ptr::null(), &mut pipeline) } != VK_SUCCESS {
            return Err("vkCreateGraphicsPipelines (present) failed".to_owned());
        }

        let mut views = Vec::with_capacity(images.len());
        let mut framebuffers = Vec::with_capacity(images.len());
        for &img in &images {
            let iv_ci = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                image: img,
                viewType: 1, // 2D
                format: chosen.format,
                components: [0; 4],
                subresourceRange: VkImageSubresourceRange {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
            };
            let mut view = VK_NULL_HANDLE;
            if unsafe { (self.fns.create_image_view)(self.device, &iv_ci, ptr::null(), &mut view) } != VK_SUCCESS {
                return Err("vkCreateImageView (swapchain) failed".to_owned());
            }
            let fb_ci = VkFramebufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                renderPass: render_pass,
                attachmentCount: 1,
                pAttachments: &view,
                width: extent[0],
                height: extent[1],
                layers: 1,
            };
            let mut fb = VK_NULL_HANDLE;
            if unsafe { (self.fns.create_framebuffer)(self.device, &fb_ci, ptr::null(), &mut fb) } != VK_SUCCESS {
                return Err("vkCreateFramebuffer (swapchain) failed".to_owned());
            }
            views.push(view);
            framebuffers.push(fb);
        }

        let sem_ci = VkSemaphoreCreateInfo { sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, pNext: ptr::null(), flags: 0 };
        let mut img_avail_sem = VK_NULL_HANDLE;
        let mut render_done_sem = VK_NULL_HANDLE;
        unsafe {
            (self.fns.create_semaphore)(self.device, &sem_ci, ptr::null(), &mut img_avail_sem);
            (self.fns.create_semaphore)(self.device, &sem_ci, ptr::null(), &mut render_done_sem);
        }
        let f_ci = VkFenceCreateInfo { sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, pNext: ptr::null(), flags: 1 };
        let mut fence = VK_NULL_HANDLE;
        unsafe { (self.fns.create_fence)(self.device, &f_ci, ptr::null(), &mut fence) };
        let cb_ai = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: ptr::null(),
            commandPool: self.cmd_pool,
            level: 0,
            commandBufferCount: 1,
        };
        let mut cmd_buf = ptr::null_mut();
        unsafe { (self.fns.allocate_command_buffers)(self.device, &cb_ai, &mut cmd_buf) };
        let dp_sz = VkDescriptorPoolSize { ty: 1, descriptorCount: 1 };
        let dp_ci = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            maxSets: 1,
            poolSizeCount: 1,
            pPoolSizes: &dp_sz,
        };
        let mut desc_pool = VK_NULL_HANDLE;
        if unsafe { (self.fns.create_descriptor_pool)(self.device, &dp_ci, ptr::null(), &mut desc_pool) } != VK_SUCCESS {
            return Err("vkCreateDescriptorPool (swapchain) failed".to_owned());
        }
        let ds_ai = VkDescriptorSetAllocateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: ptr::null(),
            descriptorPool: desc_pool,
            descriptorSetCount: 1,
            pSetLayouts: &self.present_desc_layout,
        };
        let mut desc_set = VK_NULL_HANDLE;
        if unsafe { (self.fns.allocate_descriptor_sets)(self.device, &ds_ai, &mut desc_set) } != VK_SUCCESS {
            return Err("vkAllocateDescriptorSets (swapchain) failed".to_owned());
        }

        let (vtx_buf, vtx_mem, vtx_ptr) = create_host_buffer(
            &self.fns,
            self.device,
            &self.mem_props,
            256,
            VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
        )?;

        Ok(VkDisplaySwapchain {
            native_window,
            surface,
            swapchain,
            format: chosen.format,
            extent,
            render_pass,
            pipeline,
            images,
            views,
            framebuffers,
            img_avail_sem,
            render_done_sem,
            fence,
            cmd_buf,
            desc_pool,
            desc_set,
            vtx_buf,
            vtx_mem,
            vtx_ptr,
            needs_recreate: false,
        })
    }

    /// Directly present top & bottom 3x GPU display slots to attached Android `VkSwapchain`s (ZERO CPU readback!).
    pub fn present_displays(&mut self, swap_screens: bool) {
        if !self.wsi_enabled {
            return;
        }
        let _ = self.flush_commands();
        let (Some(acquire_fn), Some(present_fn)) = (self.fns.acquire_next_image_khr, self.fns.queue_present_khr) else {
            return;
        };

        for disp_slot in 0..2usize {
            let src_slot = if swap_screens { 1 - disp_slot } else { disp_slot };
            let Some((tex_view, from_gpu_rt, flip_v)) = self.display_slots[src_slot].as_ref().filter(|d| d.valid).map(|d| (d.view, d.from_gpu_rt, d.flip_v)) else {
                continue;
            };

            if self.swapchains[disp_slot].as_ref().map(|s| s.needs_recreate).unwrap_or(false) {
                if let Some(old) = self.swapchains[disp_slot].take() {
                    let nw = old.native_window;
                    let ext = old.extent;
                    self.destroy_swapchain(old);
                    if !nw.is_null() {
                        if let Ok(recreated) = self.create_android_swapchain(nw, ext[0], ext[1]) {
                            self.swapchains[disp_slot] = Some(recreated);
                        }
                    }
                }
            }
            let Some(sc) = self.swapchains[disp_slot].as_mut() else {
                continue;
            };

            unsafe {
                (self.fns.wait_for_fences)(self.device, 1, &sc.fence, 1, 2_000_000_000);
            }
            let mut img_idx = 0u32;
            let acq_rc = unsafe { acquire_fn(self.device, sc.swapchain, 2_000_000_000, sc.img_avail_sem, VK_NULL_HANDLE, &mut img_idx) };
            if acq_rc == VK_ERROR_OUT_OF_DATE_KHR {
                sc.needs_recreate = true;
                continue;
            }
            if acq_rc != VK_SUCCESS && acq_rc != VK_SUBOPTIMAL_KHR {
                continue;
            }
            if (img_idx as usize) >= sc.framebuffers.len() {
                continue;
            }

            // Update this swapchain's private descriptor set (guaranteed idle after wait_for_fences!)
            let ds = sc.desc_set;
            let img_info = VkDescriptorImageInfo {
                sampler: self.sampler_linear,
                imageView: tex_view,
                imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            };
            let write = VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: ptr::null(),
                dstSet: ds,
                dstBinding: 0,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: 1,
                pImageInfo: &img_info,
                pBufferInfo: ptr::null(),
                pTexelBufferView: ptr::null(),
            };
            unsafe { (self.fns.update_descriptor_sets)(self.device, 1, &write, 0, ptr::null()) };

            // Aspect-preserving letterbox NDC rect (5:3 for top 3DS screen, 4:3 for bottom 3DS screen)
            let src_aspect = if src_slot == 0 { 400.0f32 / 240.0 } else { 320.0f32 / 240.0 };
            let dst_aspect = (sc.extent[0].max(1) as f32) / (sc.extent[1].max(1) as f32);
            let (sx, sy) = if dst_aspect > src_aspect {
                (src_aspect / dst_aspect, 1.0f32)
            } else {
                (1.0f32, dst_aspect / src_aspect)
            };
            // Write 6-vertex TRIANGLE_LIST quad directly into per-swapchain vertex buffer (zero push constants!)
            let map_uv = |ou: f32, ov: f32| -> [f32; 2] {
                if from_gpu_rt {
                    let ru = 1.0 - ov;
                    let rv = if flip_v { 1.0 - ou } else { ou };
                    [ru, rv]
                } else {
                    [ou, ov]
                }
            };
            let uv_tl = map_uv(0.0, 0.0);
            let uv_tr = map_uv(1.0, 0.0);
            let uv_bl = map_uv(0.0, 1.0);
            let uv_br = map_uv(1.0, 1.0);
            let quad: [[f32; 4]; 6] = [
                [-sx, -sy, uv_tl[0], uv_tl[1]],
                [ sx, -sy, uv_tr[0], uv_tr[1]],
                [-sx,  sy, uv_bl[0], uv_bl[1]],
                [ sx, -sy, uv_tr[0], uv_tr[1]],
                [ sx,  sy, uv_br[0], uv_br[1]],
                [-sx,  sy, uv_bl[0], uv_bl[1]],
            ];
            unsafe {
                ptr::copy_nonoverlapping(quad.as_ptr() as *const u8, sc.vtx_ptr, std::mem::size_of_val(&quad));
            }

            let cb = sc.cmd_buf;
            unsafe {
                let _ = (self.fns.reset_command_buffer)(cb, 0);
                let bi = VkCommandBufferBeginInfo { sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, pNext: ptr::null(), flags: 0x01, pInheritanceInfo: ptr::null() };
                let _ = (self.fns.begin_command_buffer)(cb, &bi);
                let clear_col = [0.0f32, 0.0, 0.0, 1.0];
                let rp_bi = VkRenderPassBeginInfo {
                    sType: VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                    pNext: ptr::null(),
                    renderPass: sc.render_pass,
                    framebuffer: sc.framebuffers[img_idx as usize],
                    renderArea: VkRect2D { offset: [0, 0], extent: sc.extent },
                    clearValueCount: 1,
                    pClearValues: &clear_col,
                };
                (self.fns.cmd_begin_render_pass)(cb, &rp_bi, 0);
                let vp = VkViewport {
                    x: 0.0,
                    y: 0.0,
                    width: sc.extent[0] as f32,
                    height: sc.extent[1] as f32,
                    minDepth: 0.0,
                    maxDepth: 1.0,
                };
                let sc_rect = VkRect2D { offset: [0, 0], extent: sc.extent };
                let zero_off: u64 = 0;
                (self.fns.cmd_bind_pipeline)(cb, 0, sc.pipeline);
                (self.fns.cmd_set_viewport)(cb, 0, 1, &vp);
                (self.fns.cmd_set_scissor)(cb, 0, 1, &sc_rect);
                (self.fns.cmd_bind_descriptor_sets)(cb, 0, self.present_pipe_layout, 0, 1, &ds, 0, ptr::null());
                (self.fns.cmd_bind_vertex_buffers)(cb, 0, 1, &sc.vtx_buf, &zero_off);
                (self.fns.cmd_draw)(cb, 6, 1, 0, 0);
                (self.fns.cmd_end_render_pass)(cb);
                let _ = (self.fns.end_command_buffer)(cb);

                let wait_stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
                let si = VkSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
                    pNext: ptr::null(),
                    waitSemaphoreCount: 1,
                    pWaitSemaphores: &sc.img_avail_sem,
                    pWaitDstStageMask: &wait_stage,
                    commandBufferCount: 1,
                    pCommandBuffers: &cb,
                    signalSemaphoreCount: 1,
                    pSignalSemaphores: &sc.render_done_sem,
                };
                (self.fns.reset_fences)(self.device, 1, &sc.fence);
                if (self.fns.queue_submit)(self.queue, 1, &si, sc.fence) == VK_SUCCESS {
                    let pi = VkPresentInfoKHR {
                        sType: VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                        pNext: ptr::null(),
                        waitSemaphoreCount: 1,
                        pWaitSemaphores: &sc.render_done_sem,
                        swapchainCount: 1,
                        pSwapchains: &sc.swapchain,
                        pImageIndices: &img_idx,
                        pResults: ptr::null_mut(),
                    };
                    let rc_pres = present_fn(self.queue, &pi);
                    if rc_pres == VK_ERROR_OUT_OF_DATE_KHR {
                        sc.needs_recreate = true;
                    } else if rc_pres == VK_SUCCESS || rc_pres == VK_SUBOPTIMAL_KHR {
                        self.gpu_direct_presents = self.gpu_direct_presents.wrapping_add(1);
                    }
                }
            }
        }
    }
}

impl Drop for VulkanPicaBackend {
    fn drop(&mut self) {
        self.save_pipeline_cache_and_keys(&self.pipeline_cache_dir);
        let _ = self.flush_commands();
        for slot in 0..2 {
            if let Some(sc) = self.swapchains[slot].take() {
                self.destroy_swapchain(sc);
            }
            if let Some(ds) = self.display_slots[slot].take() {
                unsafe {
                    (self.fns.destroy_image_view)(self.device, ds.view, ptr::null());
                    (self.fns.destroy_image)(self.device, ds.img, ptr::null());
                    (self.fns.free_memory)(self.device, ds.mem, ptr::null());
                }
            }
        }
        if let Some(s) = self.blit_scratch.take() {
            unsafe {
                (self.fns.destroy_image)(self.device, s.img, ptr::null());
                (self.fns.free_memory)(self.device, s.mem, ptr::null());
            }
        }
        unsafe {
            let _ = (self.fns.device_wait_idle)(self.device);
        }
        let targets: Vec<VkRenderTarget> = self.targets.drain().map(|(_, v)| v).collect();
        for rt in targets {
            self.destroy_render_target(rt);
        }
        self.clear_texture_cache();
        let dummy = std::mem::replace(
            &mut self.dummy_tex,
            VkCachedTexture { fingerprint: 0, width: 0, height: 0, img: 0, mem: 0, view: 0 },
        );
        self.destroy_cached_texture(dummy);
        for (_, p) in self.pipelines.drain() {
            unsafe { (self.fns.destroy_pipeline)(self.device, p, ptr::null()) };
        }
        unsafe {
            (self.fns.unmap_memory)(self.device, self.vtx_mem);
            (self.fns.destroy_buffer)(self.device, self.vtx_buf, ptr::null());
            (self.fns.free_memory)(self.device, self.vtx_mem, ptr::null());
            (self.fns.unmap_memory)(self.device, self.ubo_mem);
            (self.fns.destroy_buffer)(self.device, self.ubo_buf, ptr::null());
            (self.fns.free_memory)(self.device, self.ubo_mem, ptr::null());
            (self.fns.unmap_memory)(self.device, self.staging_mem);
            (self.fns.destroy_buffer)(self.device, self.staging_buf, ptr::null());
            (self.fns.free_memory)(self.device, self.staging_mem, ptr::null());
            (self.fns.destroy_sampler)(self.device, self.sampler_nearest, ptr::null());
            (self.fns.destroy_sampler)(self.device, self.sampler_linear, ptr::null());
            (self.fns.destroy_shader_module)(self.device, self.vert_mod, ptr::null());
            (self.fns.destroy_shader_module)(self.device, self.frag_mod, ptr::null());
            (self.fns.destroy_shader_module)(self.device, self.frag_wbuf_mod, ptr::null());
            (self.fns.destroy_shader_module)(self.device, self.present_vert_mod, ptr::null());
            (self.fns.destroy_shader_module)(self.device, self.present_frag_mod, ptr::null());
            (self.fns.destroy_pipeline_layout)(self.device, self.present_pipe_layout, ptr::null());
            (self.fns.destroy_descriptor_pool)(self.device, self.present_desc_pool, ptr::null());
            (self.fns.destroy_descriptor_set_layout)(self.device, self.present_desc_layout, ptr::null());
            if self.pipeline_cache != VK_NULL_HANDLE {
                (self.fns.destroy_pipeline_cache)(self.device, self.pipeline_cache, ptr::null());
            }
            (self.fns.destroy_pipeline_layout)(self.device, self.pipe_layout, ptr::null());
            (self.fns.destroy_descriptor_pool)(self.device, self.desc_pool, ptr::null());
            (self.fns.destroy_descriptor_set_layout)(self.device, self.desc_layout, ptr::null());
            (self.fns.destroy_render_pass)(self.device, self.render_pass, ptr::null());
            (self.fns.destroy_fence)(self.device, self.fence, ptr::null());
            (self.fns.destroy_command_pool)(self.device, self.cmd_pool, ptr::null());
            (self.fns.destroy_device)(self.device, ptr::null());
            (self.fns.destroy_instance)(self.instance, ptr::null());
        }
    }
}

// ── Custom AdrenoTools / Turnip .zip Driver Extractor ──────────────────────────────────────

fn prepare_custom_driver_so(driver_path: &Path, cache_dir: &Path) -> Result<(PathBuf, String), String> {
    if !driver_path.is_file() {
        return Err(format!("Driver file not found: {}", driver_path.display()));
    }
    let ext = driver_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "so" || ext == "dll" || ext == "dylib" {
        let label = driver_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Custom Driver")
            .to_owned();
        return Ok((driver_path.to_path_buf(), label));
    }
    if ext != "zip" {
        return Err(format!("Unsupported driver format: {ext}"));
    }

    let file = fs::File::open(driver_path).map_err(|e| format!("open zip: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("parse zip: {e}"))?;

    let mut lib_name: Option<String> = None;
    let mut meta_name: Option<String> = None;
    if let Ok(mut meta) = archive.by_name("meta.json") {
        let mut s = String::new();
        let _ = meta.read_to_string(&mut s);
        if let Some(v) = extract_json_str(&s, "libraryName") {
            lib_name = Some(v);
        }
        if let Some(v) = extract_json_str(&s, "name") {
            meta_name = Some(v);
        }
    }

    let stem = driver_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom_vk");
    let extract_dir = cache_dir.join("vk_drivers").join(stem);
    let _ = fs::create_dir_all(&extract_dir);

    let mut chosen_so: Option<PathBuf> = None;
    for i in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(i) else {
            continue;
        };
        let name = entry.name().to_owned();
        if !name.ends_with(".so") {
            continue;
        }
        let fname = Path::new(&name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("driver.so");
        let dst = extract_dir.join(fname);
        if !dst.is_file() {
            let mut bytes = Vec::new();
            if entry.read_to_end(&mut bytes).is_ok() {
                let _ = fs::write(&dst, &bytes);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o755));
                }
            }
        }
        if lib_name.as_deref() == Some(fname) || chosen_so.is_none() {
            chosen_so = Some(dst);
        }
    }

    let so_path = chosen_so.ok_or_else(|| "No .so driver found in zip".to_owned())?;
    let label = meta_name.unwrap_or_else(|| stem.to_owned());
    Ok((so_path, label))
}

fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let idx = json.find(&pat)? + pat.len();
    let rest = &json[idx..];
    let colon = rest.find(':')? + 1;
    let after = rest[colon..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let body = &after[1..];
    let end = body.find('"')?;
    Some(body[..end].to_owned())
}

// ── Vulkan Helper Functions ───────────────────────────────────────────────────────────────

fn find_memory_type(props: &VkPhysicalDeviceMemoryProperties, type_bits: u32, req_flags: u32) -> Result<u32, String> {
    for i in 0..props.memoryTypeCount.min(32) {
        if (type_bits & (1 << i)) != 0 && (props.memoryTypes[i as usize].propertyFlags & req_flags) == req_flags {
            return Ok(i);
        }
    }
    Err(format!("No matching Vulkan memory type (bits={type_bits:#x}, flags={req_flags:#x})"))
}

fn create_host_buffer(
    fns: &VkFns,
    device: VkDevice,
    mem_props: &VkPhysicalDeviceMemoryProperties,
    size: usize,
    usage: VkFlags,
) -> Result<(VkBuffer, VkDeviceMemory, *mut u8), String> {
    let ci = VkBufferCreateInfo {
        sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        size: size as u64,
        usage,
        sharingMode: 0,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: ptr::null(),
    };
    let mut buf = VK_NULL_HANDLE;
    if unsafe { (fns.create_buffer)(device, &ci, ptr::null(), &mut buf) } != VK_SUCCESS {
        return Err("vkCreateBuffer failed".to_owned());
    }
    let mut req: VkMemoryRequirements = unsafe { std::mem::zeroed() };
    unsafe { (fns.get_buffer_memory_requirements)(device, buf, &mut req) };
    let mt = find_memory_type(
        mem_props,
        req.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    )?;
    let ai = VkMemoryAllocateInfo {
        sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        pNext: ptr::null(),
        allocationSize: req.size,
        memoryTypeIndex: mt,
    };
    let mut mem = VK_NULL_HANDLE;
    if unsafe { (fns.allocate_memory)(device, &ai, ptr::null(), &mut mem) } != VK_SUCCESS {
        return Err("vkAllocateMemory(buffer) failed".to_owned());
    }
    if unsafe { (fns.bind_buffer_memory)(device, buf, mem, 0) } != VK_SUCCESS {
        return Err("vkBindBufferMemory failed".to_owned());
    }
    let mut mapped: *mut c_void = ptr::null_mut();
    if unsafe { (fns.map_memory)(device, mem, 0, size as u64, 0, &mut mapped) } != VK_SUCCESS {
        return Err("vkMapMemory failed".to_owned());
    }
    Ok((buf, mem, mapped as *mut u8))
}

#[allow(clippy::too_many_arguments)]
fn create_image_2d(
    fns: &VkFns,
    device: VkDevice,
    mem_props: &VkPhysicalDeviceMemoryProperties,
    width: u32,
    height: u32,
    format: u32,
    usage: VkFlags,
    aspect: VkFlags,
) -> Result<(VkImage, VkDeviceMemory, VkImageView), String> {
    let ci = VkImageCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        imageType: 1, // 2D
        format,
        extent: VkExtent3D { width, height, depth: 1 },
        mipLevels: 1,
        arrayLayers: 1,
        samples: 1,
        tiling: 0, // OPTIMAL
        usage,
        sharingMode: 0,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: ptr::null(),
        initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
    };
    let mut img = VK_NULL_HANDLE;
    if unsafe { (fns.create_image)(device, &ci, ptr::null(), &mut img) } != VK_SUCCESS {
        return Err("vkCreateImage failed".to_owned());
    }
    let mut req: VkMemoryRequirements = unsafe { std::mem::zeroed() };
    unsafe { (fns.get_image_memory_requirements)(device, img, &mut req) };
    let mt = find_memory_type(mem_props, req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
        .or_else(|_| find_memory_type(mem_props, req.memoryTypeBits, 0))?;
    let ai = VkMemoryAllocateInfo {
        sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        pNext: ptr::null(),
        allocationSize: req.size,
        memoryTypeIndex: mt,
    };
    let mut mem = VK_NULL_HANDLE;
    if unsafe { (fns.allocate_memory)(device, &ai, ptr::null(), &mut mem) } != VK_SUCCESS {
        return Err("vkAllocateMemory(image) failed".to_owned());
    }
    if unsafe { (fns.bind_image_memory)(device, img, mem, 0) } != VK_SUCCESS {
        return Err("vkBindImageMemory failed".to_owned());
    }
    let iv_ci = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        image: img,
        viewType: 1, // 2D
        format,
        components: [0, 0, 0, 0],
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    let mut view = VK_NULL_HANDLE;
    if unsafe { (fns.create_image_view)(device, &iv_ci, ptr::null(), &mut view) } != VK_SUCCESS {
        return Err("vkCreateImageView failed".to_owned());
    }
    Ok((img, mem, view))
}

fn create_shader_module(fns: &VkFns, device: VkDevice, bytes: &[u8]) -> Result<VkShaderModule, String> {
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let ci = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        codeSize: words.len() * 4,
        pCode: words.as_ptr(),
    };
    let mut m = VK_NULL_HANDLE;
    if unsafe { (fns.create_shader_module)(device, &ci, ptr::null(), &mut m) } != VK_SUCCESS {
        return Err("vkCreateShaderModule failed".to_owned());
    }
    Ok(m)
}

fn create_sampler(fns: &VkFns, device: VkDevice, filter: u32) -> Result<VkSampler, String> {
    let ci = VkSamplerCreateInfo {
        sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        magFilter: filter,
        minFilter: filter,
        mipmapMode: 0,
        addressModeU: 0, // REPEAT
        addressModeV: 0,
        addressModeW: 0,
        mipLodBias: 0.0,
        anisotropyEnable: 0,
        maxAnisotropy: 1.0,
        compareEnable: 0,
        compareOp: 7,
        minLod: 0.0,
        maxLod: 0.0,
        borderColor: 0,
        unnormalizedCoordinates: 0,
    };
    let mut s = VK_NULL_HANDLE;
    if unsafe { (fns.create_sampler)(device, &ci, ptr::null(), &mut s) } != VK_SUCCESS {
        return Err("vkCreateSampler failed".to_owned());
    }
    Ok(s)
}

fn transition_image(
    fns: &VkFns,
    cb: VkCommandBuffer,
    image: VkImage,
    aspect: VkFlags,
    old_layout: u32,
    new_layout: u32,
) {
    let barrier = VkImageMemoryBarrier {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        pNext: ptr::null(),
        srcAccessMask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT | VK_ACCESS_TRANSFER_READ_BIT,
        dstAccessMask: VK_ACCESS_COLOR_ATTACHMENT_READ_BIT
            | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT
            | VK_ACCESS_SHADER_READ_BIT
            | VK_ACCESS_TRANSFER_READ_BIT
            | VK_ACCESS_TRANSFER_WRITE_BIT
            | VK_ACCESS_HOST_READ_BIT,
        oldLayout: old_layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: !0u32,
        dstQueueFamilyIndex: !0u32,
        image,
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    unsafe {
        (fns.cmd_pipeline_barrier)(
            cb,
            VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
            VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
            0,
            0,
            ptr::null(),
            0,
            ptr::null(),
            1,
            &barrier,
        );
    }
}

fn pica_to_vk_compare(f: u32) -> u32 {
    match f & 7 {
        0 => 0, // NEVER
        1 => 7, // ALWAYS
        2 => 2, // EQUAL
        3 => 5, // NOT_EQUAL
        4 => 1, // LESS
        5 => 3, // LESS_OR_EQUAL
        6 => 4, // GREATER
        _ => 6, // GREATER_OR_EQUAL
    }
}

fn pica_to_vk_blend_factor(f: u32) -> u32 {
    match f & 0xF {
        0 => 0,  // ZERO
        1 => 1,  // ONE
        2 => 2,  // SRC_COLOR
        3 => 3,  // ONE_MINUS_SRC_COLOR
        4 => 4,  // DST_COLOR
        5 => 5,  // ONE_MINUS_DST_COLOR
        6 => 6,  // SRC_ALPHA
        7 => 7,  // ONE_MINUS_SRC_ALPHA
        8 => 8,  // DST_ALPHA
        9 => 9,  // ONE_MINUS_DST_ALPHA
        10 => 10, // CONSTANT_COLOR
        11 => 11, // ONE_MINUS_CONSTANT_COLOR
        12 => 12, // CONSTANT_ALPHA
        13 => 13, // ONE_MINUS_CONSTANT_ALPHA
        14 => 14, // SRC_ALPHA_SATURATE
        _ => 1,
    }
}

fn pica_to_vk_blend_op(op: u32) -> u32 {
    match op & 7 {
        1 => 1, // SUBTRACT
        2 => 2, // REVERSE_SUBTRACT
        3 => 3, // MIN
        4 => 4, // MAX
        _ => 0, // ADD
    }
}
