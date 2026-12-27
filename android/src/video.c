#define VK_USE_PLATFORM_ANDROID_KHR
#include <android/hardware_buffer_jni.h>
#include <android/log.h>
#include <android/native_window_jni.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "GalleryBench", __VA_ARGS__)
#define CHECK(call)                  \
    do {                             \
        VkResult r = (call);         \
        if (r != VK_SUCCESS) {       \
            LOG("%s: %d", #call, r); \
            goto fail;               \
        }                            \
    } while (0)
#define REQUIRE(cond)                      \
    do {                                   \
        if (!(cond)) {                     \
            LOG("Unsupported: %s", #cond); \
            goto fail;                     \
        }                                  \
    } while (0)
#define MAX_SWAP 8
#define MAX_IMAGES 32
static const uint32_t vert[] =
#include "vert.inc"
    ;
static const uint32_t frag[] =
#include "frag.inc"
    ;

typedef struct {
    uint64_t id;
    VkDeviceMemory memory;
    VkImage image;
    VkImageView view;
} Slot;

typedef struct {
    VkInstance instance;
    VkPhysicalDevice gpu;
    VkSurfaceKHR surface;
    VkDevice device;
    VkQueue queue;
    uint32_t family;
    VkSwapchainKHR swap;
    VkExtent2D size;
    VkRenderPass pass;
    VkFramebuffer framebuffer[MAX_SWAP];
    VkImageView views[MAX_SWAP];
    VkSemaphore done[MAX_SWAP], acquired;
    VkCommandPool pool;
    VkCommandBuffer cmd;
    VkFence fence;
    VkSamplerYcbcrConversion conversion;
    VkSampler sampler;
    VkDescriptorSetLayout layout;
    VkDescriptorPool descriptors;
    VkDescriptorSet set;
    VkPipelineLayout pl;
    VkPipeline pipeline;
    VkShaderModule shaders[2];
    PFN_vkGetAndroidHardwareBufferPropertiesANDROID properties;
    Slot slots[MAX_IMAGES];
    unsigned next;
    uint64_t format;
    VkQueryPool queries;
    float period;
    unsigned frames;
    double sum;
} Video;

static void clear_slot(VkDevice d, Slot *slot) {
    vkDestroyImageView(d, slot->view, NULL);
    vkDestroyImage(d, slot->image, NULL);
    vkFreeMemory(d, slot->memory, NULL);
    memset(slot, 0, sizeof(*slot));
}

void video_close(Video *v) {
    if (!v) return;
    VkDevice d = v->device;
    if (d) {
        vkDeviceWaitIdle(d);
        vkDestroyCommandPool(d, v->pool, NULL);
        vkDestroyQueryPool(d, v->queries, NULL);
        vkDestroyFence(d, v->fence, NULL);
        vkDestroySemaphore(d, v->acquired, NULL);
        vkDestroyPipeline(d, v->pipeline, NULL);
        for (int i = 0; i < 2; i++) vkDestroyShaderModule(d, v->shaders[i], NULL);
        vkDestroyPipelineLayout(d, v->pl, NULL);
        vkDestroyDescriptorPool(d, v->descriptors, NULL);
        vkDestroyDescriptorSetLayout(d, v->layout, NULL);
        for (int i = 0; i < MAX_IMAGES; i++) clear_slot(d, v->slots + i);
        vkDestroySampler(d, v->sampler, NULL);
        vkDestroySamplerYcbcrConversion(d, v->conversion, NULL);
        for (int i = 0; i < MAX_SWAP; i++) {
            vkDestroySemaphore(d, v->done[i], NULL);
            vkDestroyFramebuffer(d, v->framebuffer[i], NULL);
            vkDestroyImageView(d, v->views[i], NULL);
        }
        vkDestroyRenderPass(d, v->pass, NULL);
        vkDestroySwapchainKHR(d, v->swap, NULL);
        vkDestroyDevice(d, NULL);
    }
    if (v->instance) {
        vkDestroySurfaceKHR(v->instance, v->surface, NULL);
        vkDestroyInstance(v->instance, NULL);
    }
    free(v);
}

Video *video_open(JNIEnv *env, jobject surface, int bench) {
    Video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    const char *extensions[] = {"VK_KHR_surface", "VK_KHR_android_surface"};
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                             .apiVersion = VK_API_VERSION_1_1};
    VkInstanceCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                               .pApplicationInfo = &app,
                               .enabledExtensionCount = 2,
                               .ppEnabledExtensionNames = extensions};
    CHECK(vkCreateInstance(&ci, NULL, &v->instance));
    ANativeWindow *window = ANativeWindow_fromSurface(env, surface);
    REQUIRE(window);
    VkAndroidSurfaceCreateInfoKHR sci = {.sType = VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR,
                                         .window = window};
    VkResult result = vkCreateAndroidSurfaceKHR(v->instance, &sci, NULL, &v->surface);
    ANativeWindow_release(window);
    CHECK(result);
    uint32_t n = 1;
    CHECK(vkEnumeratePhysicalDevices(v->instance, &n, &v->gpu));
    REQUIRE(n);
    VkQueueFamilyProperties families[16];
    n = 16;
    vkGetPhysicalDeviceQueueFamilyProperties(v->gpu, &n, families);
    for (; v->family < n; v->family++) {
        VkBool32 supported;
        CHECK(vkGetPhysicalDeviceSurfaceSupportKHR(v->gpu, v->family, v->surface, &supported));
        if (supported && (families[v->family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) break;
    }
    REQUIRE(v->family < n);
    float priority = 1;
    VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                   .queueFamilyIndex = v->family,
                                   .queueCount = 1,
                                   .pQueuePriorities = &priority};
    const char *ext[] = {"VK_KHR_swapchain", "VK_ANDROID_external_memory_android_hardware_buffer",
                         "VK_EXT_queue_family_foreign"};
    VkPhysicalDeviceSamplerYcbcrConversionFeatures y = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES,
        .samplerYcbcrConversion = 1};
    VkDeviceCreateInfo dc = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                             .pNext = &y,
                             .queueCreateInfoCount = 1,
                             .pQueueCreateInfos = &qci,
                             .enabledExtensionCount = 3,
                             .ppEnabledExtensionNames = ext};
    CHECK(vkCreateDevice(v->gpu, &dc, NULL, &v->device));
    VkDevice d = v->device;
    vkGetDeviceQueue(d, v->family, 0, &v->queue);
    v->properties = (PFN_vkGetAndroidHardwareBufferPropertiesANDROID)vkGetDeviceProcAddr(
        d, "vkGetAndroidHardwareBufferPropertiesANDROID");
    REQUIRE(v->properties);
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(v->gpu, &props);
    if (bench && families[v->family].timestampValidBits == 64) {
        v->period = props.limits.timestampPeriod;
        VkQueryPoolCreateInfo qc = {.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                    .queryType = VK_QUERY_TYPE_TIMESTAMP,
                                    .queryCount = 2};
        CHECK(vkCreateQueryPool(d, &qc, NULL, &v->queries));
    }
    VkSurfaceCapabilitiesKHR caps;
    CHECK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(v->gpu, v->surface, &caps));
    v->size = caps.currentExtent;
    REQUIRE(caps.supportedTransforms & VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR);
    VkSwapchainCreateInfoKHR swap = {.sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                                     .surface = v->surface,
                                     .minImageCount = caps.minImageCount,
                                     .imageFormat = VK_FORMAT_R8G8B8A8_UNORM,
                                     .imageColorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR,
                                     .imageExtent = v->size,
                                     .imageArrayLayers = 1,
                                     .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                                     .preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
                                     .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
                                     .presentMode = VK_PRESENT_MODE_FIFO_KHR,
                                     .clipped = 1};
    CHECK(vkCreateSwapchainKHR(d, &swap, NULL, &v->swap));
    VkAttachmentDescription color = {.format = swap.imageFormat,
                                     .samples = 1,
                                     .loadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
                                     .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                     .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
                                     .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
                                     .finalLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR};
    VkAttachmentReference ref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub = {.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                                .colorAttachmentCount = 1,
                                .pColorAttachments = &ref};
    VkRenderPassCreateInfo rpc = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
                                  .attachmentCount = 1,
                                  .pAttachments = &color,
                                  .subpassCount = 1,
                                  .pSubpasses = &sub};
    CHECK(vkCreateRenderPass(d, &rpc, NULL, &v->pass));
    VkImage images[MAX_SWAP];
    n = MAX_SWAP;
    CHECK(vkGetSwapchainImagesKHR(d, v->swap, &n, images));
    VkSemaphoreCreateInfo sem = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    CHECK(vkCreateSemaphore(d, &sem, NULL, &v->acquired));
    for (uint32_t i = 0; i < n; i++) {
        CHECK(vkCreateSemaphore(d, &sem, NULL, v->done + i));
        VkImageViewCreateInfo vc = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                    .image = images[i],
                                    .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                    .format = swap.imageFormat,
                                    .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
        CHECK(vkCreateImageView(d, &vc, NULL, v->views + i));
        VkFramebufferCreateInfo fc = {.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                      .renderPass = v->pass,
                                      .attachmentCount = 1,
                                      .pAttachments = v->views + i,
                                      .width = v->size.width,
                                      .height = v->size.height,
                                      .layers = 1};
        CHECK(vkCreateFramebuffer(d, &fc, NULL, v->framebuffer + i));
    }
    VkCommandPoolCreateInfo pc = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                  .queueFamilyIndex = v->family};
    CHECK(vkCreateCommandPool(d, &pc, NULL, &v->pool));
    VkCommandBufferAllocateInfo ac = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                      .commandPool = v->pool,
                                      .commandBufferCount = 1};
    CHECK(vkAllocateCommandBuffers(d, &ac, &v->cmd));
    VkFenceCreateInfo fence = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    CHECK(vkCreateFence(d, &fence, NULL, &v->fence));
    LOG("Vulkan %s swap=%ux%u images=%u", props.deviceName, v->size.width, v->size.height, n);
    return v;
