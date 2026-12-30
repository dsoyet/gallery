#define VK_USE_PLATFORM_ANDROID_KHR
#include <android/hardware_buffer.h>
#include <android/log.h>
#include <media/NdkImageReader.h>
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaExtractor.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "GalleryXR", __VA_ARGS__)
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
#define MAX_IMAGES 1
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
    float transform[16], crop[4], margin[2], aspect;
    int32_t eye;
} Params;
_Static_assert(sizeof(Params) == 96, "xr.vert and xr.frag push constants");

typedef struct {
    VkDevice device;
    uint32_t family;
    VkExtent2D size;
    VkRenderPass pass;
    VkFramebuffer framebuffer[2];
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

    AMediaExtractor *extractor;
    AMediaCodec *codec;
    AImageReader *reader;
    AImage *current;
    bool started, eos, waiting, drained, paused;
    ssize_t output;
    AMediaCodecBufferInfo pending;
    int64_t pts;
    unsigned frames;
    Params params;
} Video;

static void clear_slot(VkDevice d, Slot *slot) {
    vkDestroyImageView(d, slot->view, NULL);
    vkDestroyImage(d, slot->image, NULL);
    vkFreeMemory(d, slot->memory, NULL);
    memset(slot, 0, sizeof(*slot));
}

#define VIDEO_PUSH_BYTES sizeof(Params)
#include "ycbcr.h"

// The Rust owner waits for the last wgpu submission before replacing any
// imported image, descriptor, or framebuffer. No Vulkan objects own the device.
static void release_image(Video *v) {
    clear_slot(v->device, v->slots);
    if (v->current) AImage_delete(v->current);
    v->current = NULL;
}

void xr_video_close(Video *v) {
    VkDevice d = v->device;
    for (int i = 0; i < 2; i++) {
        vkDestroyFramebuffer(d, v->framebuffer[i], NULL);
        vkDestroyShaderModule(d, v->shaders[i], NULL);
    }
    vkDestroyPipeline(d, v->pipeline, NULL);
    vkDestroyPipelineLayout(d, v->pl, NULL);
    vkDestroyRenderPass(d, v->pass, NULL);
    vkDestroyDescriptorPool(d, v->descriptors, NULL);
    vkDestroyDescriptorSetLayout(d, v->layout, NULL);
    release_image(v);
    vkDestroySampler(d, v->sampler, NULL);
    vkDestroySamplerYcbcrConversion(d, v->conversion, NULL);
    if (v->started) AMediaCodec_stop(v->codec);
    if (v->codec) AMediaCodec_delete(v->codec);
    if (v->reader) AImageReader_delete(v->reader);
    if (v->extractor) AMediaExtractor_delete(v->extractor);
    LOG("close imported=%u rendered=%u", v->next, v->frames);
    free(v);
}

#define MEDIA(call) do { media_status_t m = (call); if (m != AMEDIA_OK) {     LOG("%s failed: %d", #call, m); goto fail; } } while (0)

Video *xr_video_open(VkDevice device, uint32_t family, uint32_t w, uint32_t h,
                     int fd, int64_t bytes, int64_t *duration) {
    Video *v = calloc(1, sizeof(Video));
    if (!v) return NULL;
    v->device = device;
    v->family = family;
    v->size = (VkExtent2D){w, h};
    v->output = -1;
    AMediaFormat *format = NULL;
    v->properties = (PFN_vkGetAndroidHardwareBufferPropertiesANDROID)vkGetDeviceProcAddr(
        device, "vkGetAndroidHardwareBufferPropertiesANDROID");
    REQUIRE(v->properties);
    VkAttachmentDescription color = {.format = VK_FORMAT_R8G8B8A8_SRGB,
                                     .samples = VK_SAMPLE_COUNT_1_BIT,
                                     .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
                                     .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                     .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
                                     .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
                                     .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                     .finalLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkAttachmentReference ref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub = {.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                                .colorAttachmentCount = 1,
                                .pColorAttachments = &ref};
    VkRenderPassCreateInfo pass = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
                                   .attachmentCount = 1, .pAttachments = &color,
                                   .subpassCount = 1, .pSubpasses = &sub};
    CHECK(vkCreateRenderPass(device, &pass, NULL, &v->pass));
    v->extractor = AMediaExtractor_new();
    REQUIRE(v->extractor);
    MEDIA(AMediaExtractor_setDataSourceFd(v->extractor, fd, 0, bytes));
    const char *mime = NULL;
    for (size_t i = 0; i < AMediaExtractor_getTrackCount(v->extractor); i++) {
        format = AMediaExtractor_getTrackFormat(v->extractor, i);
        REQUIRE(format);
        if (AMediaFormat_getString(format, AMEDIAFORMAT_KEY_MIME, &mime) &&
            !strncmp(mime, "video/", 6)) {
            MEDIA(AMediaExtractor_selectTrack(v->extractor, i));
            break;
        }
        AMediaFormat_delete(format);
        format = NULL;
    }
    REQUIRE(format);
    int width, height;
    REQUIRE(AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_WIDTH, &width) && width > 0);
    REQUIRE(AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_HEIGHT, &height) && height > 0);
    AMediaFormat_getInt64(format, AMEDIAFORMAT_KEY_DURATION, duration);
    v->codec = AMediaCodec_createDecoderByType(mime);
    REQUIRE(v->codec);
    char *name = NULL;
    MEDIA(AMediaCodec_getName(v->codec, &name));
    // Quest 3 hardware codecs only. Never accept Android software components.
    bool hardware = !strncmp(name, "c2.qti.", 7) || !strncmp(name, "OMX.qcom.", 9);
    LOG("MediaCodec=%s hardware=%d %s %dx%d duration_us=%lld", name, hardware, mime, width,
        height, (long long)*duration);
    AMediaCodec_releaseName(v->codec, name);
    REQUIRE(hardware);
    MEDIA(AImageReader_newWithUsage(width, height, AIMAGE_FORMAT_PRIVATE,
                                    AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, 3, &v->reader));
    ANativeWindow *window = NULL;
    MEDIA(AImageReader_getWindow(v->reader, &window));
    MEDIA(AMediaCodec_configure(v->codec, format, window, NULL, 0));
    MEDIA(AMediaCodec_start(v->codec));
    v->started = true;
    AMediaFormat_delete(format);
    return v;
