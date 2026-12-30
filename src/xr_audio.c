// XR services one audio track with bounded zero-timeout codec/output I/O.
#include <aaudio/AAudio.h>
#include <android/log.h>
#include <inttypes.h>
#include <media/NdkMediaCodec.h>
#include "xr_input.h"
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "GalleryXR", __VA_ARGS__)
#define REQUIRE(test) do { if (!(test)) { LOG("Audio failed: %s", #test); return false; } } while (0)

typedef struct Audio {
    Input input;
    AMediaFormat *track;

    AMediaCodec *codec;
    AAudioStream *stream;
    bool started, running, paused, eof, eos, done;
    int rate, stride;
    ssize_t index;
    const uint8_t *pcm;
    int frames;
    int64_t gap, origin, written, played, clock, mono, progress, start;
    const char *source;
    int64_t reset;
    unsigned draws;
} Audio;

static int64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

// Closing a paused output discards the old timeline, including any queued PCM.
// On seek keep only the track metadata and independent extractor.
static void release(Audio *a) {
    if (a->stream) {
        if (a->running) AAudioStream_requestPause(a->stream);
        AAudioStream_close(a->stream);
    }
    if (a->started) AMediaCodec_stop(a->codec);
    if (a->codec) AMediaCodec_delete(a->codec);
    *a = (Audio){.input = a->input, .track = a->track, .index = -1};
}

void xr_audio_hold(Audio *a) {
    if (!a || !a->running) return;
    if (AAudioStream_requestPause(a->stream) == AAUDIO_OK) a->running = false;
    else release(a);
}

void xr_audio_reset(Audio *a) {
    if (!a || (!a->codec && !a->done)) return;
    int64_t before = now_ns();
    release(a);
    a->reset = before;
    LOG("M21 audio reset_us=%lld", (long long)(now_ns() - before) / 1000);
}

void xr_audio_close(Audio *a) {
    if (!a) return;
    release(a);
    if (a->track) AMediaFormat_delete(a->track);
    input_close(&a->input);
    free(a);
    LOG("Audio close");
}

Audio *xr_audio_open(int fd, int64_t bytes, AMediaDataSource *source) {
    Audio *a = calloc(1, sizeof(Audio));
    if (!a) return NULL;
    a->index = -1;
    if (!input_open(&a->input, fd, bytes, source)) goto fail;
    for (size_t i = 0; i < AMediaExtractor_getTrackCount(a->input.extractor); i++) {
        const char *mime;
        a->track = AMediaExtractor_getTrackFormat(a->input.extractor, i);
        if (!a->track) goto fail;
        if (AMediaFormat_getString(a->track, AMEDIAFORMAT_KEY_MIME, &mime) &&
            !strncmp(mime, "audio/", 6)) {
            if (AMediaExtractor_selectTrack(a->input.extractor, i) != AMEDIA_OK) goto fail;
            if (source && !input_buffer(&a->input, true)) goto fail;
            return a;
        }
        AMediaFormat_delete(a->track);
        a->track = NULL;
    }
    LOG("Audio absent");
    xr_audio_close(a);
    return NULL;
fail:
    LOG("Audio failed: extractor");
    xr_audio_close(a);
    return NULL;
}

bool xr_audio_buffer(Audio *a) {
    return !a || input_buffer(&a->input, true);
}

static bool begin(Audio *a, int64_t origin) {
    const char *mime;
    REQUIRE(AMediaFormat_getString(a->track, AMEDIAFORMAT_KEY_MIME, &mime));
    a->source = "priming";
    a->origin = a->clock = origin;
    a->progress = now_ns();
    // Allow preroll for overlapping codec frames. Trim to the video PTS below.
    REQUIRE(input_seek(&a->input, origin > 100000 ? origin - 100000 : 0));
    a->codec = AMediaCodec_createDecoderByType(mime);
    REQUIRE(a->codec);
    char *name;
    REQUIRE(AMediaCodec_getName(a->codec, &name) == AMEDIA_OK);
    LOG("Audio codec=%s mime=%s origin_us=%" PRId64, name, mime, origin);
    AMediaCodec_releaseName(a->codec, name);
    REQUIRE(AMediaCodec_configure(a->codec, a->track, NULL, NULL, 0) == AMEDIA_OK);
    REQUIRE(AMediaCodec_start(a->codec) == AMEDIA_OK);
    a->started = true;
    return true;
}

