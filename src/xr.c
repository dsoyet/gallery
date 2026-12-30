#define VK_USE_PLATFORM_ANDROID_KHR
#include <android/hardware_buffer.h>
#include <android/log.h>
#include <math.h>
#include <pthread.h>
#include <media/NdkImageReader.h>
#include <media/NdkMediaCodec.h>
#include "xr_input.h"
#include <stdlib.h>
#include <stdatomic.h>
#include <string.h>
#include <sys/system_properties.h>
#include <time.h>
#include <vulkan/vulkan.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "GalleryXR", __VA_ARGS__)
#if XR_STARTUP_TEST
#define STARTUP(stage) LOG("M27 %s" stage, v->thumbnail ? "thumb " : "")
#define THUMB_STAGE(name) do { if (v->thumbnail) v->stage = name; } while (0)
void xr_thumbnail_trace(unsigned stage, uint64_t value) {
    LOG("M27 thumb %s=%llu", stage == 0 ? "lock_us" : stage == 1 ? "submit_us" : "gpu_us",
        (unsigned long long)value);
}
#else
#define STARTUP(stage) ((void)0)
#define THUMB_STAGE(name) ((void)0)
#endif
// Mirrors DecoderError and DecoderErrorKind in android.rs. Keep unknown
// codec failures distinct from explicit unsupported-format reports.
enum {
    DEC_INIT, DEC_UNSUPPORTED, DEC_RESOURCES, DEC_BUSY, DEC_AHB, DEC_VULKAN, DEC_READ,
    DEC_THUMB_TIMEOUT, DEC_CANCELLED, DEC_SEEK, DEC_END, DEC_DECODE
};
typedef struct {
    int32_t kind, width, height, status;
    bool configure;
} DecoderError;

