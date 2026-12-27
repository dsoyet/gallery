#include "metadata.h"
#include <libavutil/avstring.h>
#include <libavutil/display.h>
#include <libavutil/spherical.h>
#include <libavutil/stereo3d.h>
#include <math.h>

// Prefer decoded frame metadata, then container side data.
static const void *side_data(const AVFrame *frame, const AVCodecParameters *par,
                             enum AVFrameSideDataType ft, enum AVPacketSideDataType pt,
                             size_t min_size) {
    const AVFrameSideData *fs = av_frame_get_side_data(frame, ft);
    if (fs && fs->size >= min_size)
        return fs->data;
    const AVPacketSideData *ps =
        av_packet_side_data_get(par->coded_side_data, par->nb_coded_side_data, pt);
    return ps && ps->size >= min_size ? ps->data : NULL;
}

// 0 = ordinary, 1 = left eye first, 2 = right eye first.
int gallery_eye(const AVFrame *frame, const AVStream *stream) {
    const AVCodecParameters *par = stream->codecpar;
    const AVSphericalMapping *sphere = side_data(frame, par, AV_FRAME_DATA_SPHERICAL,
                                                 AV_PKT_DATA_SPHERICAL, sizeof(AVSphericalMapping));
    if (sphere && sphere->projection != AV_SPHERICAL_HALF_EQUIRECTANGULAR &&
        !(sphere->projection == AV_SPHERICAL_EQUIRECTANGULAR_TILE && sphere->bound_left &&
          sphere->bound_right))
        return 0;
    const AVStereo3D *stereo =
        side_data(frame, par, AV_FRAME_DATA_STEREO3D, AV_PKT_DATA_STEREO3D, sizeof(AVStereo3D));
    if (stereo && stereo->type != AV_STEREO3D_UNSPEC) {
        if (stereo->type != AV_STEREO3D_SIDEBYSIDE || stereo->view == AV_STEREO3D_VIEW_LEFT ||
            stereo->view == AV_STEREO3D_VIEW_RIGHT)
            return 0;
        return (stereo->flags & AV_STEREO3D_FLAG_INVERT) ? 2 : 1;
    }
    const AVDictionaryEntry *tag = av_dict_get(stream->metadata, "stereo_mode", NULL, 0);
    if (tag) {
        if (!av_strcasecmp(tag->value, "left_right"))
            return 1;
        if (!av_strcasecmp(tag->value, "right_left"))
            return 2;
        return 0;
    }
    return sphere ||
           (5LL * frame->width > 9LL * frame->height && 5LL * frame->width < 11LL * frame->height);
}

void gallery_geometry(AVFormatContext *fmt, AVStream *stream, AVFrame *frame,
                      float *aspect, float *angle, int *mirror) {
    const AVCodecParameters *par = stream->codecpar;
    AVRational sar = av_guess_sample_aspect_ratio(fmt, stream, frame);
    *aspect = (float)frame->width / frame->height * (sar.num > 0 && sar.den > 0 ? (float)av_q2d(sar) : 1);
    const uint8_t *matrix = side_data(frame, par, AV_FRAME_DATA_DISPLAYMATRIX,
              AV_PKT_DATA_DISPLAYMATRIX, 36);
    if (matrix) {
        int32_t m[9];
        memcpy(m, matrix, sizeof m);
        if ((double)m[0] * m[4] < (double)m[1] * m[3]) {
            av_display_matrix_flip(m, 1, 0);
            *mirror = 1;
        }
        double a = av_display_rotation_get(m);
        if (isfinite(a))
            *angle = (float)a;
    }
}