static bool output(Audio *a) {
    AMediaFormat *format = AMediaCodec_getOutputFormat(a->codec);
    REQUIRE(format);
    int rate = 0, channels = 0, encoding = 2; // Android AudioFormat.ENCODING_PCM_16BIT
    bool valid = AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_SAMPLE_RATE, &rate) &&
                 AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_CHANNEL_COUNT, &channels);
    AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_PCM_ENCODING, &encoding);
    AMediaFormat_delete(format);
    REQUIRE(valid && rate > 0 && channels > 0 && channels <= 32);
    REQUIRE(encoding == 2 || encoding == 4); // PCM16 or PCM float
    const int stride = channels * (encoding == 2 ? 2 : 4);
    if (a->stream) {
        REQUIRE(a->rate == rate && a->stride == stride &&
                AAudioStream_getChannelCount(a->stream) == channels);
        return true;
    }
    a->rate = rate;
    a->stride = stride;
    AAudioStreamBuilder *builder;
    REQUIRE(AAudio_createStreamBuilder(&builder) == AAUDIO_OK);
    AAudioStreamBuilder_setContentType(builder, AAUDIO_CONTENT_TYPE_MOVIE);
    AAudioStreamBuilder_setSampleRate(builder, rate);
    AAudioStreamBuilder_setChannelCount(builder, channels);
    AAudioStreamBuilder_setFormat(builder, encoding == 2 ? AAUDIO_FORMAT_PCM_I16 : AAUDIO_FORMAT_PCM_FLOAT);
    AAudioStreamBuilder_setBufferCapacityInFrames(builder, rate / 10);
    aaudio_result_t result = AAudioStreamBuilder_openStream(builder, &a->stream);
    AAudioStreamBuilder_delete(builder);
    REQUIRE(result == AAUDIO_OK);
    LOG("AAudio rate=%d channels=%d encoding=%d device=%d capacity=%d", rate, channels, encoding,
        AAudioStream_getDeviceId(a->stream), AAudioStream_getBufferCapacityInFrames(a->stream));
    return true;
}

// A packet may start before the selected video frame or after a gap.
// Use absolute PTS to avoid accumulating sample-rounding error.
static bool block(Audio *a, const AMediaCodecBufferInfo *info) {
    if (!a->stream && !output(a)) return false;
    REQUIRE(info->size > 0 && info->size % a->stride == 0);
    // NDK through API 35 supplies the start pointer and size in separate
    // calls. Both the buffer capacity and BufferInfo.offset are unreliable.
    size_t unused;
    a->pcm = AMediaCodec_getOutputBuffer(a->codec, a->index, &unused);
    REQUIRE(a->pcm);
    a->frames = info->size / a->stride;
    __int128 delta = ((__int128)info->presentationTimeUs - a->origin) * a->rate;
    __int128 start = (delta + (delta < 0 ? -500000 : 500000)) / 1000000;
    REQUIRE(start <= INT64_MAX && start >= INT64_MIN + a->written);
    int64_t gap = (int64_t)start - a->written;
    if (gap < 0) {
        int trim = gap <= -a->frames ? a->frames : (int)-gap;
        a->pcm += trim * a->stride;
        a->frames -= trim;
    }
    a->gap = gap > 0 ? gap : 0;
    return true;
}

static bool play(Audio *a) {
    static const uint8_t silence[8192] = {0};
    for (int i = 0; i < 8; i++) {
        if (a->index < 0) {
            if (a->eos) break;
            AMediaCodecBufferInfo info;
            a->index = AMediaCodec_dequeueOutputBuffer(a->codec, &info, 0);
            if (a->index == AMEDIACODEC_INFO_TRY_AGAIN_LATER) break;
            if (a->index == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED) {
                if (!output(a)) return false;
                continue;
            }
            if (a->index == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED) continue;
            REQUIRE(a->index >= 0);
            a->eos = info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM;
            if (info.size && !block(a, &info)) return false;
        }
        if (a->gap || a->frames) {
            int limit = sizeof(silence) / a->stride;
            int count = a->gap ? (a->gap < limit ? (int)a->gap : limit) : a->frames;
            int n = AAudioStream_write(a->stream, a->gap ? silence : a->pcm, count, 0);
            REQUIRE(n >= 0);
            if (!n) break;
            a->written += n;
            if (a->gap) a->gap -= n;
            else {
                a->pcm += n * a->stride;
                a->frames -= n;
            }
            if (a->gap || a->frames) continue;
        }
        REQUIRE(AMediaCodec_releaseOutputBuffer(a->codec, a->index, false) == AMEDIA_OK);
        a->index = -1;
    }
    return true;
}