#define CHECK(call)                                                            \
    do {                                                                       \
        VkResult r = (call);                                                   \
        if (r != VK_SUCCESS) {                                                 \
            v->render_error.kind = (r == VK_ERROR_OUT_OF_HOST_MEMORY ||        \
                                    r == VK_ERROR_OUT_OF_DEVICE_MEMORY)        \
                                       ? DEC_RESOURCES : DEC_VULKAN;           \
            v->render_error.status = r;                                        \
            LOG("%s: %d", #call, r);                                           \
            goto fail;                                                         \
        }                                                                      \
    } while (0)
#define REQUIRE(cond)                      \
    do {                                   \
        if (!(cond)) {                     \
            LOG("Failed check: %s", #cond); \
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
    int32_t eye, transfer, primaries;
    float peak, radians;
    int32_t rotation, unorm;
    float screen_aspect;
} Params;
_Static_assert(sizeof(Params) == 124, "xr_params.glsl push constants");

typedef struct {
    int32_t standard, primaries, range, transfer;
    uint16_t hdr10[12]; // CTA-861.3 Type 1, R/G/B/W xy, maximum, minimum, MaxCLL, MaxFALL
} Color;

typedef struct {
    AImage *image;
    int64_t pts;
    Color color;
} Picture;

typedef struct Audio Audio;
void xr_audio_close(Audio *);
void xr_audio_hold(Audio *);
void xr_audio_reset(Audio *);
bool xr_audio_prime(Audio *, int64_t);

typedef struct {
    pthread_t thread;
    pthread_mutex_t lock;
    pthread_cond_t changed;
    bool started, stop, scrubbing, preview;
    Audio *audio;
    int64_t target, deadline_ns, max_deadline_ns;
    unsigned generation, produced;
    Picture ready;
    bool done, failed;
} Seek;

typedef struct {
    VkDevice device;
    uint32_t family;
    VkExtent2D size;
    VkFormat surface;
    float pixel_aspect;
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
    VkSamplerYcbcrModelConversion model;
    VkSamplerYcbcrRange range;
    VkChromaLocation chroma_x, chroma_y;
    AImage *current;
    uint64_t imported_bytes;
    Color latched;
    Seek seek;
    // The seek worker owns decoder errors until it publishes failure under
    // its mutex. Import failures are independent and belong to the renderer.
    DecoderError render_error, decoder_error;

    // These fields belong exclusively to the decoder. During a seek the
    // worker owns them until it hands back the primed A/V timeline.
    Color track, color;

    Input input;
    AMediaCodec *codec;
    AImageReader *reader;
    bool thumbnail, trace, started, queued, eos, waiting, drained, paused, format_changed;
    ssize_t output;
    int64_t waiting_pts, output_pts, seek_floor, segment, segment_end, previous_sync;
    unsigned segment_frames;
    unsigned frames, decoded, dropped, preroll;
#if XR_STARTUP_TEST
    unsigned sample_slot, decoded_before;
    int64_t sample_begin, first_output, first_output_ns;
    const char *stage;
#endif
    int64_t seek_ns, key_ns;
    // Only XR touches the imported image, presentation state and diagnostics.
    int64_t pts, clock, input_ns, last_draw, last_predicted;
    bool first, report;
    Params params;
} Video;

static _Atomic uint64_t decoder_bytes;

uint64_t xr_decoder_bytes(void) {
    return atomic_load_explicit(&decoder_bytes, memory_order_relaxed);
}

DecoderError xr_video_error(Video *v) {
    return v->render_error.kind ? v->render_error : v->decoder_error;
}

static void media_error(DecoderError *error, int status) {
    error->status = status;
    if (status == AMEDIACODEC_ERROR_INSUFFICIENT_RESOURCE || status == AMEDIACODEC_ERROR_RECLAIMED)
        error->kind = DEC_RESOURCES;
    else if (status == AMEDIA_ERROR_WOULD_BLOCK)
        error->kind = DEC_BUSY;
    else if (status == AMEDIA_ERROR_UNSUPPORTED && error->kind == DEC_INIT)
        error->kind = DEC_UNSUPPORTED;
    else if (status == AMEDIA_ERROR_IO || status == AMEDIA_ERROR_MALFORMED)
        error->kind = DEC_READ;
}

static void clear_slot(VkDevice d, Slot *slot) {
    vkDestroyImageView(d, slot->view, NULL);
    vkDestroyImage(d, slot->image, NULL);
    vkFreeMemory(d, slot->memory, NULL);
    memset(slot, 0, sizeof(*slot));
}

// The Rust owner waits for the last wgpu submission before replacing any
// imported image, descriptor, or framebuffer. No Vulkan objects own the device.
static void release_image(Video *v) {
    clear_slot(v->device, v->slots);
    if (v->current) AImage_delete(v->current);
    v->current = NULL;
    if (v->imported_bytes) {
        atomic_fetch_sub_explicit(&decoder_bytes, v->imported_bytes, memory_order_relaxed);
        v->imported_bytes = 0;
    }
}

static void clear_pipeline(Video *v) {
    VkDevice d = v->device;
    for (int i = 0; i < 2; i++) {
        vkDestroyShaderModule(d, v->shaders[i], NULL);
        v->shaders[i] = VK_NULL_HANDLE;
    }
    vkDestroyPipeline(d, v->pipeline, NULL);
    vkDestroyPipelineLayout(d, v->pl, NULL);
    vkDestroyDescriptorPool(d, v->descriptors, NULL);
    vkDestroyDescriptorSetLayout(d, v->layout, NULL);
    vkDestroySampler(d, v->sampler, NULL);
    vkDestroySamplerYcbcrConversion(d, v->conversion, NULL);
    v->pipeline = VK_NULL_HANDLE;
    v->pl = VK_NULL_HANDLE;
    v->descriptors = VK_NULL_HANDLE;
    v->layout = VK_NULL_HANDLE;
    v->sampler = VK_NULL_HANDLE;
    v->conversion = VK_NULL_HANDLE;
}

// Known Android and Qualcomm gralloc formats. Private formats not identified
// by the HAL must remain unknown; codec profile alone cannot prove precision.
static unsigned buffer_bits(uint32_t format) {
    switch (format) {
    case AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420:
    case 0x7fa30c06: // VENUS NV12 UBWC
        return 8;
    case AHARDWAREBUFFER_FORMAT_YCbCr_P010:
    case 0x11f:      // QTI P010
    case 0x124:      // QTI P010 UBWC
    case 0x7fa30c09: // QTI TP10 UBWC
        return 10;
    default:
        return 0;
    }
}

static VkSamplerYcbcrModelConversion matrix_model(int32_t standard) {
    // AOSP ColorUtils::wrapColorAspectsIntoColorStandard packs noncanonical
    // primaries/matrix pairs starting at 64. ColorAspects defines seven of
    // each through PrimariesBT2020 and MatrixBT2020Constant. In particular,
    // default UHD primaries do not imply BT.2020 matrix coefficients.
    enum { EXTENDED = 64, PRIMARIES = 7, MATRICES = 7 };
    if (standard >= EXTENDED && standard < EXTENDED + PRIMARIES * MATRICES) {
        switch ((standard - EXTENDED) / PRIMARIES) {
        case 1: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_709;
        case 3: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_601;
        case 5: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_2020;
        }
    }
    switch (standard) {
    case 1:
    case 3: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_709;
    case 2:
    case 4: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_601;
    case 6: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_2020;
    default: return VK_SAMPLER_YCBCR_MODEL_CONVERSION_MAX_ENUM;
    }
}

// Android ColorAspects primaries. Extended ColorStandard stores the matrix
// and primaries separately, e.g. 77 is BT.709 coefficients with BT.2020 primaries.
static int32_t color_primaries(int32_t standard) {
    if (standard >= 64 && standard < 64 + 7 * 7) return (standard - 64) % 7;
    switch (standard) {
    case 1: return 1; // BT.709
    case 2:
    case 3: return 3; // BT.601 625
    case 4:
    case 5: return 4; // BT.601 525
    case 6:
    case 7: return 6; // BT.2020
    default: return 0;
    }
}

static void configure_buffer(Video *v, VkAndroidHardwareBufferFormatPropertiesANDROID *fmt,
                             const AHardwareBuffer_Desc *desc, VkDeviceSize bytes) {
    v->imported_bytes = bytes;
    atomic_fetch_add_explicit(&decoder_bytes, bytes, memory_order_relaxed);
    const Color *c = &v->latched;
    // MediaFormat color aspects describe the decoded pixels. Vulkan suggestions
    // supply defaults for omitted fields and the driver's actual chroma siting.
    if (buffer_bits(desc->format) ||
        fmt->suggestedYcbcrModel != VK_SAMPLER_YCBCR_MODEL_CONVERSION_RGB_IDENTITY) {
        VkSamplerYcbcrModelConversion model = matrix_model(c->standard);
        if (model != VK_SAMPLER_YCBCR_MODEL_CONVERSION_MAX_ENUM) fmt->suggestedYcbcrModel = model;
        if (c->range == 1) fmt->suggestedYcbcrRange = VK_SAMPLER_YCBCR_RANGE_ITU_FULL;
        if (c->range == 2) fmt->suggestedYcbcrRange = VK_SAMPLER_YCBCR_RANGE_ITU_NARROW;
    }
    // Latch the transfer alongside this AImage. A later format change may
    // arrive while an old image is still being presented (e.g. on a seek).
    v->params.transfer = c->transfer;
    v->params.primaries = c->primaries;
    if (!c->primaries && fmt->suggestedYcbcrModel == VK_SAMPLER_YCBCR_MODEL_CONVERSION_YCBCR_2020)
        v->params.primaries = 6;
    unsigned peak = c->hdr10[10]; // MaxCLL, then mastering peak, in cd/m²
    if (peak < 203 || peak > 10000) peak = c->hdr10[8];
    v->params.peak = c->transfer == 6 && peak >= 203 && peak <= 10000 ? (float)peak : 1000.f;
    if (!(fmt->formatFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT))
        fmt->formatFeatures &= ~VK_FORMAT_FEATURE_SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER_BIT;
    if (v->pipeline && (fmt->externalFormat != v->format ||
                        fmt->suggestedYcbcrModel != v->model || fmt->suggestedYcbcrRange != v->range ||
                        fmt->suggestedXChromaOffset != v->chroma_x ||
                        fmt->suggestedYChromaOffset != v->chroma_y))
        clear_pipeline(v);
    if (v->pipeline) return;
    v->model = fmt->suggestedYcbcrModel;
    v->range = fmt->suggestedYcbcrRange;
    v->chroma_x = fmt->suggestedXChromaOffset;
    v->chroma_y = fmt->suggestedYChromaOffset;
    LOG("%sbuffer format=0x%x bits=%u width=%u height=%u stride=%u bytes=%llu standard=%d range=%d",
        v->thumbnail ? "thumb " : "", desc->format, buffer_bits(desc->format), desc->width,
        desc->height, desc->stride, (unsigned long long)bytes, c->standard, c->range);
    LOG("%scolor primaries=%d transfer=%d peak=%.0f output=%s",
        v->thumbnail ? "thumb " : "", v->params.primaries, c->transfer, v->params.peak,
        c->transfer == 6 ? "PQ-to-SDR" : c->transfer == 7 ? "HLG-to-SDR" : "SDR");
}

#define VIDEO_PUSH_BYTES sizeof(Params)
#define VIDEO_CONFIGURE_BUFFER configure_buffer
#define VIDEO_SURFACE
#include "ycbcr.h"

void xr_surface_release(Video *v) {
    for (int i = 0; i < 2; i++) vkDestroyFramebuffer(v->device, v->framebuffer[i], NULL);
    memset(v->framebuffer, 0, sizeof(v->framebuffer));
}

void xr_video_detach(Video *v) {
    xr_surface_release(v);
    release_image(v);
}

void xr_video_close(Video *v, Audio *audio) {
    Seek *s = &v->seek;
    if (s->started) {
        pthread_mutex_lock(&s->lock);
        s->stop = true;
        pthread_cond_signal(&s->changed);
        pthread_mutex_unlock(&s->lock);
        pthread_join(s->thread, NULL);
        if (s->ready.image) AImage_delete(s->ready.image);
        pthread_cond_destroy(&s->changed);
        pthread_mutex_destroy(&s->lock);
    }
    xr_audio_close(audio);
    xr_video_detach(v);
    clear_pipeline(v);
    vkDestroyRenderPass(v->device, v->pass, NULL);
    if (v->started) AMediaCodec_stop(v->codec);
    if (v->codec) AMediaCodec_delete(v->codec);
    if (v->reader) AImageReader_delete(v->reader);
    input_close(&v->input);
    if (v->thumbnail)
        LOG("thumb close decoded=%u rendered=%u", v->decoded, v->frames);
    else
        LOG("close imported=%u rendered=%u decoded=%u dropped=%u preroll=%u",
            v->next, v->frames, v->decoded, v->dropped, v->preroll);
    free(v);
}

#define MEDIA_AT(error, call)               \
    do {                                    \
        media_status_t m = (call);          \
        if (m != AMEDIA_OK) {               \
            media_error(&(error), m);       \
            LOG("%s failed: %d", #call, m); \
            goto fail;                      \
        }                                   \
    } while (0)
#define MEDIA(call) MEDIA_AT(v->decoder_error, call)

static int64_t mono_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

int64_t xr_monotonic_ns(void) { return mono_ns(); }

static void trace_flag(void *cookie, const char *key, const char *value, uint32_t serial) {
    (void)key;
    (void)serial;
    *(bool *)cookie = value[0] == 'D' || value[0] == 'V';
}

static Color color_aspects(Color c, AMediaFormat *format) {
    int32_t value;
    // Rebuild from extractor/container defaults on each codec format change.
    // A decoder that already mapped HDR to SDR must override the track transfer.
    if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_COLOR_STANDARD, &value)) {
        if (matrix_model(value) != VK_SAMPLER_YCBCR_MODEL_CONVERSION_MAX_ENUM)
            c.standard = value;
        int32_t p = color_primaries(value);
        if (p == 1 || p == 3 || p == 4 || p == 6) c.primaries = p;
    }
    if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_COLOR_RANGE, &value) &&
        (value == 1 || value == 2))
        c.range = value;
    if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_COLOR_TRANSFER, &value) &&
        value >= 1 && value <= 8)
        c.transfer = value;
    void *data;
    size_t size;
    if (AMediaFormat_getBuffer(format, AMEDIAFORMAT_KEY_HDR_STATIC_INFO, &data, &size) &&
        data && size == 25 && *(const uint8_t *)data == 0) {
        const uint8_t *p = (const uint8_t *)data + 1;
        for (unsigned i = 0; i < 12; i++, p += 2) {
            uint16_t field = p[0] | (p[1] << 8);
            if (field) c.hdr10[i] = field;
        }
    }
    return c;
}