fail:
    video_close(v);
    return NULL;
}

static int setup(Video *v, VkAndroidHardwareBufferFormatPropertiesANDROID *fmt) {
    VkDevice d = v->device;
    v->format = fmt->externalFormat;
    LOG("AHB format=%d external=%llu model=%d range=%d chroma=%d,%d flags=%x", fmt->format,
        (unsigned long long)v->format, fmt->suggestedYcbcrModel, fmt->suggestedYcbcrRange,
        fmt->suggestedXChromaOffset, fmt->suggestedYChromaOffset, fmt->formatFeatures);
    VkExternalFormatANDROID ef = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_FORMAT_ANDROID,
                                  .externalFormat = v->format};
    VkFilter filter =
        (fmt->formatFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER_BIT)
            ? VK_FILTER_LINEAR
            : VK_FILTER_NEAREST;
    VkSamplerYcbcrConversionCreateInfo yc = {
        .sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_CREATE_INFO,
        .pNext = &ef,
        .format = VK_FORMAT_UNDEFINED,
        .ycbcrModel = fmt->suggestedYcbcrModel,
        .ycbcrRange = fmt->suggestedYcbcrRange,
        .components = fmt->samplerYcbcrConversionComponents,
        .xChromaOffset = fmt->suggestedXChromaOffset,
        .yChromaOffset = fmt->suggestedYChromaOffset,
        .chromaFilter = filter};
    CHECK(vkCreateSamplerYcbcrConversion(d, &yc, NULL, &v->conversion));
    VkSamplerYcbcrConversionInfo conv = {.sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_INFO,
                                         .conversion = v->conversion};
    VkSamplerCreateInfo sc = {.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
                              .pNext = &conv,
                              .magFilter = filter,
                              .minFilter = filter,
                              .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                              .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                              .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE};
    CHECK(vkCreateSampler(d, &sc, NULL, &v->sampler));
    VkDescriptorSetLayoutBinding binding = {0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1,
                                            VK_SHADER_STAGE_FRAGMENT_BIT, &v->sampler};
    VkDescriptorSetLayoutCreateInfo lc = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                                          .bindingCount = 1,
                                          .pBindings = &binding};
    CHECK(vkCreateDescriptorSetLayout(d, &lc, NULL, &v->layout));
    VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 4};
    VkDescriptorPoolCreateInfo pool = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                       .maxSets = 1,
                                       .poolSizeCount = 1,
                                       .pPoolSizes = &ps};
    CHECK(vkCreateDescriptorPool(d, &pool, NULL, &v->descriptors));
    VkDescriptorSetAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                         .descriptorPool = v->descriptors,
                                         .descriptorSetCount = 1,
                                         .pSetLayouts = &v->layout};
    CHECK(vkAllocateDescriptorSets(d, &alloc, &v->set));
    VkPushConstantRange range = {VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 24};
    VkPipelineLayoutCreateInfo plc = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 1,
                                      .pSetLayouts = &v->layout,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &range};
    CHECK(vkCreatePipelineLayout(d, &plc, NULL, &v->pl));
    VkPipelineShaderStageCreateInfo stages[2] = {0};
    for (int i = 0; i < 2; i++) {
        VkShaderModuleCreateInfo mc = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                                       .codeSize = i ? sizeof(frag) : sizeof(vert),
                                       .pCode = i ? frag : vert};
        CHECK(vkCreateShaderModule(d, &mc, NULL, v->shaders + i));
        stages[i].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[i].stage = i ? VK_SHADER_STAGE_FRAGMENT_BIT : VK_SHADER_STAGE_VERTEX_BIT;
        stages[i].module = v->shaders[i];
        stages[i].pName = "main";
    }
    VkPipelineVertexInputStateCreateInfo vi = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport = {0, 0, v->size.width, v->size.height, 0, 1};
    VkRect2D rect = {{0, 0}, v->size};
    VkPipelineViewportStateCreateInfo vp = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1,
        .pViewports = &viewport,
        .scissorCount = 1,
        .pScissors = &rect};
    VkPipelineRasterizationStateCreateInfo rs = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1};
    VkPipelineMultisampleStateCreateInfo ms = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1};
    VkPipelineColorBlendAttachmentState a = {.colorWriteMask = 15};
    VkPipelineColorBlendStateCreateInfo blend = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &a};
    VkGraphicsPipelineCreateInfo pc = {.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
                                       .stageCount = 2,
                                       .pStages = stages,
                                       .pVertexInputState = &vi,
                                       .pInputAssemblyState = &ia,
                                       .pViewportState = &vp,
                                       .pRasterizationState = &rs,
                                       .pMultisampleState = &ms,
                                       .pColorBlendState = &blend,
                                       .layout = v->pl,
                                       .renderPass = v->pass};
    CHECK(vkCreateGraphicsPipelines(d, VK_NULL_HANDLE, 1, &pc, NULL, &v->pipeline));
    return 1;