fail:
    if (format) AMediaFormat_delete(format);
    xr_video_close(v);
    return NULL;
}

// Synchronous AImage acquisition waits on the producer fence. The previously
// imported image remains valid while waiting, including on a paused seek.
static int acquire(Video *v, int64_t *pts) {
    AImage *image = NULL;
    media_status_t status = AImageReader_acquireNextImage(v->reader, &image);
    if (status == AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE) return 0;
    MEDIA(status);
    v->waiting = false;
    release_image(v);
    v->current = image;
    AHardwareBuffer *buffer;
    MEDIA(AImage_getHardwareBuffer(image, &buffer));
    // One active import at a time. Never retain the buffer beyond its AImage.
    Slot *slot = lookup(v, buffer, v->next + 1);
    REQUIRE(slot);
    AHardwareBuffer_Desc desc;
    AHardwareBuffer_describe(buffer, &desc);
    AImageCropRect rect;
    MEDIA(AImage_getCropRect(image, &rect));
    float width = rect.right - rect.left, height = rect.bottom - rect.top;
    REQUIRE(width > 0 && height > 0 && rect.left >= 0 && rect.top >= 0 &&
            (unsigned)rect.right <= desc.width && (unsigned)rect.bottom <= desc.height);
    v->params.crop[0] = (float)rect.left / desc.width;
    v->params.crop[1] = (float)rect.top / desc.height;
    v->params.crop[2] = width / desc.width;
    v->params.crop[3] = height / desc.height;
    v->params.margin[0] = 1.f / width;
    v->params.margin[1] = 1.f / height;
    v->params.aspect = width / height;
    VkDescriptorImageInfo view = {v->sampler, slot->view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                  .dstSet = v->set,
                                  .descriptorCount = 1,
                                  .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                                  .pImageInfo = &view};
    vkUpdateDescriptorSets(v->device, 1, &write, 0, NULL);
    *pts = v->pts = v->pending.presentationTimeUs;
    if (v->next == 1 || v->next % 30 == 0)
        LOG("AImage=%u pts_us=%lld fence=acquireNextImage crop=%d,%d %.0fx%.0f", v->next,
            (long long)v->pts, rect.left, rect.top, width, height);
    return 1;
fail:
    return -1;
}