int xr_video_pass(Video *v, VkFormat surface) {
    if (v->pass) {
        if (v->surface != surface) v->render_error.kind = DEC_VULKAN;
        return v->surface == surface;
    }
    VkAttachmentDescription color = {.format = surface ? surface : VK_FORMAT_R8G8B8A8_SRGB,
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
    // The host transitions a cache texture to COLOR_ATTACHMENT_OPTIMAL with
    // a wgpu clear. Order the thumbnail pass after that write on the same queue.
    VkSubpassDependency after_clear = {
        .srcSubpass = VK_SUBPASS_EXTERNAL, .dstSubpass = 0,
        .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT};
    if (v->thumbnail) {
        color.initialLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
        color.loadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
        pass.dependencyCount = 1;
        pass.pDependencies = &after_clear;
    }
    VkSubpassDependency dependencies[] = {after_clear, {
        .srcSubpass = 0, .dstSubpass = VK_SUBPASS_EXTERNAL,
        .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
        .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT}};
    if (surface) {
        // wgpu transitions every Surface image to PRESENT at the end of
        // each tracked command buffer. Restore that layout for the host.
        color.initialLayout = color.finalLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
        pass.dependencyCount = 2;
        pass.pDependencies = dependencies;
        v->params.unorm = surface == VK_FORMAT_R8G8B8A8_UNORM || surface == VK_FORMAT_B8G8R8A8_UNORM;
        LOG("Vulkan Surface format=%d direct sampling", surface);
    }
    CHECK(vkCreateRenderPass(v->device, &pass, NULL, &v->pass));
    v->surface = surface;
    return 1;
fail:
    return 0;
}

static Video *video_open(VkDevice device, uint32_t family, uint32_t w, uint32_t h,
                         int fd, int64_t bytes, AMediaDataSource *source, int64_t *duration,
                         DecoderError *rejected, bool thumbnail) {
    rejected->kind = DEC_RESOURCES;
    Video *v = calloc(1, sizeof(Video));
    if (!v) return NULL;
    v->device = device;
    v->family = family;
    v->size = (VkExtent2D){w, h};
    v->thumbnail = thumbnail;
    v->segment = -1;
    v->output = -1;
    if (!thumbnail) {
        LOG("open mono_ns=%lld", (long long)mono_ns());
        const prop_info *prop = __system_property_find("log.tag.GalleryXR");
        if (prop) __system_property_read_callback(prop, trace_flag, &v->trace);
    }
    AMediaFormat *format = NULL;
    v->decoder_error.kind = DEC_VULKAN;
    if (thumbnail) REQUIRE(xr_video_pass(v, VK_FORMAT_UNDEFINED));
    v->properties = (PFN_vkGetAndroidHardwareBufferPropertiesANDROID)vkGetDeviceProcAddr(
        device, "vkGetAndroidHardwareBufferPropertiesANDROID");
    REQUIRE(v->properties);
    v->decoder_error.kind = DEC_READ;
    STARTUP("extractor");
    REQUIRE(input_open(&v->input, fd, bytes, source));
    const char *mime = NULL;
    for (size_t i = 0; i < AMediaExtractor_getTrackCount(v->input.extractor); i++) {
        format = AMediaExtractor_getTrackFormat(v->input.extractor, i);
        REQUIRE(format);
        if (AMediaFormat_getString(format, AMEDIAFORMAT_KEY_MIME, &mime) &&
            !strncmp(mime, "video/", 6)) {
            MEDIA(AMediaExtractor_selectTrack(v->input.extractor, i));
            break;
        }
        AMediaFormat_delete(format);
        format = NULL;
    }
    REQUIRE(format);
    if (source && !thumbnail) REQUIRE(input_buffer(&v->input, false));
    int width, height;
    REQUIRE(AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_WIDTH, &width) && width > 0);
    REQUIRE(AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_HEIGHT, &height) && height > 0);
    v->render_error = v->decoder_error = (DecoderError){DEC_INIT, width, height};
    int32_t sar_width, sar_height;
    v->pixel_aspect = 1.f;
    if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_SAR_WIDTH, &sar_width) && sar_width > 0 &&
        AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_SAR_HEIGHT, &sar_height) && sar_height > 0)
        v->pixel_aspect = (float)sar_width / sar_height;
    int32_t rotation;
    if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_ROTATION, &rotation)) {
        // ImageReader samples coded coordinates. Apply display rotation
        // exactly once in the shader instead of relying on a window transform.
        v->params.rotation = (rotation % 360 + 360) % 360;
        AMediaFormat_setInt32(format, AMEDIAFORMAT_KEY_ROTATION, 0);
    }
    AMediaFormat_getInt64(format, AMEDIAFORMAT_KEY_DURATION, duration);
    v->color = v->track = color_aspects((Color){0}, format);
    if (!thumbnail)
        LOG("track standard=%d primaries=%d range=%d transfer=%d", v->track.standard,
            v->track.primaries, v->track.range, v->track.transfer);
    int32_t profile = -1, level = -1, rate = 0;
    float fps = 0;
    AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_PROFILE, &profile);
    AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_LEVEL, &level);
    if (!AMediaFormat_getFloat(format, AMEDIAFORMAT_KEY_FRAME_RATE, &fps) &&
        AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_FRAME_RATE, &rate))
        fps = rate;
    STARTUP("create");
    v->codec = AMediaCodec_createDecoderByType(mime);
    REQUIRE(v->codec);
    char *name = NULL;
    MEDIA(AMediaCodec_getName(v->codec, &name));
    // Keep MIME selection. Admit only the regular MediaTek video components
    // verified as accelerated, never a software fallback or a vendor wildcard.
    bool hardware = (!strncmp(name, "c2.qti.", 7) || !strncmp(name, "OMX.qcom.", 9) ||
                     !strcmp(name, "c2.mtk.avc.decoder") || !strcmp(name, "c2.mtk.hevc.decoder") ||
                     !strcmp(name, "c2.mtk.av1.decoder") ||
                     !strcmp(name, "c2.xring.avc.decoder") || !strcmp(name, "c2.xring.hevc.decoder") ||
                     !strcmp(name, "c2.xring.av1.decoder")) && !strstr(name, ".sw.");
    LOG("%sMediaCodec=%s hardware=%d %s %dx%d duration_us=%lld profile=%d level=%d fps=%.3f",
        thumbnail ? "thumb " : "", name, hardware, mime, width, height, (long long)*duration,
        profile, level, fps);
    AMediaCodec_releaseName(v->codec, name);
    v->decoder_error.kind = DEC_UNSUPPORTED;
    REQUIRE(hardware);
    // Let the hardware surface negotiate its native 8/10-bit storage. Forcing
    // a byte-buffer color format can trigger a conversion in the decoder.
    v->decoder_error.kind = DEC_AHB;
    MEDIA(AImageReader_newWithUsage(width, height, AIMAGE_FORMAT_PRIVATE,
                                    AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, 3, &v->reader));
    ANativeWindow *window = NULL;
    MEDIA(AImageReader_getWindow(v->reader, &window));
    v->decoder_error.kind = DEC_INIT;
    STARTUP("configure");
    media_status_t status = AMediaCodec_configure(v->codec, format, window, NULL, 0);
    if (status != AMEDIA_OK) {
        v->decoder_error.configure = true;
        media_error(&v->decoder_error, status);
        LOG("AMediaCodec_configure failed: %d", status);
        goto fail;
    }
    STARTUP("start");
    MEDIA(AMediaCodec_start(v->codec));
    STARTUP("started");
    v->started = true;
    *rejected = v->decoder_error;
    AMediaFormat_delete(format);
    return v;