fail:
    return 0;
}

// Import once per unique gralloc allocation. The imported memory retains its own reference.
// Only the currently acquired Image may be sampled, even when other imports remain cached.
static Slot *lookup(Video *v, AHardwareBuffer *buffer) {
    uint64_t id;
    REQUIRE(!AHardwareBuffer_getId(buffer, &id));
    for (unsigned i = 0; i < MAX_IMAGES; i++)
        if (v->slots[i].image && v->slots[i].id == id) return v->slots + i;
    VkDevice d = v->device;
    Slot *slot = v->slots + (v->next++ % MAX_IMAGES);
    clear_slot(d, slot);
    slot->id = id;
    VkAndroidHardwareBufferFormatPropertiesANDROID fmt = {
        .sType = VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_FORMAT_PROPERTIES_ANDROID};
    VkAndroidHardwareBufferPropertiesANDROID props = {
        .sType = VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_PROPERTIES_ANDROID, .pNext = &fmt};
    CHECK(v->properties(d, buffer, &props));
    REQUIRE(fmt.externalFormat && props.memoryTypeBits);
    if (!v->pipeline) REQUIRE(setup(v, &fmt));
    REQUIRE(fmt.externalFormat == v->format);
    AHardwareBuffer_Desc desc;
    AHardwareBuffer_describe(buffer, &desc);
    if (v->next == 1)
        LOG("import width=%u height=%u layers=%u format=%x usage=%llx", desc.width, desc.height,
            desc.layers, desc.format, (unsigned long long)desc.usage);
    VkExternalFormatANDROID ext = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_FORMAT_ANDROID,
                                   .externalFormat = fmt.externalFormat};
    VkExternalMemoryImageCreateInfo em = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
        .pNext = &ext,
        .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_ANDROID_HARDWARE_BUFFER_BIT_ANDROID};
    VkImageCreateInfo ic = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                            .pNext = &em,
                            .imageType = VK_IMAGE_TYPE_2D,
                            .extent = {desc.width, desc.height, 1},
                            .mipLevels = 1,
                            .arrayLayers = 1,
                            .samples = 1,
                            .usage = VK_IMAGE_USAGE_SAMPLED_BIT};
    CHECK(vkCreateImage(d, &ic, NULL, &slot->image));
    VkMemoryDedicatedAllocateInfo dedicated = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .image = slot->image};
    VkImportAndroidHardwareBufferInfoANDROID import = {
        .sType = VK_STRUCTURE_TYPE_IMPORT_ANDROID_HARDWARE_BUFFER_INFO_ANDROID,
        .pNext = &dedicated,
        .buffer = buffer};
    VkMemoryAllocateInfo ma = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                               .pNext = &import,
                               .allocationSize = props.allocationSize,
                               .memoryTypeIndex = __builtin_ctz(props.memoryTypeBits)};
    CHECK(vkAllocateMemory(d, &ma, NULL, &slot->memory));
    CHECK(vkBindImageMemory(d, slot->image, slot->memory, 0));
    VkSamplerYcbcrConversionInfo conv = {.sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_INFO,
                                         .conversion = v->conversion};
    VkImageViewCreateInfo vc = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                .pNext = &conv,
                                .image = slot->image,
                                .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    CHECK(vkCreateImageView(d, &vc, NULL, &slot->view));
    return slot;
