// Local extractors use the original fd and codec input buffers directly.
// For custom input only, bounded compressed packets bridge the blocking NDK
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
} Input;

bool input_open(Input *input, int fd, int64_t bytes, AMediaDataSource *source);
bool input_buffer(Input *input, bool audio);
void input_close(Input *input);
bool input_seek(Input *input, int64_t position);
bool input_feed(Input *input, AMediaCodec *codec, int limit, bool *eos, bool *queued);
bool input_empty(Input *input);