fail:
    *rejected = xr_video_error(v);
    if (format) AMediaFormat_delete(format);
    xr_video_close(v, NULL);
    return NULL;
}

static void *seek_worker(void *arg);

Video *xr_video_open(VkDevice device, uint32_t family, uint32_t w, uint32_t h,
                     int fd, int64_t bytes, AMediaDataSource *source, int64_t *duration,
                     DecoderError *rejected) {
    Video *v = video_open(device, family, w, h, fd, bytes, source, duration, rejected, false);
    if (!v) return NULL;
    Seek *s = &v->seek;
    if (pthread_mutex_init(&s->lock, NULL)) goto fail;
    if (pthread_cond_init(&s->changed, NULL)) goto mutex;
    if (pthread_create(&s->thread, NULL, seek_worker, v)) goto cond;
    s->started = true;
    return v;
cond:
    pthread_cond_destroy(&s->changed);
mutex:
    pthread_mutex_destroy(&s->lock);
fail:
    rejected->kind = DEC_RESOURCES;
    xr_video_close(v, NULL);
    return NULL;
}

Video *xr_thumbnail_open(VkDevice device, uint32_t family, uint32_t w, uint32_t h,
                         int fd, int64_t bytes, AMediaDataSource *source, int64_t *duration,
                         DecoderError *rejected) {
    return video_open(device, family, w, h, fd, bytes, source, duration, rejected, true);
}

int64_t xr_thumbnail_origin(Video *v) {
    return AMediaExtractor_getSampleTime(v->input.extractor);
}

void xr_thumbnail_segment(Video *v, int64_t lower_us, int64_t upper_us) {
    v->segment = lower_us;
    v->segment_end = upper_us;
    v->previous_sync = -1;
}

bool xr_thumbnail_can_retry(Video *v) {
    return v->segment >= 0 && v->previous_sync >= 0 && !v->waiting;
}

#if XR_STARTUP_TEST
void xr_thumbnail_request(Video *v, unsigned slot, int64_t lo, int64_t hi, int64_t target) {
    v->sample_slot = slot;
    v->sample_begin = mono_ns();
    v->decoded_before = v->decoded;
    v->first_output = v->first_output_ns = -1;
    v->input.packets_queued = 0;
    v->input.first_pts = v->input.last_pts = -1;
    v->stage = "request";
    LOG("M31 request slot=%u lo=%lld hi=%lld target=%lld retry=%d", slot,
        (long long)lo, (long long)hi, (long long)target, xr_thumbnail_can_retry(v));
}

void xr_thumbnail_result(Video *v, int status) {
    DecoderError e = status == 1 ? (DecoderError){0} : xr_video_error(v);
    LOG("M31 result slot=%u result=%d stage=%s kind=%d code=%d input=%u first_in=%lld "
        "last_in=%lld eos=%d decoded=%u first_out=%lld last_out=%lld drained=%d waiting=%d "
        "pts=%lld first_us=%lld elapsed_us=%lld",
        v->sample_slot, status, v->stage, e.kind, e.status, v->input.packets_queued,
        (long long)v->input.first_pts, (long long)v->input.last_pts, v->eos,
        v->decoded - v->decoded_before, (long long)v->first_output,
        (long long)(v->decoded == v->decoded_before ? -1 : v->output_pts),
        v->drained, v->waiting, (long long)(status == 1 ? v->pts : -1),
        (long long)(v->first_output_ns < 0 ? -1 : (v->first_output_ns - v->sample_begin) / 1000),
        (long long)(mono_ns() - v->sample_begin) / 1000);
}