// The XR thread supplies the media clock. Keep at most one outstanding
// release to the ImageReader so a seek can never consume an old generation.
int xr_video_step(Video *v, int64_t clock, int64_t *pending_seek, int paused, int64_t *pts) {
    int64_t seek = *pending_seek;
    if (v->waiting) {
        int status = acquire(v, pts);
        if (seek < 0 || status <= 0) return status;
    }
    if (seek >= 0) {
        if (v->next || v->eos || v->output >= 0) MEDIA(AMediaCodec_flush(v->codec));
        MEDIA(AMediaExtractor_seekTo(v->extractor, seek, AMEDIAEXTRACTOR_SEEK_CLOSEST_SYNC));
        LOG("seek request_us=%lld sync_us=%lld", (long long)seek,
            (long long)AMediaExtractor_getSampleTime(v->extractor));
        *pending_seek = -1;
        v->output = -1;
        v->eos = v->drained = false;
    }
    if (v->paused != (bool)paused) {
        LOG("paused=%d position_us=%lld", paused, (long long)v->pts);
        v->paused = paused;
    }
    if (paused) return 0;
    if (v->drained) return 2;
    // Bounded non-blocking input for reference frames and codec startup.
    for (int n = 0; n < 4 && !v->eos; n++) {
        ssize_t index = AMediaCodec_dequeueInputBuffer(v->codec, 0);
        if (index == AMEDIACODEC_INFO_TRY_AGAIN_LATER) break;
        REQUIRE(index >= 0);
        size_t capacity;
        uint8_t *data = AMediaCodec_getInputBuffer(v->codec, index, &capacity);
        REQUIRE(data);
        int64_t time = AMediaExtractor_getSampleTime(v->extractor);
        v->eos = time < 0;
        ssize_t size = v->eos ? 0 : AMediaExtractor_readSampleData(v->extractor, data, capacity);
        REQUIRE(size >= 0 && (size_t)size <= capacity);
        MEDIA(AMediaCodec_queueInputBuffer(v->codec, index, 0, size, v->eos ? 0 : time,
                                           v->eos ? AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM : 0));
        if (!v->eos) AMediaExtractor_advance(v->extractor);
    }
    if (v->output < 0) {
        v->output = AMediaCodec_dequeueOutputBuffer(v->codec, &v->pending, 0);
        if (v->output == AMEDIACODEC_INFO_TRY_AGAIN_LATER ||
            v->output == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED ||
            v->output == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED) return 0;
        REQUIRE(v->output >= 0);
    }
    if (clock >= 0 && v->pending.presentationTimeUs > clock) return 0;
    v->drained = v->pending.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM;
    v->waiting = v->pending.size > 0;
    MEDIA(AMediaCodec_releaseOutputBuffer(v->codec, v->output, v->waiting));
    v->output = -1;
    return v->waiting ? acquire(v, pts) : 0;
fail:
    return -1;
}

int xr_video_targets(Video *v, const VkImageView *targets) {
    for (int i = 0; i < 2; i++) {
        vkDestroyFramebuffer(v->device, v->framebuffer[i], NULL);
        v->framebuffer[i] = VK_NULL_HANDLE;
        VkFramebufferCreateInfo fb = {.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                       .renderPass = v->pass,
                                       .attachmentCount = 1, .pAttachments = targets + i,
                                       .width = v->size.width, .height = v->size.height, .layers = 1};
        CHECK(vkCreateFramebuffer(v->device, &fb, NULL, &v->framebuffer[i]));
    }
    return 1;
fail:
    return 0;
}

void xr_video_draw(Video *v, VkCommandBuffer cmd, const float *matrices, int stereo,
                   int64_t predicted_ns) {
    // Acquire the populated gralloc image in GENERAL. UNDEFINED would
    // permit discarding decoder contents, including on a repeated frame.
    VkImageMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                    .dstAccessMask = VK_ACCESS_SHADER_READ_BIT,
                                    .oldLayout = VK_IMAGE_LAYOUT_GENERAL,
                                    .newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                                    .srcQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT,
                                    .dstQueueFamilyIndex = v->family,
                                    .image = v->slots[0].image,
                                    .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                         0, 0, NULL, 0, NULL, 1, &barrier);
    for (int i = 0; i < 2; i++) {
        v->params.eye = stereo < 0 ? -1 : (i ^ stereo);
        memcpy(v->params.transform, matrices + 16 * i, sizeof(v->params.transform));
        VkClearValue black = {.color = {.float32 = {0, 0, 0, 1}}};
        VkRenderPassBeginInfo render = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                        .renderPass = v->pass, .framebuffer = v->framebuffer[i],
                                        .renderArea = {{0, 0}, v->size},
                                        .clearValueCount = 1, .pClearValues = &black};
        vkCmdBeginRenderPass(cmd, &render, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pipeline);
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pl, 0, 1, &v->set, 0, NULL);
        vkCmdPushConstants(cmd, v->pl, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT,
                           0, sizeof(Params), &v->params);
        vkCmdDraw(cmd, 3, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
    }
    barrier.srcAccessMask = VK_ACCESS_SHADER_READ_BIT;
    barrier.dstAccessMask = 0;
    barrier.oldLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    barrier.srcQueueFamilyIndex = v->family;
    barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT;
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                         VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, NULL, 0, NULL, 1, &barrier);
    v->frames++;
    if (v->frames == 1 || v->frames % 60 == 0)
        LOG("wgpu Vulkan AHB -> XR x2 frame=%u PTS=%lld predicted_ns=%lld eye_order=%d,%d",
            v->frames, (long long)v->pts, (long long)predicted_ns, stereo, stereo < 0 ? -1 : 1 - stereo);
}
