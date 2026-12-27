#pragma once
#include <libavformat/avformat.h>

int gallery_eye(const AVFrame *, const AVStream *);
void gallery_geometry(AVFormatContext *, AVStream *, AVFrame *, float *, float *, int *);