void xr_thumbnail_gpu(unsigned slot, bool ok) {
    LOG("M31 gpu slot=%u ok=%d", slot, ok);
}
#endif

// Thumbnail extraction is synchronous. Detach the borrowed data source on
// its worker before retiring a still-in-flight image to another thread.
void xr_thumbnail_detach_input(Video *v) {
    input_close(&v->input);
    v->input = (Input){0};
}

// Synchronous AImage acquisition waits on the producer fence. The previously
// imported image remains valid while waiting, including on a paused seek.
static int acquire(Video *v, Picture *picture, bool discard) {
    THUMB_STAGE("acquire");
    AImage *image = NULL;
    media_status_t status = AImageReader_acquireNextImage(v->reader, &image);
    if (status == AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE) return 0;
    if (status != AMEDIA_OK) {
        v->decoder_error.kind = DEC_AHB;
        MEDIA(status);
    }
    v->waiting = false;
    if (discard) {
        AImage_delete(image);
        return 1;
    }
    *picture = (Picture){image, v->waiting_pts, v->color};
#if XR_STARTUP_TEST
    if (v->decoded == 1 || v->seek_ns) STARTUP("acquired");
#endif
    return 1;
fail:
    return -1;
}

// XR thread only, after the previous queue submission fence. Picture owns
// an acquired ImageReader image, never a detached AHardwareBuffer.
static int import(Video *v, Picture picture, int64_t *pts) {
    THUMB_STAGE("import");
#if XR_STARTUP_TEST
    if (!v->next || v->thumbnail) STARTUP("import");
#endif
    release_image(v);
    v->latched = picture.color;
    AImage *image = v->current = picture.image;
    AHardwareBuffer *buffer;
    v->render_error.kind = DEC_AHB;
    MEDIA_AT(v->render_error, AImage_getHardwareBuffer(image, &buffer));
    // One active import at a time. Never retain the buffer beyond its AImage.
    v->render_error.kind = DEC_VULKAN;
    Slot *slot = lookup(v, buffer, v->next + 1);
    REQUIRE(slot);
    AHardwareBuffer_Desc desc;
    AHardwareBuffer_describe(buffer, &desc);
    AImageCropRect rect;
    v->render_error.kind = DEC_AHB;
    MEDIA_AT(v->render_error, AImage_getCropRect(image, &rect));
    float width = rect.right - rect.left, height = rect.bottom - rect.top;
    REQUIRE(width > 0 && height > 0 && rect.left >= 0 && rect.top >= 0 &&
            (unsigned)rect.right <= desc.width && (unsigned)rect.bottom <= desc.height);
    v->params.crop[0] = (float)rect.left / desc.width;
    v->params.crop[1] = (float)rect.top / desc.height;
    v->params.crop[2] = width / desc.width;
    v->params.crop[3] = height / desc.height;
    v->params.margin[0] = 1.f / width;
    v->params.margin[1] = 1.f / height;
    v->params.aspect = width * v->pixel_aspect / height;
    if (v->params.rotation == 90 || v->params.rotation == 270)
        v->params.aspect = 1.f / v->params.aspect;
    VkDescriptorImageInfo view = {v->sampler, slot->view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                  .dstSet = v->set,
                                  .descriptorCount = 1,
                                  .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                                  .pImageInfo = &view};
    vkUpdateDescriptorSets(v->device, 1, &write, 0, NULL);
    *pts = v->pts = picture.pts;
    v->render_error.kind = DEC_INIT;
    if (!v->thumbnail && (v->next == 1 || v->next % 30 == 0))
        LOG("AImage=%u pts_us=%lld fence=acquireNextImage crop=%d,%d %.0fx%.0f", v->next,
            (long long)v->pts, rect.left, rect.top, width, height);
    return 1;
fail:
    return -1;
}

// The thumbnail worker owns this extractor. Prefer a single nearest-sync
// lookup. Only check the other side if a candidate is missing or unusable.
static bool seek_segment(Video *v, int64_t target) {
    AMediaExtractor *ex = v->input.extractor;
    const SeekMode modes[] = { AMEDIAEXTRACTOR_SEEK_CLOSEST_SYNC,
                               AMEDIAEXTRACTOR_SEEK_NEXT_SYNC,
                               AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC };
    bool eof = false;
    v->segment_frames = 0;
    for (unsigned i = v->previous_sync >= 0; i < 3; i++) {
        SeekMode mode = modes[i];
        // Include an index timestamp rounded down to the requested microsecond.
        int64_t query = target + (mode == AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC && target < INT64_MAX);
        media_status_t status = AMediaExtractor_seekTo(ex, query, mode);
        int64_t pts = status == AMEDIA_OK ? AMediaExtractor_getSampleTime(ex) : -1;
        uint32_t flags = pts >= 0 ? AMediaExtractor_getSampleFlags(ex) : 0;
#if XR_STARTUP_TEST
        v->input.seek_status = status;
        LOG("M31 candidate slot=%u mode=%d query=%lld code=%d landed=%lld flags=%u",
            v->sample_slot, mode, (long long)query, status, (long long)pts, flags);
#endif
        if (status != AMEDIA_OK) {
            v->decoder_error.status = status;
            continue;
        }
        if (pts < 0) {
            eof = true;
            continue;
        }
        if (!(flags & AMEDIAEXTRACTOR_SAMPLE_FLAG_SYNC) || pts == v->previous_sync ||
            pts >= v->segment_end) continue;
        if (pts < v->segment) {
            // A short clip can span several slots within a single GOP. Limit
            // reference work and never publish the preceding slot's image.
            if (mode != AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC || target - pts > 6000000)
                continue;
            v->seek_floor = target;
        } else {
            v->seek_floor = pts;
        }
        v->previous_sync = pts;
        v->decoder_error.status = AMEDIA_OK;
        return true;
    }
    v->decoder_error.kind = eof && !v->decoder_error.status ? DEC_END : DEC_SEEK;
    return false;
}