// Timestamp is the endpoint presentation frame at CLOCK_MONOTONIC time.
// During asynchronous startup give timestamps a chance to become valid,
// then fall back to endpoint consumption. Never advance on writes alone.
static bool update(Audio *a) {
    a->mono = now_ns();
    a->source = "priming";
    int64_t position = a->played;
    if (a->stream && a->written > 0) {
        if (!a->running) {
            aaudio_stream_state_t state = AAUDIO_STREAM_STATE_UNKNOWN;
            REQUIRE(AAudioStream_waitForStateChange(a->stream, AAUDIO_STREAM_STATE_UNKNOWN,
                                                     &state, 0) == AAUDIO_OK);
            if (state == AAUDIO_STREAM_STATE_PAUSING) {
                REQUIRE(a->mono - a->progress < 2000000000);
                return true;
            }
            REQUIRE(AAudioStream_requestStart(a->stream) == AAUDIO_OK);
            a->running = true;
            a->start = a->mono;
        }
        int64_t frame, ns;
        if (AAudioStream_getTimestamp(a->stream, CLOCK_MONOTONIC, &frame, &ns) == AAUDIO_OK &&
            ns >= a->start && ns <= a->mono + 100000000 && a->mono - ns <= 100000000) {
            position = frame + (a->mono - ns) * a->rate / 1000000000;
            a->source = "timestamp";
        } else if (a->mono - a->start > 100000000) {
            position = AAudioStream_getFramesRead(a->stream);
            REQUIRE(position >= 0);
            a->source = "read";
        }
        if (position > a->written) position = a->written;
        if (position > a->played) {
            if (a->reset) {
                LOG("M21 audio recovery_us=%lld", (long long)(a->mono - a->reset) / 1000);
                a->reset = 0;
            }
            a->progress = a->mono;
            a->played = position;
            a->clock = a->origin + position * 1000000 / a->rate;
        }
    }
    if (input_empty(&a->input)) a->progress = a->mono;
    REQUIRE(a->mono - a->progress < 2000000000);
    return true;
}

// Prepare the new timeline on the seek worker. Only xr_audio_step on
// the owner thread may start playback, after validating this generation.
bool xr_audio_prime(Audio *a, int64_t origin) {
    if (!a || a->done) return true;
    if ((a->codec || begin(a, origin)) &&
        input_feed(&a->input, a->codec, 8, &a->eof, NULL) && play(a)) {
        if (a->written > 0 || a->eos) return true;
        if (input_empty(&a->input) || now_ns() - a->progress < 2000000000) return false;
        LOG("Audio failed: seek priming timeout");
    }
    release(a);
    a->done = true;
    return true;
}

// Zero means control returns to the XR clock until a seek starts a new epoch.
int xr_audio_step(Audio *a, int paused, int64_t *clock) {
    if (!a || a->done) return 0;
    if (a->paused != (bool)paused) {
        a->draws = 0;
        a->paused = paused;
        a->progress = now_ns();
    }
    if (paused) {
        if (a->running) {
            if (AAudioStream_requestPause(a->stream) != AAUDIO_OK) {
                LOG("Audio failed: pause");
                goto finish;
            }
            a->running = false;
        }
        a->mono = now_ns();
        a->source = "paused";
        return 1;
    }
    if (!a->codec && !begin(a, *clock)) goto finish;
    if (!input_feed(&a->input, a->codec, 8, &a->eof, NULL) || !play(a) || !update(a)) goto finish;
    *clock = a->clock;
    if (!a->eos || a->index >= 0 || a->played < a->written) return 1;
    LOG("Audio drained played=%" PRId64 " written=%" PRId64, a->played, a->written);
finish:
    release(a);
    a->done = true;
    return 0;
}

void xr_audio_present(Audio *a, int64_t pts, int64_t predicted) {
    if (!a || !a->codec || !a->mono || a->draws++ % 8) return;
    LOG("AV clock_us=%" PRId64 " pts_us=%" PRId64 " paused=%d source=%s played=%" PRId64
        " written=%" PRId64 " xruns=%d predicted_ns=%" PRId64 " mono_ns=%" PRId64,
        a->clock, pts, a->paused, a->source, a->played, a->written,
        a->stream ? AAudioStream_getXRunCount(a->stream) : 0, predicted, a->mono);
}
