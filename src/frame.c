#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/avstring.h>
#include <libavutil/display.h>
#include <libavutil/imgutils.h>
#include <libavutil/spherical.h>
#include <libavutil/stereo3d.h>
#include <libavutil/time.h>
#include <libswscale/swscale.h>
#include <math.h>

typedef struct {
    uint8_t *pixels;
    int width, height;
    float aspect, angle;
    int64_t open_us, decode_us, scale_us;
    int mirror;
    float projection[2];
    int64_t pts;
    int eye;
    int64_t audio_origin;
    unsigned viewport[2], target[2];
    float luma[2];
} Picture;

static int deny_open(AVFormatContext *s, AVIOContext **p, const char *url, int flags,
                     AVDictionary **options) {
    return AVERROR(EACCES);
}
static int expired(void *opaque) { return av_gettime_relative() > *(int64_t *)opaque; }
void quiet(void) { av_log_set_level(AV_LOG_QUIET); }
void release_pixels(void *p) { av_free(p); }

// Probe an unfamiliar suffix without opening a decoder or following playlist URLs.
int video_header(const char *path) {
    AVIOContext *io = NULL;
    if (avio_open(&io, path, AVIO_FLAG_READ) < 0)
        return 0;
    unsigned char data[8192 + AVPROBE_PADDING_SIZE] = {0};
    int n = avio_read(io, data, 8192);
    avio_closep(&io);
    if (n <= 0)
        return 0;
    AVProbeData probe = {"", data, n, NULL};
    const AVInputFormat *fmt = av_probe_input_format(&probe, 1);
    if (!fmt)
        return 0;
    char name[64] = {0};
    size_t len = strcspn(fmt->name, ",");
    if (len >= sizeof name)
        return 0;
    memcpy(name, fmt->name, len);
    return av_match_name(
        name, "mov,matroska,avi,flv,asf,mpeg,mpegts,mpegvideo,m4v,mxf,dv,hevc,h264,av1,ivf,rm,nut,"
              "yuv4mpegpipe,wtv,gxf,bink,smk,roq,nuv,pva,vivo,film_cpk,4xm,amv,vc1");
}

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
static int vr_eye(const AVFrame *frame, const AVStream *stream) {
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

int extract(const char *path, int first, int count, int frames, unsigned width, unsigned height, Picture *out) {
    int64_t start = av_gettime_relative(), deadline = start + 5000000;
    AVFormatContext *fmt = avformat_alloc_context();
    AVIOContext *io = NULL;
    AVCodecContext *ctx = NULL;
    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    struct SwsContext *scale = NULL;
    int ok = 0;
    if (!fmt || !pkt || !frame)
        goto done;
    fmt->interrupt_callback = (AVIOInterruptCB){expired, &deadline};
    if (avio_open2(&io, path, AVIO_FLAG_READ, &fmt->interrupt_callback, NULL) < 0)
        goto done;
    fmt->pb = io;
    fmt->io_open = deny_open;
    fmt->max_streams = 128;
    fmt->max_index_size = 32 * 1024 * 1024;
    fmt->probesize = 4 * 1024 * 1024;
    fmt->max_analyze_duration = AV_TIME_BASE;
    if (avformat_open_input(&fmt, path, NULL, NULL) < 0)
        goto done;
    // MOV/MP4 sample tables already describe the streams and sync points.
    if (!fmt->nb_streams || !strstr(fmt->iformat->name, "mov"))
        avformat_find_stream_info(fmt, NULL);
    const AVCodec *codec = NULL;
    int v = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, &codec, 0);
    if (v < 0)
        goto done;
    AVStream *stream = fmt->streams[v];
    int audio = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    AVCodecParameters *par = stream->codecpar;
    if (stream->disposition & AV_DISPOSITION_ATTACHED_PIC)
        goto done;
    ctx = avcodec_alloc_context3(codec);
    if (!ctx || avcodec_parameters_to_context(ctx, par) < 0)
        goto done;
    ctx->thread_count = 1;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    for (unsigned j = 0; j < fmt->nb_streams; j++)
        if ((int)j != v)
            fmt->streams[j]->discard = AVDISCARD_ALL;
    ctx->max_pixels = 4096LL * 8192;
    if (avcodec_open2(ctx, codec, NULL) < 0)
        goto done;
    int64_t duration = stream->duration;
    if (duration <= 0 && fmt->duration > 0)
        duration = av_rescale_q(fmt->duration, AV_TIME_BASE_Q, stream->time_base);
    for (int sample = first; sample < first + count; ++sample, ++out) {
        if (sample != first) {
            avcodec_flush_buffers(ctx);
            av_frame_unref(frame);
            sws_freeContext(scale);
            scale = NULL;
            start = av_gettime_relative();
        }
        if (duration > 0) {
            int64_t base = stream->start_time == AV_NOPTS_VALUE ? 0 : stream->start_time;
            // Preserve the static cover; animate at the midpoint of each time slice.
            int64_t offset = av_rescale(duration, 1 + 2 * sample, frames == 1 ? 8 : 2 * frames);
            if (base > INT64_MAX - offset)
                break;
            int64_t ts = base + offset;
            av_seek_frame(fmt, v, ts, AVSEEK_FLAG_BACKWARD);
        }
        int64_t opened = av_gettime_relative();
        for (int i = 0; i < 512 && !expired(&deadline); ++i) {
            av_packet_unref(pkt);
            int eof = av_read_frame(fmt, pkt) < 0;
            if (!eof && pkt->stream_index != v)
                continue;
            if (avcodec_send_packet(ctx, eof ? NULL : pkt) < 0)
                break;
            int status = avcodec_receive_frame(ctx, frame);
            // A complete sync sample can be held by the reordering buffer.
            if (status == AVERROR(EAGAIN) && !eof && (pkt->flags & AV_PKT_FLAG_KEY) &&
                (par->codec_id == AV_CODEC_ID_HEVC || par->codec_id == AV_CODEC_ID_H264) &&
                strstr(fmt->iformat->name, "mov")) {
                avcodec_send_packet(ctx, NULL);
                status = avcodec_receive_frame(ctx, frame);
                if (status != 0)
                    avcodec_flush_buffers(ctx);
            }
            if (status == 0) {
                int64_t decoded = av_gettime_relative();
                int eye = frame->width >= 2 ? vr_eye(frame, stream) : 0;
                out->eye = eye;
                out->pts = frame->best_effort_timestamp;
                out->audio_origin = audio < 0 || out->pts == AV_NOPTS_VALUE ? AV_NOPTS_VALUE :
                    av_rescale_q(out->pts, stream->time_base, AV_TIME_BASE_Q);
                if (eye) {
                    // The 16:9 frustum covers +/-58 degrees horizontally and +/-42
                    // vertically. Keep +/-60 and +/-45, rounded out for chroma.
                    int ew = frame->width / 2, eh = frame->height;
                    int x = (ew / 6) & ~1, y = (eh / 4) & ~1;
                    frame->crop_left = x + (eye == 2 ? frame->width - ew : 0);
                    frame->crop_right = x + (eye == 1 ? frame->width - ew : 0);
                    frame->crop_top = frame->crop_bottom = y;
                    if (av_frame_apply_cropping(frame, AV_FRAME_CROP_UNALIGNED) < 0)
                        break;
                    out->projection[0] = (float)ew / frame->width;
                    out->projection[1] = (float)eh / frame->height;
                }
                int w = frame->width, h = frame->height;
                AVRational sar = av_guess_sample_aspect_ratio(fmt, stream, frame);
                out->aspect = (float)w / h * (sar.num > 0 && sar.den > 0 ? (float)av_q2d(sar) : 1);
                const uint8_t *matrix = side_data(frame, par, AV_FRAME_DATA_DISPLAYMATRIX,
                                                  AV_PKT_DATA_DISPLAYMATRIX, 36);
                if (matrix) {
                    int32_t m[9];
                    memcpy(m, matrix, sizeof m);
                    if ((double)m[0] * m[4] < (double)m[1] * m[3]) {
                        av_display_matrix_flip(m, 1, 0);
                        out->mirror = 1;
                    }
                    double a = av_display_rotation_get(m);
                    if (isfinite(a))
                        out->angle = (float)a;
                }
                out->viewport[0] = width;
                out->viewport[1] = height;
                // Invert the same rotated cover transform used by gpu::crop.
                double angle = out->angle * 0.017453292519943295;
                double c = fabs(cos(angle)), s = fabs(sin(angle));
                double aspect = eye ? 16. / 9. : out->aspect;
                double cover = fmax((width*c + height*s)/aspect, width*s + height*c);
                double max_w = eye ? w * out->projection[0] * .644 : w;
                double max_h = eye ? h * out->projection[1] * 1.465 / 3.14159265 : h;
                out->target[0] = (unsigned)fmax(1., round(fmin(max_w, cover * aspect)));
                out->target[1] = (unsigned)fmax(1., round(fmin(max_h, cover)));
                if (eye && out->angle == 0) {
                    // Include panscan in the projection pass. Limit each axis by
                    // the actual angular span sampled from the original eye.
                    double f = tan(1.465 / 2) / cover;
                    double ax = 2 * atan(width * f) / 3.14159265;
                    double ay = 2 * atan(height * f) / 3.14159265;
                    out->target[0] = (unsigned)fmax(1, round(fmin(width, w * out->projection[0] * ax)));
                    out->target[1] = (unsigned)fmax(1, round(fmin(height, h * out->projection[1] * ay)));
                }
                // Preserve original eye samples until the projection shader.
                out->width = eye ? w : (int)out->target[0];
                out->height = eye ? h : (int)out->target[1];
                // Pack limited-range 4:2:0 into one R8 texture. The frustum
                // margins keep all three bilinear footprints inside their planes.
                if (eye && frame->format == AV_PIX_FMT_YUV420P && !((w | h) & 1) &&
                    frame->color_range != AVCOL_RANGE_JPEG &&
                    (frame->chroma_location == AVCHROMA_LOC_LEFT ||
                     frame->chroma_location == AVCHROMA_LOC_UNSPECIFIED)) {
                    int hd = frame->colorspace == AVCOL_SPC_BT709;
                    int wide = frame->colorspace == AVCOL_SPC_BT2020_NCL;
                    out->luma[0] = hd ? .2126f : wide ? .2627f : .299f;
                    out->luma[1] = hd ? .0722f : wide ? .0593f : .114f;
                    out->height = h + h / 2;
                    out->pixels = av_malloc((size_t)w * out->height);
                    if (!out->pixels)
                        break;
                    av_image_copy_plane(out->pixels, w, frame->data[0], frame->linesize[0], w, h);
                    for (int i = 1; i <= 2; i++)
                        av_image_copy_plane(out->pixels + w*h + (i-1)*w/2, w, frame->data[i],
                                            frame->linesize[i], w/2, h/2);
                } else {
                    scale = sws_getContext(w, h, frame->format, out->width, out->height,
                                           AV_PIX_FMT_RGBA, SWS_BILINEAR, NULL, NULL, NULL);
                    if (!scale)
                        break;
                    const int *coeff = sws_getCoefficients(
                        frame->colorspace == AVCOL_SPC_BT709 ? SWS_CS_ITU709 : frame->colorspace == AVCOL_SPC_BT2020_NCL ? SWS_CS_BT2020 : SWS_CS_DEFAULT);
                    sws_setColorspaceDetails(scale, coeff, frame->color_range == AVCOL_RANGE_JPEG,
                                             coeff, 1, 0, 65536, 65536);
                    int stride[4] = {out->width * 4};
                    uint8_t *data[4] = {av_malloc((size_t)stride[0] * out->height + 64)};
                    if (!data[0])
                        break;
                    if (sws_scale(scale, (const uint8_t *const *)frame->data, frame->linesize, 0, h,
                                  data, stride) != out->height) {
                        av_free(data[0]);
                        break;
                    }
                    out->pixels = data[0];
                }
                out->open_us = opened - start;
                out->decode_us = decoded - opened;
                out->scale_us = av_gettime_relative() - decoded;
                ok++;
                break;
            }
            if (eof)
                break;
        }
    }
done:
    sws_freeContext(scale);
    av_frame_free(&frame);
    av_packet_free(&pkt);
    avcodec_free_context(&ctx);
    avformat_close_input(&fmt);
    avio_closep(&io);
    return ok;
}
