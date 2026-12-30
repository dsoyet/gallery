// Local extractors use the original fd. For custom input and asynchronous
// local playback, bounded compressed packets bridge the blocking NDK
// extractor and the render thread. The worker alone touches the extractor.
#pragma once
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaDataSource.h>
#include <media/NdkMediaExtractor.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct Packets Packets;
typedef struct {
    AMediaExtractor *extractor;
    Packets *packets;
    int32_t codec_error;
#if XR_STARTUP_TEST
    int32_t seek_status;
    unsigned packets_queued;
    int64_t first_pts, last_pts;
#endif
} Input;

bool input_open(Input *input, int fd, int64_t bytes, AMediaDataSource *source);
bool input_buffer(Input *input, bool audio);
void input_close(Input *input);
bool input_seek(Input *input, int64_t position);
bool input_feed(Input *input, AMediaCodec *codec, int limit, bool *eos, bool *queued);
bool input_empty(Input *input);