// The XR thread supplies the media clock. Keep at most one outstanding
// release to the ImageReader so a seek can never consume an old generation.
static int decode(Video *v, int64_t clock, int64_t *pending_seek, int paused,
                  Picture *picture, bool preview) {
    int64_t seek = *pending_seek;
    int fresh = 0;
    if (v->waiting) {
        if (seek < 0 && (paused || (clock >= 0 && v->waiting_pts > clock))) return 0;
        int status = acquire(v, picture, seek >= 0);
        if (status <= 0) return status;
        if (seek < 0) {
            if (clock < 0 || v->thumbnail) return 1;
            fresh = 1;
        }
    }
    if (seek >= 0) {
        THUMB_STAGE("flush");
        int64_t start = mono_ns();
        if (v->thumbnail) {
            v->decoder_error.kind = DEC_DECODE;
            v->decoder_error.status = 0;
            v->render_error.kind = DEC_INIT;
            v->render_error.status = 0;
        }
        bool flush_needed = v->queued;
        if (flush_needed) STARTUP("flush");
        if (flush_needed) MEDIA(AMediaCodec_flush(v->codec));
        int64_t flush = mono_ns();
        STARTUP("seek");
        THUMB_STAGE("seek");
        if (v->thumbnail) {
            // A missing seek target queues nothing. Do not flush again when
            // advancing to the next independent slot.
            v->output = -1;
            v->queued = v->eos = v->drained = v->format_changed = false;
        }
        // An MP4 sync point can round down to the requested microsecond.
        // Query just beyond it on first local Surface playback. Never advance
        // the actual presentation floor or accept a later index position.
        bool inclusive = v->surface && !v->thumbnail && !v->decoded &&
                         !v->input.packets && seek > 0 && seek < INT64_MAX;
        bool segmented = v->thumbnail && v->segment >= 0;
        bool located = segmented ? seek_segment(v, seek) : input_seek(&v->input, seek + inclusive);
        if (inclusive) {
            int64_t sync = located ? AMediaExtractor_getSampleTime(v->input.extractor) : -1;
            if (sync < 0 || sync > seek) located = input_seek(&v->input, seek);
        }
#if XR_STARTUP_TEST
        if (v->thumbnail) {
            int64_t landed = located ? AMediaExtractor_getSampleTime(v->input.extractor) : -1;
            unsigned flags = landed >= 0 ? AMediaExtractor_getSampleFlags(v->input.extractor) : 0;
            LOG("M31 seek slot=%u flush=%d flush_us=%lld seek_us=%lld code=%d landed=%lld flags=%u",
                v->sample_slot, flush_needed, (long long)(flush - start) / 1000,
                (long long)(mono_ns() - flush) / 1000, v->input.seek_status,
                (long long)landed, flags);
        }
#endif
        if (!located) {
            if (!segmented) v->decoder_error.kind = DEC_READ;
            goto fail;
        }
        if (!v->thumbnail) {
            int64_t sync = v->input.packets ? -1 : AMediaExtractor_getSampleTime(v->input.extractor);
            v->seek_ns = mono_ns();
            v->key_ns = 0;
            if (!v->input.packets)
                LOG("seek request_us=%lld sync_us=%lld", (long long)seek, (long long)sync);
            LOG("M21 execute target_us=%lld flush_us=%lld %s_us=%lld",
                (long long)seek, (long long)(flush - start) / 1000,
                v->input.packets ? "enqueue" : "extractor", (long long)(v->seek_ns - flush) / 1000);
        }
        *pending_seek = -1;
        if (!segmented) v->seek_floor = preview ? 0 : seek;
        v->output = -1;
        v->queued = v->eos = v->drained = v->format_changed = false;
    }
    if (paused) return 0;
    if (v->drained && v->output < 0) return fresh ? 1 : 2;
    // Bounded non-blocking input for reference frames and codec startup.
    THUMB_STAGE("feed");
    if (!input_feed(&v->input, v->codec, 4, &v->eos, &v->queued)) {
        if (v->input.codec_error) media_error(&v->decoder_error, v->input.codec_error);
        else v->decoder_error.kind = DEC_READ;
        goto fail;
    }
    // Keep the latest due frame and at most one future output. Drop an
    // overdue frame only when a newer eligible frame actually exists.
    THUMB_STAGE("dequeue");
    ssize_t chosen = -1;
    for (int n = 0; n < 8; n++) {
        if (v->format_changed) {
            if (chosen >= 0) break;
            AMediaFormat *format = AMediaCodec_getOutputFormat(v->codec);
            REQUIRE(format);
            v->color = color_aspects(v->track, format);
            if (!v->thumbnail && v->color.transfer == 6) {
                const uint16_t *h = v->color.hdr10;
                LOG("HDR10 R=%u,%u G=%u,%u B=%u,%u W=%u,%u max=%u min=%u MaxCLL=%u MaxFALL=%u",
                    h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8], h[9], h[10], h[11]);
            }
            if (!v->thumbnail) LOG("output %s", AMediaFormat_toString(format));
            AMediaFormat_delete(format);
            v->format_changed = false;
        }
        // Hold one pre-target output until a successor arrives. On a seek
        // to duration - 1 the codec may deliver EOS as a separate empty
        // buffer, in which case the held output is the last visible frame.
        if (v->output < 0 || (!v->drained && v->output_pts < v->seek_floor)) {
            if (v->drained) break;
            AMediaCodecBufferInfo info;
            ssize_t index = AMediaCodec_dequeueOutputBuffer(v->codec, &info, 0);
            if (index == AMEDIACODEC_INFO_TRY_AGAIN_LATER) break;
            if (index == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED) {
                v->format_changed = true;
                continue;
            }
            if (index == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED) continue;
            if (index < 0) {
                media_error(&v->decoder_error, (int)index);
                goto fail;
            }
            v->drained = info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM;
            if (info.size <= 0 || (info.flags & AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG)) {
                MEDIA(AMediaCodec_releaseOutputBuffer(v->codec, index, false));
                continue;
            }
            if (v->seek_ns && !v->key_ns) v->key_ns = mono_ns();
            v->decoded++;
#if XR_STARTUP_TEST
            if (v->thumbnail && v->decoded == v->decoded_before + 1) {
                v->first_output = info.presentationTimeUs;
                v->first_output_ns = mono_ns();
            }
            if (v->decoded == 1) STARTUP("decoded");
#endif
            if (v->trace)
                LOG("decode pts_us=%lld mono_ns=%lld", (long long)info.presentationTimeUs,
                    (long long)mono_ns());
            if (v->output >= 0) {
                MEDIA(AMediaCodec_releaseOutputBuffer(v->codec, v->output, false));
                v->preroll++;
            }
            v->output = index;
            v->output_pts = info.presentationTimeUs;
            if (v->thumbnail && v->segment >= 0 && ++v->segment_frames > 180) {
                v->decoder_error.kind = DEC_THUMB_TIMEOUT;
                goto fail;
            }
            if (v->output_pts < v->seek_floor && !v->drained) continue;
        }
        if (v->thumbnail && v->segment >= 0 &&
            (v->output_pts < v->segment || v->output_pts >= v->segment_end)) {
            v->decoder_error.kind = v->drained ? DEC_END : DEC_SEEK;
            goto fail;
        }
        bool future = clock >= 0 && v->output_pts > clock;
        if (chosen >= 0) {
            if (future) break;
            MEDIA(AMediaCodec_releaseOutputBuffer(v->codec, chosen, false));
            v->dropped++;
        }
        chosen = v->output;
        v->output = -1;
        v->waiting_pts = v->output_pts;
        if (future || clock < 0 || v->thumbnail) break;
    }
    if (chosen < 0) return fresh;
    // Release one frame ahead so an asynchronous ImageReader delivery
    // need not halve playback cadence. Acquire only once its PTS is due.
    THUMB_STAGE("release");
    MEDIA(AMediaCodec_releaseOutputBuffer(v->codec, chosen, true));
    v->waiting = true;
    if (fresh || (clock >= 0 && v->waiting_pts > clock)) return fresh;
    return acquire(v, picture, false);
