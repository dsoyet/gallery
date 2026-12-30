#include "xr_input.h"
#include <android/log.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define LOG(...) __android_log_print(ANDROID_LOG_INFO, "GalleryXR", __VA_ARGS__)
#define DEPTH 32

typedef struct {
    int64_t pts;
    size_t size;
    uint8_t *data;
} Packet;

struct Packets {
    AMediaExtractor *extractor;
    pthread_t thread;
    pthread_mutex_t mutex;
    pthread_cond_t changed;
    Packet queue[DEPTH];
    size_t limit, bytes, peak;
    unsigned head, count, generation, stalls;
    int64_t seek;
    bool stop, failed, waiting, starved, audio;
};

static void clear(Packets *p) {
    for (unsigned n = 0; n < p->count; n++)
        free(p->queue[(p->head + n) % DEPTH].data);
    p->count = 0;
    p->bytes = 0;
}

static void *extract(void *arg) {
    Packets *p = arg;
    AMediaExtractor *ex = p->extractor;
    pthread_mutex_lock(&p->mutex);
    while (!p->stop) {
        if (p->waiting || p->count == DEPTH) {
            pthread_cond_wait(&p->changed, &p->mutex);
            continue;
        }
        int64_t seek = p->seek;
        p->seek = -1;
        unsigned generation = p->generation;
        pthread_mutex_unlock(&p->mutex);
        struct timespec start;
        if (seek >= 0 && !p->audio) clock_gettime(CLOCK_MONOTONIC, &start);
        bool ok = seek < 0 || AMediaExtractor_seekTo(ex, seek, AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC) == AMEDIA_OK;
        Packet packet = {.pts = ok ? AMediaExtractor_getSampleTime(ex) : -1};
        if (seek >= 0 && !p->audio) {
            struct timespec end;
            clock_gettime(CLOCK_MONOTONIC, &end);
            int64_t us = (end.tv_sec - start.tv_sec) * 1000000 + (end.tv_nsec - start.tv_nsec) / 1000;
            LOG("seek request_us=%" PRId64 " sync_us=%" PRId64 " extractor_us=%" PRId64,
                seek, packet.pts, us);
        }
        if (packet.pts >= 0) {
            ssize_t size = AMediaExtractor_getSampleSize(ex);
            ok = size > 0 && (size_t)size <= p->limit;
            if (ok) {
                packet.size = size;
                packet.data = malloc(size);
                ok = packet.data && AMediaExtractor_readSampleData(ex, packet.data, size) == size;
            }
        }
        pthread_mutex_lock(&p->mutex);
        while (ok && !p->stop && generation == p->generation && p->bytes + packet.size > p->limit)
            pthread_cond_wait(&p->changed, &p->mutex);
        if (p->stop || generation != p->generation || !ok) {
            free(packet.data);
            if (!ok && generation == p->generation) p->failed = p->waiting = true;
            continue;
        }
        p->queue[(p->head + p->count++) % DEPTH] = packet;
        p->bytes += packet.size;
        if (p->bytes > p->peak) p->peak = p->bytes;
        if (packet.pts < 0) {
            p->waiting = true;
        } else {
            pthread_mutex_unlock(&p->mutex);
            AMediaExtractor_advance(ex);
            pthread_mutex_lock(&p->mutex);
        }
    }
    pthread_mutex_unlock(&p->mutex);
    return NULL;
}

bool input_open(Input *input, int fd, int64_t bytes, AMediaDataSource *source) {
    AMediaExtractor *ex = input->extractor = AMediaExtractor_new();
    return ex && (source ? AMediaExtractor_setDataSourceCustom(ex, source)
                         : AMediaExtractor_setDataSourceFd(ex, fd, 0, bytes)) == AMEDIA_OK;
}

// Must be called on the opening worker after track selection. Wait for
// the first seek, including for a start at zero.
bool input_buffer(Input *input, bool audio) {
    Packets *p = calloc(1, sizeof(*p));
    if (!p) return false;
    p->extractor = input->extractor;
    p->waiting = true;
    p->audio = audio;
    p->limit = (audio ? 1 : 12) << 20;
    if (pthread_mutex_init(&p->mutex, NULL)) goto fail;
    if (pthread_cond_init(&p->changed, NULL)) goto mutex;
    if (pthread_create(&p->thread, NULL, extract, p)) goto cond;
    input->packets = p;
    return true;
cond:
    pthread_cond_destroy(&p->changed);
mutex:
    pthread_mutex_destroy(&p->mutex);
fail:
    free(p);
    return false;
}