fail:
    return NULL;
}

// SyncFence is awaited before entry. Return the Image to Java only after the release
// barrier has completed. Present semaphores are reused per swapchain image.
int video_draw(JNIEnv *env, Video *v, jobject hardware, const float *params) {
    VkDevice d = v->device;
    AHardwareBuffer *buffer = AHardwareBuffer_fromHardwareBuffer(env, hardware);
    REQUIRE(buffer);
    Slot *slot = lookup(v, buffer);
    REQUIRE(slot);
    uint32_t i;
    VkResult acquire = vkAcquireNextImageKHR(d, v->swap, 100000000, v->acquired, VK_NULL_HANDLE, &i);
    REQUIRE(acquire == VK_SUCCESS || acquire == VK_SUBOPTIMAL_KHR);
    CHECK(vkResetCommandPool(d, v->pool, 0));
    VkDescriptorImageInfo image = {v->sampler, slot->view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                  .dstSet = v->set,
                                  .descriptorCount = 1,
                                  .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                                  .pImageInfo = &image};
    vkUpdateDescriptorSets(d, 1, &write, 0, NULL);
    VkCommandBuffer cmd = v->cmd;
    VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                                      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
    CHECK(vkBeginCommandBuffer(cmd, &begin));
    VkImageMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                    .dstAccessMask = VK_ACCESS_SHADER_READ_BIT,
                                    .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                    .newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                                    .srcQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT,
                                    .dstQueueFamilyIndex = v->family,
                                    .image = slot->image,
                                    .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                         0, 0, NULL, 0, NULL, 1, &barrier);
    if (v->queries) {
        vkCmdResetQueryPool(cmd, v->queries, 0, 2);
        vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, v->queries, 0);
    }
    VkRenderPassBeginInfo render = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                    .renderPass = v->pass,
                                    .framebuffer = v->framebuffer[i],
                                    .renderArea = {{0, 0}, v->size}};
    vkCmdBeginRenderPass(cmd, &render, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pipeline);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pl, 0, 1, &v->set, 0, NULL);
    vkCmdPushConstants(cmd, v->pl, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 24,
                       params);
    vkCmdDraw(cmd, 3, 1, 0, 0);
    vkCmdEndRenderPass(cmd);
    if (v->queries) vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, v->queries, 1);
    barrier.srcAccessMask = VK_ACCESS_SHADER_READ_BIT;
    barrier.dstAccessMask = 0;
    barrier.oldLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    barrier.srcQueueFamilyIndex = v->family;
    barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT;
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                         VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, NULL, 0, NULL, 1, &barrier);
    CHECK(vkEndCommandBuffer(cmd));
    VkPipelineStageFlags stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                           .waitSemaphoreCount = 1,
                           .pWaitSemaphores = &v->acquired,
                           .pWaitDstStageMask = &stage,
                           .commandBufferCount = 1,
                           .pCommandBuffers = &cmd,
                           .signalSemaphoreCount = 1,
                           .pSignalSemaphores = v->done + i};
    CHECK(vkQueueSubmit(v->queue, 1, &submit, v->fence));
    VkPresentInfoKHR present = {.sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                                .waitSemaphoreCount = 1,
                                .pWaitSemaphores = v->done + i,
                                .swapchainCount = 1,
                                .pSwapchains = &v->swap,
                                .pImageIndices = &i};
    VkResult result = vkQueuePresentKHR(v->queue, &present);
    CHECK(vkWaitForFences(d, 1, &v->fence, 1, UINT64_MAX));
    CHECK(vkResetFences(d, 1, &v->fence));
    REQUIRE(result == VK_SUCCESS || result == VK_SUBOPTIMAL_KHR);
    if (v->queries) {
        uint64_t ticks[2];
        if (vkGetQueryPoolResults(d, v->queries, 0, 2, sizeof(ticks), ticks, 8,
                                  VK_QUERY_RESULT_64_BIT) == VK_SUCCESS) {
            v->sum += (ticks[1] - ticks[0]) * v->period;
            if (++v->frames == 120) {
                LOG("gpu_pass_us=%.1f imports=%u", v->sum / 120000., v->next);
                v->sum = 0;
                v->frames = 0;
            }
        }
    }
    return 1;
fail:
    vkDeviceWaitIdle(d);
    return 0;
}