fail:
    return -1;
}

int xr_video_step(Video *v, int64_t clock, int64_t *seek, int paused, int64_t *pts) {
    v->clock = clock;
    if (v->paused != (bool)paused) {
        LOG("paused=%d position_us=%lld", paused, (long long)v->pts);
        v->paused = paused;
    }
    Picture picture = {0};
    int status = decode(v, clock, seek, paused, &picture, false);
    if (status == 1) return import(v, picture, pts);
    if (picture.image) AImage_delete(picture.image);
    return status;
}

// One coalescing mailbox. No decoder, extractor, fence, AAudio or Vulkan
// call is made under the mailbox lock. Both normal playback and thumbnails
// keep their direct path. Seeking transfers decoder ownership to this worker.
static void *seek_worker(void *arg) {
    Video *v = arg;
    Seek *s = &v->seek;
    unsigned handled = 0;
    pthread_mutex_lock(&s->lock);
    while (!s->stop) {
        if (handled == s->generation) {
            pthread_cond_wait(&s->changed, &s->lock);
            continue;
        }
        handled = s->generation;
        Audio *audio = s->audio;
        int64_t target = s->target, seek = target, origin = -1;
        // Superseded, acquired but not yet imported. The last displayed
        // image is a separate lease retained on the XR thread.
        Picture stale = s->ready;
        s->ready = (Picture){0};
        bool preview = s->preview || s->scrubbing;
        pthread_mutex_unlock(&s->lock);
        if (stale.image) AImage_delete(stale.image);
        xr_audio_hold(audio);
        pthread_mutex_lock(&s->lock);
        bool exact = false;
        int64_t refine_start = 0;
        while (!s->stop && handled == s->generation) {
            if (origin >= 0 && s->scrubbing) {
                pthread_cond_wait(&s->changed, &s->lock);
                continue;
            }
            pthread_mutex_unlock(&s->lock);
            if (exact) {
                bool ready = xr_audio_prime(audio, origin);
                if (!ready) nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
                pthread_mutex_lock(&s->lock);
                if (!ready) continue;
                if (handled == s->generation) s->done = true;
                break;
            }
            if (origin >= 0 && !refine_start) refine_start = mono_ns();
            Picture picture = {0};
            unsigned before = v->decoded;
            int status = decode(v, -1, &seek, 0, &picture, preview);
            if (!status) nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
            pthread_mutex_lock(&s->lock);
            if (s->stop || handled != s->generation) {
                pthread_mutex_unlock(&s->lock);
                if (picture.image) AImage_delete(picture.image);
                pthread_mutex_lock(&s->lock);
                break;
            }
            // Only a local handheld Surface with actual reference output
            // can renew its lease. Do not extend an idle or superseded seek.
            if (v->surface && !v->input.packets && v->decoded > before && status >= 0) {
                int64_t now = mono_ns();
                if (now < s->deadline_ns && now + 1000000000LL > s->deadline_ns) {
                    int64_t next = now + 1000000000LL;
                    s->deadline_ns = next < s->max_deadline_ns ? next : s->max_deadline_ns;
                }
            }
            if (!status) continue;
            if (status < 0 || (status == 2 && origin < 0)) {
                s->failed = true;
                break;
            }
            bool first = origin < 0;
            Picture replaced = {0};
            if (status == 1) {
                origin = picture.pts;
                replaced = s->ready;
                s->ready = picture;
                s->produced = handled;
            }
            // After preview, continue from the same sync point with no
            // second seek or flush. EOS may be a separate empty output.
            exact = !preview || origin >= target || v->drained || status == 2;
            v->seek_floor = target;
            preview = false;
            pthread_mutex_unlock(&s->lock);
            if (replaced.image) AImage_delete(replaced.image);
            if (first) {
                LOG("M21 decode key_us=%lld reference_us=%lld gen=%u preview=%d",
                    (long long)(v->key_ns - v->seek_ns) / 1000,
                    (long long)(mono_ns() - v->key_ns) / 1000, handled, !exact);
                v->seek_ns = 0;
                xr_audio_reset(audio);
            } else {
                LOG("M21 refine gen=%u reference_us=%lld", handled,
                    (long long)(mono_ns() - refine_start) / 1000);
            }
            pthread_mutex_lock(&s->lock);
        }
    }
    pthread_mutex_unlock(&s->lock);
    return NULL;
}

// 0 waiting, 1 imported image, 2 settled (last imported PTS is the
// audio anchor). An obsolete completion cannot be observed after request.
int xr_seek_step(Video *v, Audio *audio, int64_t request, bool scrubbing, bool preview,
                 int64_t input_us, int64_t *pts) {
    Seek *s = &v->seek;
    pthread_mutex_lock(&s->lock);
    if (request >= 0) {
        s->generation++;
        s->target = request;
        s->preview = preview;
        s->audio = audio;
        s->done = s->failed = false;
    }
    if (request >= 0 || s->scrubbing != scrubbing) {
        s->scrubbing = scrubbing;
        // A held stick may suspend refinement. Give the final generation
        // its own deadline on release, even after displaying a sync frame.
        s->deadline_ns = mono_ns() + 12000000000LL;
        s->max_deadline_ns = s->deadline_ns + 6000000000LL;
        pthread_cond_signal(&s->changed);
    }
    bool done = s->done, failed = s->failed;
    if (!done && !scrubbing && mono_ns() > s->deadline_ns) {
        LOG("Seek convergence timeout gen=%u", s->generation);
        pthread_mutex_unlock(&s->lock);
        return -2;
    }
    Picture picture = {0};
    if (s->generation == s->produced) {
        picture = s->ready;
        s->ready = (Picture){0};
    }
    pthread_mutex_unlock(&s->lock);
    if (request >= 0 && input_us >= 0) {
        v->first = true;
        v->input_ns = mono_ns() - input_us * 1000;
        LOG("M21 request gen=%u target_us=%lld input_us=%lld", s->generation,
            (long long)request, (long long)input_us);
    }
    *pts = v->pts;
    if (picture.image) {
        if (import(v, picture, pts) < 0) return -1;
        v->report = v->first;
        v->first = false;
    }
#if XR_STARTUP_TEST
    if (done) LOG("M27 settled pts_us=%lld", (long long)*pts);
#endif
    if (done && v->input_ns)
        LOG("M21 settle gen=%u input_us=%lld pts_us=%lld", s->generation,
            (long long)(mono_ns() - v->input_ns) / 1000, (long long)*pts);
    if (failed) return -1;
    return done ? 2 : picture.image != NULL;
}