void input_close(Input *input) {
    Packets *p = input->packets;
    if (p) {
        pthread_mutex_lock(&p->mutex);
        p->stop = true;
        pthread_cond_signal(&p->changed);
        pthread_mutex_unlock(&p->mutex);
        pthread_join(p->thread, NULL);
        LOG("stream track=%s queue_peak=%zu limit=%zu empty_events=%u", p->audio ? "audio" : "video",
            p->peak, p->limit, p->stalls);
        clear(p);
        pthread_cond_destroy(&p->changed);
        pthread_mutex_destroy(&p->mutex);
        free(p);
    }
    if (input->extractor) AMediaExtractor_delete(input->extractor);
}

bool input_seek(Input *input, int64_t position) {
    Packets *p = input->packets;
    if (!p) {
        media_status_t status = AMediaExtractor_seekTo(input->extractor, position,
                                                       AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC);
#if XR_STARTUP_TEST
        input->seek_status = status;
#endif
        return status == AMEDIA_OK;
    }
    pthread_mutex_lock(&p->mutex);
    clear(p);
    p->seek = position;
    p->generation++;
    p->waiting = p->failed = false;
    p->starved = true; // Startup and seek priming are not underflows.
    pthread_cond_signal(&p->changed);
    pthread_mutex_unlock(&p->mutex);
    return true;
}

bool input_empty(Input *input) {
    Packets *p = input->packets;
    if (!p) return false;
    pthread_mutex_lock(&p->mutex);
    bool empty = !p->count && !p->waiting;
    pthread_mutex_unlock(&p->mutex);
    return empty;
}

bool input_feed(Input *input, AMediaCodec *codec, int limit, bool *eos, bool *queued) {
    AMediaExtractor *ex = input->extractor;
    Packets *p = input->packets;
    input->codec_error = AMEDIA_OK;
    for (int n = 0; n < limit && !*eos; n++) {
        // The producer only appends. Only this consumer may seek, invalidate
        // the queue or pop an item. No I/O or decoder calls under the lock.
        if (p) {
            pthread_mutex_lock(&p->mutex);
            bool failed = p->failed;
            bool empty = !p->count;
            if (empty && !p->starved) p->stalls++;
            p->starved = empty;
            pthread_mutex_unlock(&p->mutex);
            if (failed) return false;
            if (empty) break;
        }
        ssize_t index = AMediaCodec_dequeueInputBuffer(codec, 0);
        if (index == AMEDIACODEC_INFO_TRY_AGAIN_LATER) break;
        if (index < 0) {
            input->codec_error = (int32_t)index;
            return false;
        }
        size_t capacity;
        uint8_t *data = AMediaCodec_getInputBuffer(codec, index, &capacity);
        if (!data) {
            input->codec_error = AMEDIA_ERROR_UNKNOWN;
            return false;
        }
        int64_t pts;
        ssize_t size;
        if (p) {
            pthread_mutex_lock(&p->mutex);
            Packet packet = p->queue[p->head];
            p->head = (p->head + 1) % DEPTH;
            p->count--;
            p->bytes -= packet.size;
            pthread_cond_signal(&p->changed);
            pthread_mutex_unlock(&p->mutex);
            pts = packet.pts;
            size = packet.size;
            if (size && packet.size <= capacity) memcpy(data, packet.data, packet.size);
            free(packet.data);
        } else {
            pts = AMediaExtractor_getSampleTime(ex);
            size = pts < 0 ? 0 : AMediaExtractor_readSampleData(ex, data, capacity);
        }
        if (size < 0 || (size_t)size > capacity) return false;
        *eos = pts < 0;
        input->codec_error = AMediaCodec_queueInputBuffer(codec, index, 0, size, *eos ? 0 : pts,
                                                         *eos ? AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM : 0);
        if (input->codec_error != AMEDIA_OK)
            return false;
#if XR_STARTUP_TEST
        if (!*eos) {
            if (!input->packets_queued++) input->first_pts = pts;
            input->last_pts = pts;
        }
#endif
        if (queued) *queued = true;
        if (!p && !*eos) AMediaExtractor_advance(ex);
    }
    return true;
}