bool xr_video_starved(Video *v) {
    return !v->waiting && v->output < 0 && !v->eos && input_empty(&v->input);
}

bool xr_video_buffer(Video *v) {
    return input_buffer(&v->input, false);
}

int xr_video_targets(Video *v, const VkImageView *targets) {
    for (int i = 0; i < (v->thumbnail || v->surface ? 1 : 2); i++) {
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

int xr_thumbnail_target(Video *v, VkImageView target) {
    return v->thumbnail && xr_video_targets(v, &target);
}

int xr_surface_target(Video *v, VkImageView target, uint32_t w, uint32_t h) {
    v->size = (VkExtent2D){w, h};
    v->params.screen_aspect = (float)w / h;
    return v->surface && xr_video_targets(v, &target);
}

void xr_video_draw(Video *v, VkCommandBuffer cmd, const float *matrices, int stereo,
                   int64_t predicted_ns, float radians, int64_t gpu_us) {
    v->params.radians = stereo < 0 ? radians : 0.f;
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
    for (int i = 0; i < (v->thumbnail || v->surface ? 1 : 2); i++) {
        v->params.eye = stereo < 0 ? -1 : (i ^ stereo);
        memcpy(v->params.transform, matrices + 16 * i, sizeof(v->params.transform));
        VkClearValue black = {.color = {.float32 = {0, 0, 0, stereo < 0 && !v->surface ? 0.f : 1.f}}};
        VkRenderPassBeginInfo render = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                        .renderPass = v->pass, .framebuffer = v->framebuffer[i],
                                        .renderArea = {{0, 0}, v->size},
                                        .clearValueCount = 1, .pClearValues = &black};
        vkCmdBeginRenderPass(cmd, &render, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pipeline);
        if (v->surface) {
            VkViewport viewport = {0, 0, v->size.width, v->size.height, 0, 1};
            vkCmdSetViewport(cmd, 0, 1, &viewport);
            vkCmdSetScissor(cmd, 0, 1, &render.renderArea);
        }
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, v->pl, 0, 1, &v->set, 0, NULL);
        vkCmdPushConstants(cmd, v->pl, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT,
                           0, sizeof(Params), &v->params);
        if (v->params.radians > 0.f)
            vkCmdDraw(cmd, 6, 48, 0, 0);
        else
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
    if (v->thumbnail) return;
#if XR_STARTUP_TEST
    if (v->frames == 1 || v->frames == 2)
        LOG("M27 draw frame=%u gpu_wait_us=%lld", v->frames, (long long)gpu_us);
#endif
    int64_t now = mono_ns();
    if (v->input_ns && now - v->input_ns < 1000000000 && v->last_draw)
        LOG("M21 xr gen=%u interval_us=%lld gpu_us=%lld wall_us=%lld", v->seek.generation,
            (long long)(predicted_ns - v->last_predicted) / 1000, (long long)gpu_us,
            (long long)(now - v->last_draw) / 1000);
    if (v->report) {
        LOG("M21 draw gen=%u input_us=%lld pts_us=%lld", v->seek.generation,
            (long long)(now - v->input_ns) / 1000, (long long)v->pts);
        v->report = false;
    }
    v->last_draw = now;
    v->last_predicted = predicted_ns;
    if (v->trace)
        LOG("draw pts_us=%lld predicted_ns=%lld mono_ns=%lld eye=%d clock_us=%lld",
            (long long)v->pts, (long long)predicted_ns, (long long)mono_ns(),
            stereo, (long long)v->clock);
    if (v->frames == 1 || v->frames % 60 == 0)
        LOG("wgpu Vulkan AHB -> %s frame=%u PTS=%lld predicted_ns=%lld eye_order=%d,%d",
            v->surface ? "Surface" : "XR x2", v->frames, (long long)v->pts,
            (long long)predicted_ns, stereo, stereo < 0 || v->surface ? -1 : 1 - stereo);
}

float xr_surface_draw(Video *v, VkCommandBuffer cmd, const float *camera,
                      const float *flat, int64_t predicted_ns, int64_t gpu_us) {
    float matrix[16] = {0};
    if (camera) {
        // Map a clip-space ray through pitch and yaw, then sample the
        // left eye with the same hemisphere transform as stereo playback.
        float aspect = v->params.screen_aspect;
        float fov = fminf(2.0943951f, fmaxf(.5235988f, camera[2]));
        float h = tanf(fov * .5f), w = h * aspect;
        float cy = cosf(camera[0]), sy = sinf(camera[0]);
        float cp = cosf(camera[1]), sp = sinf(camera[1]);
        matrix[0] = cy * w;
        matrix[2] = sy * w;
        matrix[4] = -sy * sp * h;
        matrix[5] = cp * h;
        matrix[6] = cy * sp * h;
        matrix[8] = sy * cp;
        matrix[9] = sp;
        matrix[10] = -cy * cp;
    } else {
        // The vertex shader applies aspect fit first. The screen-space
        // transformation never changes the decoded crop or the color path.
        float scale = fmaxf(1.f, flat[0]);
        float aspect = v->params.aspect / v->params.screen_aspect;
        float x = fmaxf(0.f, fminf(1.f, aspect) * scale - 1.f);
        float y = fmaxf(0.f, fminf(1.f, 1.f / aspect) * scale - 1.f);
        matrix[0] = matrix[5] = scale;
        matrix[12] = fminf(x, fmaxf(-x, flat[1]));
        matrix[13] = fminf(y, fmaxf(-y, -flat[2]));
        matrix[15] = 1.f;
    }
    xr_video_draw(v, cmd, matrix, camera ? 0 : -1, predicted_ns, 0.f, gpu_us);
    return v->params.aspect;
}

void xr_thumbnail_draw(Video *v, VkCommandBuffer cmd, int eye) {
    if (!v->thumbnail) return;
    float aspect = v->params.aspect;
    if (eye == -2) eye = aspect > 1.8f && aspect < 2.2f ? 0 : -1;
    float viewport = (float)v->size.width / v->size.height;
    float matrix[16] = {0};
    if (eye < 0) {
        // Disable spatial-screen fitting and fill the cache texture with a
        // centered crop, preserving the actual decoded aspect ratio.
        v->params.aspect = 4.f / 3.f;
        matrix[0] = fmaxf(1.f, aspect / viewport);
        matrix[5] = fmaxf(1.f, viewport / aspect);
        matrix[15] = 1.f;
    } else {
        // Match gallery.wgsl's default 16:9 VR180 projection and center crop.
        matrix[5] = tanf(1.465f * .5f) * fminf(1.f, (16.f / 9.f) / viewport);
        matrix[0] = matrix[5] * viewport;
        matrix[10] = -1.f;
    }
    xr_video_draw(v, cmd, matrix, eye, 0, 0.f, 0);
    v->params.aspect = aspect;
}
