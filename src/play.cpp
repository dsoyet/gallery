#define NOMINMAX
extern "C" {
#include <libavcodec/avcodec.h>
#include "metadata.h"
#include <libavutil/time.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
}
#include <libavutil/hwcontext_d3d12va.h>
#include <wrl/client.h>
#include <future>
#include <mmsystem.h>
#include <algorithm>
#include <vector>
#include <cstdio>
using Microsoft::WRL::ComPtr;
static void check(HRESULT hr) {
    if (FAILED(hr))
        throw int(hr);
}
#include "vs.h"
#include "ps.h"
static void transition(ID3D12GraphicsCommandList *list, ID3D12Resource *r,
                       D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after) {
    D3D12_RESOURCE_BARRIER b = {};
    b.Transition = {r, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, before, after};
    list->ResourceBarrier(1, &b);
}
static void distribution(const char *name, std::vector<int64_t> &data) {
    if (data.empty())
        return;
    std::sort(data.begin(), data.end());
    auto n = data.size();
    fprintf(stderr, "%s n=%zu p50_us=%lld p95_us=%lld p99_us=%lld max_us=%lld\n",
            name, n, data[n/2], data[n*95/100], data[n*99/100], data.back());
}
struct Slot {
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12DescriptorHeap> views, rtv;
    ComPtr<ID3D12Resource> upload, rgb;
    AVFrame *held = av_frame_alloc();
    UINT64 until = 0;
    ~Slot() { av_frame_free(&held); }
};
struct Renderer {
    ID3D12Device *dev;
    ID3D12CommandQueue *queue;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> pipeline;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    Slot slots[3];
    // The retained frame can be redrawn without touching decoded pixels.
    Slot current;
    UINT64 serial = 0;
    SwsContext *scale = nullptr;
    int depth;
    uint64_t uploadBytes = 0, copyBytes = 0;
    bool copy = false;
    // Benchmark only. Resolve pipeline counters, never video pixels.
    ComPtr<ID3D12QueryHeap> query;
    ComPtr<ID3D12Resource> counters;
    ComPtr<ID3D12QueryHeap> stamps;
    static constexpr UINT samples = 32768;
    void enableStats() {
        D3D12_QUERY_HEAP_DESC q = {D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, 1};
        check(dev->CreateQueryHeap(&q, IID_PPV_ARGS(&query)));
        q = {D3D12_QUERY_HEAP_TYPE_TIMESTAMP, samples * 2};
        check(dev->CreateQueryHeap(&q, IID_PPV_ARGS(&stamps)));
        D3D12_HEAP_PROPERTIES heap = {D3D12_HEAP_TYPE_READBACK};
        D3D12_RESOURCE_DESC desc = {D3D12_RESOURCE_DIMENSION_BUFFER,
                                    0,
                                    sizeof(D3D12_QUERY_DATA_PIPELINE_STATISTICS) + samples * 16,
                                    1,
                                    1,
                                    1,
                                    DXGI_FORMAT_UNKNOWN,
                                    {1, 0},
                                    D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
        check(dev->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
                                           D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
                                           IID_PPV_ARGS(&counters)));
    }
    void reportStats() {
        check(fence->SetEventOnCompletion(serial, nullptr));
        D3D12_QUERY_DATA_PIPELINE_STATISTICS *stats = nullptr;
        check(counters->Map(0, nullptr, (void **)&stats));
        auto pixels = stats->PSInvocations;
        UINT64 freq;
        check(queue->GetTimestampFrequency(&freq));
        auto ticks = reinterpret_cast<UINT64 *>(stats + 1);
        std::vector<int64_t> gpu;
        for (UINT i = 0; i < std::min<UINT64>(serial, samples); ++i)
            gpu.push_back(av_rescale(ticks[2*i+1] - ticks[2*i], 1000000, freq));
        distribution("gpu_draw", gpu);
        counters->Unmap(0, nullptr);
        fprintf(stderr, "first_ps_invocations=%llu\n", pixels);
        if (!pixels)
            throw -24;
    }
    Renderer(ID3D12Device *d, ID3D12CommandQueue *q, int ring) : dev(d), queue(q), depth(ring) {
        if (!current.held)
            throw -1;
        check(d->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)));
        D3D12_DESCRIPTOR_RANGE range = {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2};
        D3D12_ROOT_PARAMETER p[2] = {};
        p[0].DescriptorTable = {1, &range};
        p[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        p[1].Constants = {0, 0, 24};
        D3D12_STATIC_SAMPLER_DESC s = {};
        s.Filter = D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT;
        s.AddressU = s.AddressV = s.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        s.ComparisonFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        D3D12_ROOT_SIGNATURE_DESC desc = {2, p, 1, &s};
        ComPtr<ID3DBlob> blob;
        check(D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, nullptr));
        check(d->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(),
                                     IID_PPV_ARGS(&root)));

        D3D12_GRAPHICS_PIPELINE_STATE_DESC g = {};
        g.pRootSignature = root.Get();
        g.VS = {video_vs, sizeof(video_vs)};
        g.PS = {video_ps, sizeof(video_ps)};
        g.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        g.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        g.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
        g.SampleMask = UINT_MAX;
        g.SampleDesc.Count = g.NumRenderTargets = 1;
        g.RTVFormats[0] = DXGI_FORMAT_B8G8R8A8_UNORM;
        g.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        check(d->CreateGraphicsPipelineState(&g, IID_PPV_ARGS(&pipeline)));
        for (int i = 0; i < depth; i++) {
            auto &slot = slots[i];
            if (!slot.held)
                throw -1;
            check(d->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                                            IID_PPV_ARGS(&slot.alloc)));
            D3D12_DESCRIPTOR_HEAP_DESC h = {D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2,
                                            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE};
            check(d->CreateDescriptorHeap(&h, IID_PPV_ARGS(&slot.views)));
            h = {D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1};
            check(d->CreateDescriptorHeap(&h, IID_PPV_ARGS(&slot.rtv)));
        }
    }
    ~Renderer() {
        if (serial && fence->GetCompletedValue() < serial)
            fence->SetEventOnCompletion(serial, nullptr);
        sws_freeContext(scale);
    }
    ID3D12Resource *software(Slot &slot, AVFrame *f) {
        int w = f->width, h = f->height, pitch = (w * 4 + 255) & ~255;
        uploadBytes += uint64_t(pitch) * h;
        if (!slot.rgb || slot.rgb->GetDesc().Width != w || slot.rgb->GetDesc().Height != h ||
            slot.upload->GetDesc().Width != UINT64(pitch) * h + 64) {
            D3D12_HEAP_PROPERTIES hp = {D3D12_HEAP_TYPE_UPLOAD};
            D3D12_RESOURCE_DESC desc = {D3D12_RESOURCE_DIMENSION_BUFFER,
                                        0,
                                        UINT64(pitch) * h + 64,
                                        1,
                                        1,
                                        1,
                                        DXGI_FORMAT_UNKNOWN,
                                        {1, 0},
                                        D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
            check(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc,
                                               D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
                                               IID_PPV_ARGS(slot.upload.ReleaseAndGetAddressOf())));
            hp.Type = D3D12_HEAP_TYPE_DEFAULT;
            desc = {D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0,     UINT64(w), UINT(h), 1, 1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,         {1, 0}};
            check(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc,
                                               D3D12_RESOURCE_STATE_COMMON, nullptr,
                                               IID_PPV_ARGS(slot.rgb.ReleaseAndGetAddressOf())));
        }
        scale = sws_getCachedContext(scale, w, h, (AVPixelFormat)f->format, w, h, AV_PIX_FMT_BGRA,
                                     SWS_BILINEAR, nullptr, nullptr, nullptr);
        if (!scale)
            throw -2;
        auto coeff = sws_getCoefficients(f->colorspace == AVCOL_SPC_BT709        ? SWS_CS_ITU709
                                         : f->colorspace == AVCOL_SPC_BT2020_NCL ? SWS_CS_BT2020
                                                                                 : SWS_CS_DEFAULT);
        sws_setColorspaceDetails(scale, coeff, f->color_range == AVCOL_RANGE_JPEG, coeff, 1, 0,
                                 65536, 65536);
        uint8_t *data[4] = {};
        int strides[4] = {pitch};
        check(slot.upload->Map(0, nullptr, (void **)data));
        int rows = sws_scale(scale, f->data, f->linesize, 0, h, data, strides);
        slot.upload->Unmap(0, nullptr);
        if (rows != h)
            throw -3;
        D3D12_TEXTURE_COPY_LOCATION dst = {slot.rgb.Get()},
                                    src = {slot.upload.Get(),
                                           D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT};
        src.PlacedFootprint = {0, {DXGI_FORMAT_B8G8R8A8_UNORM, UINT(w), UINT(h), 1, UINT(pitch)}};
        transition(list.Get(), dst.pResource, D3D12_RESOURCE_STATE_COMMON,
                   D3D12_RESOURCE_STATE_COPY_DEST);
        list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        transition(list.Get(), dst.pResource, D3D12_RESOURCE_STATE_COPY_DEST,
                   D3D12_RESOURCE_STATE_COMMON);
        return dst.pResource;
    }
    void draw(ID3D12Resource *target, AVFrame *f, float *k, bool redraw) {
        auto &slot = slots[serial % depth];
        // Never recycle descriptors, allocator or decoder references before GPU completion.
        if (fence->GetCompletedValue() < slot.until)
            check(fence->SetEventOnCompletion(slot.until, nullptr));
        av_frame_unref(slot.held);
        check(slot.alloc->Reset());
        if (!list)
            check(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, slot.alloc.Get(),
                                         pipeline.Get(), IID_PPV_ARGS(&list)));
        else
            check(list->Reset(slot.alloc.Get(), pipeline.Get()));
        bool hw = f->format == AV_PIX_FMT_D3D12;
        ID3D12Resource *tex;
        if (hw) {
            auto a = (AVD3D12VAFrame *)f->data[0];
            tex = a->texture;
            auto desc = tex->GetDesc();
            if (desc.DepthOrArraySize != 1 ||
                (desc.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) ||
                (desc.Format != DXGI_FORMAT_NV12 && desc.Format != DXGI_FORMAT_P010))
                throw -4;
            if (!redraw) {
                check(av_frame_ref(slot.held, f));
                check(queue->Wait(a->sync_ctx.fence, a->sync_ctx.fence_value));
            }
            if (copy) {
                if (!slot.rgb || slot.rgb->GetDesc().Width != desc.Width ||
                    slot.rgb->GetDesc().Height != desc.Height ||
                    slot.rgb->GetDesc().Format != desc.Format) {
                    desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                    D3D12_HEAP_PROPERTIES heap = {D3D12_HEAP_TYPE_DEFAULT};
                    check(dev->CreateCommittedResource(
                        &heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, nullptr,
                        IID_PPV_ARGS(slot.rgb.ReleaseAndGetAddressOf())));
                }
                auto dst = slot.rgb.Get();
                transition(list.Get(), tex, D3D12_RESOURCE_STATE_COMMON,
                           D3D12_RESOURCE_STATE_COPY_SOURCE);
                transition(list.Get(), dst, D3D12_RESOURCE_STATE_COMMON,
                           D3D12_RESOURCE_STATE_COPY_DEST);
                list->CopyResource(dst, tex);
                transition(list.Get(), tex, D3D12_RESOURCE_STATE_COPY_SOURCE,
                           D3D12_RESOURCE_STATE_COMMON);
                transition(list.Get(), dst, D3D12_RESOURCE_STATE_COPY_DEST,
                           D3D12_RESOURCE_STATE_COMMON);
                tex = dst;
                copyBytes +=
                    desc.Width * desc.Height * 3 / (desc.Format == DXGI_FORMAT_NV12 ? 2 : 1);
            }
        } else
            tex = redraw ? current.rgb.Get() : software(slot, f);
        auto td = tex->GetDesc();
        bool ten = td.Format == DXGI_FORMAT_P010, full = f->color_range == AVCOL_RANGE_JPEG;
        // An odd eye width puts the seam through a shared chroma sample.
        k[20] = (2.f + (f->width & 3)) / f->width;
        k[21] = 1.f / f->height;
        k[6] = float(f->width) / td.Width;
        k[7] = float(f->height) / td.Height;
        bool hd = f->colorspace == AVCOL_SPC_BT709;
        bool wide = f->colorspace == AVCOL_SPC_BT2020_NCL;
        k[9] = !hw ? 0 : wide ? .2627f : hd ? .2126f : .299f;
        k[10] = wide ? .0593f : hd ? .0722f : .114f;
        float unit = ten ? 256.f / 65535 : 1.f / 255;
        k[12] = full ? 0 : 16 * unit;
        k[13] = 1 / ((full ? (ten ? 255.75f : 255.f) : 219) * unit);
        k[14] = 128 * unit;
        k[15] = 1 / ((full ? (ten ? 255.75f : 255.f) : 224) * unit);
        auto handle = slot.views->GetCPUDescriptorHandleForHeapStart();
        if (query && !serial && hw) {
            ComPtr<ID3D12Device> owner;
            check(tex->GetDevice(IID_PPV_ARGS(&owner)));
            if (owner.Get() != dev)
                throw -25;
            auto decoded = ((AVD3D12VAFrame *)f->data[0])->texture;
            fprintf(stderr, "format=%d direct_srv=%d\n", int(td.Format), decoded == tex);
        }
        D3D12_SHADER_RESOURCE_VIEW_DESC view = {};
        view.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        view.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        view.Texture2D.MipLevels = 1;
        view.Format = !hw ? td.Format : ten ? DXGI_FORMAT_R16_UNORM : DXGI_FORMAT_R8_UNORM;
        dev->CreateShaderResourceView(tex, &view, handle);
        handle.ptr += dev->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        view.Texture2D.PlaneSlice = hw;
        view.Format = ten ? DXGI_FORMAT_R16G16_UNORM : DXGI_FORMAT_R8G8_UNORM;
        dev->CreateShaderResourceView(hw ? tex : nullptr, &view, handle);
        auto out = slot.rtv->GetCPUDescriptorHandleForHeapStart();
        dev->CreateRenderTargetView(target, nullptr, out);
        auto d = target->GetDesc();
        D3D12_VIEWPORT vp = {0, 0, float(d.Width), float(d.Height), 0, 1};
        D3D12_RECT rect = {0, 0, LONG(d.Width), LONG(d.Height)};
        transition(list.Get(), target, D3D12_RESOURCE_STATE_PRESENT,
                   D3D12_RESOURCE_STATE_RENDER_TARGET);
        transition(list.Get(), tex, D3D12_RESOURCE_STATE_COMMON,
                   D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        list->OMSetRenderTargets(1, &out, false, nullptr);
        list->RSSetViewports(1, &vp);
        list->RSSetScissorRects(1, &rect);
        list->SetGraphicsRootSignature(root.Get());
        auto heap = slot.views.Get();
        list->SetDescriptorHeaps(1, &heap);
        list->SetGraphicsRootDescriptorTable(0, heap->GetGPUDescriptorHandleForHeapStart());
        list->SetGraphicsRoot32BitConstants(1, 24, k, 0);
        list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        if (query && !serial)
            list->BeginQuery(query.Get(), D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0);
        if (stamps && serial < samples)
            list->EndQuery(stamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, UINT(serial * 2));
        list->DrawInstanced(3, 1, 0, 0);
        if (stamps && serial < samples) {
            list->EndQuery(stamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, UINT(serial * 2 + 1));
            list->ResolveQueryData(stamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, UINT(serial * 2), 2,
                counters.Get(), sizeof(D3D12_QUERY_DATA_PIPELINE_STATISTICS) + serial * 16);
        }
        if (query && !serial) {
            list->EndQuery(query.Get(), D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0);
            list->ResolveQueryData(query.Get(), D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0, 1,
                                   counters.Get(), 0);
        }
        transition(list.Get(), tex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                   D3D12_RESOURCE_STATE_COMMON);
        transition(list.Get(), target, D3D12_RESOURCE_STATE_RENDER_TARGET,
                   D3D12_RESOURCE_STATE_PRESENT);
        check(list->Close());
        ID3D12CommandList *cmd = list.Get();
        queue->ExecuteCommandLists(1, &cmd);
        check(queue->Signal(fence.Get(), serial + 1));
        slot.until = ++serial;
    }
};

extern "C" int gallery_take_steps(void *);
extern "C" uint64_t gallery_elapsed_seek(void *, int);
extern "C" int gallery_control(void *, int);
extern "C" ID3D12Resource *gallery_acquire(void *, float *);
extern "C" bool gallery_present_frame(void *, int, int64_t);
extern "C" int gallery_queue_video(void *, bool);
extern "C" void gallery_draw_done(void *, int, bool);
extern "C" bool gallery_await_draw(void *, bool);
extern "C" bool gallery_sample_view(void *, float *, int64_t *);

// Only this worker accesses the swap chain and renderer during VR playback.
// A single outstanding frame keeps the existing audio clock and seek semantics.
struct Projection {
    void *session, *user;
    Renderer &renderer;
    float *k;
    AVFrame *pending = nullptr;
    int64_t pending_us = 0, shown_us = 0;
    bool caption = false;
    std::future<void> worker;
    int64_t acquireMax = 0, drawMax = 0;
    std::vector<int64_t> latency, intervals;
    int64_t first = 0, last = 0;
    UINT64 videos = 0, redraws = 0;

    Projection(void *s, void *u, Renderer &r, float *settings)
        : session(s), user(u), renderer(r), k(settings) {}
    void start() {
        if (!k[8])
            return;
        worker = std::async(std::launch::async, [this] {
            try {
                while (gallery_await_draw(user, !videos))
                    draw(true);
            } catch (int error) {
                finish(error);
            } catch (...) {
                finish(-1);
            }
        });
    }
    void stop() {
        if (worker.valid()) {
            gallery_queue_video(user, true);
            worker.get();
        }
    }
    ~Projection() {
        stop();
    }
    void finish(int status) {
        // Negative errors also wake a paused producer on redraw failure.
        gallery_draw_done(user, status, videos != 0);
    }
    bool submit(AVFrame *frame, int64_t pts_us) {
        pending_us = pts_us;
        pending = frame;
        if (!worker.valid())
            return draw(false);
        int result = gallery_queue_video(user, false);
        if (result < 0)
            throw result;
        return result == 1;
    }
    bool draw(bool vr) {
        bool measure = !!renderer.query;
        auto before = measure ? av_gettime_relative() : 0;
        auto target = gallery_acquire(session, k);
        if (!target)
            throw -21;
        if (!videos) {
            ComPtr<ID3D12Device> owner;
            check(target->GetDevice(IID_PPV_ARGS(&owner)));
            if (owner.Get() != renderer.dev || target->GetDesc().Format != DXGI_FORMAT_B8G8R8A8_UNORM)
                throw -21;
        }
        auto acquired = measure ? av_gettime_relative() : 0;
        acquireMax = std::max(acquireMax, acquired - before);
        int64_t age = -1;
        bool video = !vr || gallery_sample_view(user, k + 16, &age);
        bool fresh = video;
        // A superseded seek must not swallow a simultaneous view update.
        for (;;) {
            if (fresh && videos && gallery_control(user, 0) >= 2) {
                if (age < 0 || gallery_control(user, 0) == 2) {
                    if (vr) finish(2);
                    return false;
                }
                fresh = false;
            }
            try {
                renderer.draw(target, fresh ? pending : renderer.current.held, k, !fresh);
            } catch (...) {
                gallery_present_frame(session, 0, 0);
                throw;
            }
            if (!fresh || !videos || gallery_control(user, 0) < 2) break;
        }
        if (fresh) shown_us = pending_us;
        caption = gallery_present_frame(session, fresh ? 1 : 2, shown_us);
        if (measure) {
            auto now = av_gettime_relative();
            drawMax = std::max(drawMax, now - acquired);
            if (age >= 0) {
                latency.push_back(age + now - acquired);
                if (last) intervals.push_back(now - last);
                else first = now;
                last = now;
            }
        }
        if (fresh) {
            if (vr || (caption && pending->format != AV_PIX_FMT_D3D12)) {
                // Queue order protects all previous redraws until this slot retires.
                auto &slot = renderer.slots[(renderer.serial - 1) % renderer.depth];
                if (pending->format != AV_PIX_FMT_D3D12) {
                    check(av_frame_ref(slot.held, pending));
                    std::swap(renderer.current.rgb, slot.rgb);
                }
                std::swap(renderer.current.held, slot.held);
            }
            ++videos;
        } else {
            ++redraws;
        }
        if (vr && video) finish(fresh ? 1 : 2);
        return fresh;
    }
    // Look keeps the last presented frame on natural end. Remove a visible
    // caption before returning the Surface, after joining the VR worker.
    void clearCaption() {
        if (!caption || gallery_control(user, 0) != 0)
            return;
        auto target = gallery_acquire(session, k);
        if (!target)
            return;
        if (!k[8]) {
            // Flat hardware playback already retains this frame in the ring.
            // Transfer the reference before draw recycles a depth-one slot.
            auto &slot = renderer.slots[(renderer.serial - 1) % renderer.depth];
            if (slot.held->format == AV_PIX_FMT_D3D12)
                std::swap(renderer.current.held, slot.held);
        }
        try {
            renderer.draw(target, renderer.current.held, k, true);
        } catch (...) {
            gallery_present_frame(session, 0, 0);
            throw;
        }
        gallery_present_frame(session, 3, shown_us);
    }
    void report() {
        fprintf(stderr, "video=%llu redraw=%llu view_fps=%.3f peak_acquire_us=%lld peak_draw_us=%lld\n",
                videos, redraws, intervals.size()*1e6/std::max<int64_t>(1,last-first),
                acquireMax, drawMax);
        distribution("input_present", latency);
        distribution("view_interval", intervals);
    }
};
static int interrupt(void *p) { return gallery_control(p, 0) == 2; }
static int deny(AVFormatContext *, AVIOContext **, const char *, int, AVDictionary **) {
    return AVERROR(EACCES);
}
static AVPixelFormat gpu_format(AVCodecContext *, const AVPixelFormat *p) {
    for (; *p != AV_PIX_FMT_NONE; p++)
        if (*p == AV_PIX_FMT_D3D12)
            return *p;
    return AV_PIX_FMT_NONE;
}
struct Reader {
    AVFormatContext *fmt = avformat_alloc_context();
    AVCodecContext *ctx = nullptr;
    AVFrame *frame = av_frame_alloc();
    AVPacket *pkt = av_packet_alloc();
    AVStream *stream = nullptr;
    AVIOContext *io = nullptr;
    int64_t pts = 0, readTime = 0;
    bool measure = false;
    ~Reader() {
        av_frame_free(&frame);
        av_packet_free(&pkt);
        avcodec_free_context(&ctx);
        avformat_close_input(&fmt);
        avio_closep(&io);
    }
    void open(const char *path, void *user, AVMediaType type, ID3D12Device *dev = nullptr) {
        if (!fmt || !frame || !pkt)
            throw -1;
        fmt->interrupt_callback = {interrupt, user};
        fmt->io_open = deny;
        fmt->max_streams = 128;
        fmt->probesize = 4194304;
        fmt->max_analyze_duration = 1000000;
        check(avio_open2(&io, path, AVIO_FLAG_READ, &fmt->interrupt_callback, nullptr));
        fmt->pb = io;
        check(avformat_open_input(&fmt, path, nullptr, nullptr));
        if (!fmt->nb_streams || !strstr(fmt->iformat->name, "mov"))
            avformat_find_stream_info(fmt, nullptr);
        const AVCodec *codec = nullptr;
        int i = av_find_best_stream(fmt, type, -1, -1, &codec, 0);
        check(i);
        stream = fmt->streams[i];
        for (unsigned j = 0; j < fmt->nb_streams; j++)
            if (j != i)
                fmt->streams[j]->discard = AVDISCARD_ALL;
        if (dev && stream->codecpar->codec_id == AV_CODEC_ID_AV1)
            codec = avcodec_find_decoder_by_name("av1");
        if (!codec || !(ctx = avcodec_alloc_context3(codec)))
            throw -1;
        check(avcodec_parameters_to_context(ctx, stream->codecpar));
        ctx->pkt_timebase = stream->time_base;
        ctx->thread_count = dev || type == AVMEDIA_TYPE_AUDIO ? 1 : 4;
        ctx->max_pixels = 8192LL * 4320;
        if (dev) {
            ctx->hw_device_ctx = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D12VA);
            if (!ctx->hw_device_ctx)
                throw -1;
            auto hw = (AVHWDeviceContext *)ctx->hw_device_ctx->data;
            dev->AddRef();
            ((AVD3D12VADeviceContext *)hw->hwctx)->device = dev;
            check(av_hwdevice_ctx_init(ctx->hw_device_ctx));
            ctx->get_format = gpu_format;
            ctx->extra_hw_frames = 2;
        }
        check(avcodec_open2(ctx, codec, nullptr));
    }
    bool seek(int64_t ts, int flags = AVSEEK_FLAG_BACKWARD) {
        if (ts != AV_NOPTS_VALUE &&
            av_seek_frame(fmt, stream->index, ts, flags) >= 0) {
            avcodec_flush_buffers(ctx);
            av_frame_unref(frame);
            av_packet_unref(pkt);
            pts = av_rescale_q(ts, stream->time_base, AV_TIME_BASE_Q);
            return true;
        }
        return false;
    }
    bool next(void *seekUser = nullptr) {
        // Sparse indexes may land before the first usable sync packet.
        // Bound demux work and never feed an arbitrary delta frame after flush.
        int skip = seekUser ? 4096 : 0;
        for (;;) {
            if (seekUser && gallery_control(seekUser, 0) >= 2)
                return false;
            int status = avcodec_receive_frame(ctx, frame);
            if (status == 0) {
                auto ts = frame->best_effort_timestamp;
                if (ts != AV_NOPTS_VALUE)
                    pts = av_rescale_q(ts, stream->time_base, AV_TIME_BASE_Q);
                else if (frame->duration > 0)
                    pts += av_rescale_q(frame->duration, stream->time_base, AV_TIME_BASE_Q);
                else if (frame->nb_samples && frame->sample_rate > 0)
                    pts += av_rescale(frame->nb_samples, 1000000, frame->sample_rate);
                else
                    pts += stream->avg_frame_rate.num > 0
                               ? av_rescale_q(1, av_inv_q(stream->avg_frame_rate), AV_TIME_BASE_Q)
                               : 33333;
                return true;
            }
            if (status == AVERROR_EOF)
                return false;
            if (status != AVERROR(EAGAIN))
                throw status;
            auto beforeRead = measure ? av_gettime_relative() : 0;
            do {
                av_packet_unref(pkt);
                status = av_read_frame(fmt, pkt);
            } while (status >= 0 && pkt->stream_index != stream->index);
            if (measure)
                readTime += av_gettime_relative() - beforeRead;
            if (status < 0 && status != AVERROR_EOF)
                throw status;
            if (skip && status >= 0 && !(pkt->flags & AV_PKT_FLAG_KEY)) {
                if (!--skip)
                    return false;
                continue;
            }
            skip = 0;
            check(avcodec_send_packet(ctx, status < 0 ? nullptr : pkt));
        }
    }
};
struct Timer {
    HANDLE handle = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                           TIMER_MODIFY_STATE | SYNCHRONIZE);
    ~Timer() {
        if (handle)
            CloseHandle(handle);
    }
    void sleep(void *user, int64_t remaining) {
        LARGE_INTEGER t;
        t.QuadPart = -10 * std::min<int64_t>(remaining, 16000);
        if (handle && SetWaitableTimer(handle, &t, 0, nullptr, nullptr, FALSE))
            WaitForSingleObject(handle, 50);
        else
            gallery_control(user, int(-t.QuadPart / 10));
    }
};
struct Audio {
    Reader r;
    HWAVEOUT wave = nullptr;
    SwrContext *swr = nullptr;
    struct Block {
        WAVEHDR hdr = {};
        std::vector<int> data;
    };
    Block blocks[16];
    int index = 0;
    int64_t queued = 0, start = 0, last = 0;
    bool eof = false, drained = false;
    ~Audio() {
        close();
        swr_free(&swr);
    }
    void close() {
        if (!wave)
            return;
        waveOutReset(wave);
        for (auto &b : blocks)
            if (b.hdr.dwFlags & WHDR_PREPARED)
                waveOutUnprepareHeader(wave, &b.hdr, sizeof(b.hdr));
        waveOutClose(wave);
        wave = nullptr;
    }
    void init(const char *path, void *user, int64_t origin) {
        auto endpoint = std::async(std::launch::async, [this] {
            WAVEFORMATEX wf = {WAVE_FORMAT_PCM, 2, 48000, 192000, 4, 16, 0};
            if (waveOutOpen(&wave, WAVE_MAPPER, &wf, 0, 0, CALLBACK_NULL))
                throw -10;
            waveOutPause(wave);
        });
        r.open(path, user, AVMEDIA_TYPE_AUDIO);
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        check(swr_alloc_set_opts2(&swr, &stereo, AV_SAMPLE_FMT_S16, 48000, &r.ctx->ch_layout,
                                  r.ctx->sample_fmt, r.ctx->sample_rate, 0, nullptr));
        endpoint.get();
        restart(origin);
    }
    void restart(int64_t origin) {
        bool resetting = swr_is_initialized(swr) != 0;
        start = origin;
        queued = last = index = 0;
        eof = drained = false;
        swr_close(swr);
        // Decode a short preroll for codecs with overlapping audio frames.
        auto from = av_rescale_q(av_sat_sub64(origin, 100000), AV_TIME_BASE_Q, r.stream->time_base);
        if (r.stream->start_time != AV_NOPTS_VALUE)
            from = std::max(from, r.stream->start_time);
        if (!r.seek(from) && resetting)
            throw -16;
        check(swr_init(swr));
        fill();
    }
    int64_t samples() {
        MMTIME t = {};
        t.wType = TIME_SAMPLES;
        if (waveOutGetPosition(wave, &t, sizeof(t)))
            throw -11;
        return t.wType == TIME_BYTES ? t.u.cb / 4 : t.wType == TIME_MS ? t.u.ms * 48LL : t.u.sample;
    }
    void fill() {
        while (!eof && queued - last < 7200) {
            auto &b = blocks[index];
            auto &h = b.hdr;
            if (h.dwFlags & WHDR_PREPARED) {
                if (!(h.dwFlags & WHDR_DONE))
                    break;
                if (waveOutUnprepareHeader(wave, &h, sizeof(h)))
                    throw -12;
                h = {};
            }
            if (!r.next()) {
                eof = true;
                break;
            }
            auto f = r.frame;
            int64_t delta =
                av_sat_sub64(av_rescale(av_sat_sub64(r.pts, start), 48000, 1000000), queued);
            if (delta == INT64_MIN)
                throw -15;
            if (std::abs(delta) < 96 && queued)
                delta = 0;
            int pad = int(std::clamp<int64_t>(delta, 0, 480000));
            int cap = swr_get_out_samples(swr, f->nb_samples);
            if (cap <= 0 || cap > 480000)
                throw -13;
            b.data.assign(cap + pad, 0);
            auto dst = (uint8_t *)(b.data.data() + pad);
            int n = swr_convert(swr, &dst, cap, (const uint8_t **)f->extended_data, f->nb_samples);
            check(n);
            int skip = int(std::clamp<int64_t>(-delta, 0, n));
            n += pad - skip;
            if (!n)
                continue;
            h.lpData = (char *)(b.data.data() + skip);
            h.dwBufferLength = n * 4;
            if (waveOutPrepareHeader(wave, &h, sizeof(h)) || waveOutWrite(wave, &h, sizeof(h)))
                throw -14;
            queued += n;
            index = (index + 1) % 16;
        }
    }
};
extern "C" void gallery_configure(void *, void *, float *, float, float, int, int, int64_t);
extern "C" void gallery_position(void *, int64_t);

extern "C" int gallery_play(void *session, void *user, const char *path, ID3D12Device *dev,
                    ID3D12CommandQueue *queue, int64_t ts, int64_t audioOrigin, bool exact, float *k, int limit,
                    int ring, int soft, int copy) {
    auto begin = av_gettime_relative();
    try {
        Audio audio;
        std::future<void> prepare;
        if (audioOrigin != AV_NOPTS_VALUE) {
            auto start = audioOrigin;
            prepare = std::async(std::launch::async, [&, start] {
                try {
                    audio.init(path, user, start);
                } catch (...) {
                    audio.close();
                }
            });
        }
        Reader v;
        v.open(path, user, AVMEDIA_TYPE_VIDEO, soft ? nullptr : dev);
        auto tb = v.stream->time_base;
        auto start = v.stream->start_time == AV_NOPTS_VALUE
                         ? (v.fmt->start_time == AV_NOPTS_VALUE ? 0 : v.fmt->start_time)
                         : av_rescale_q(v.stream->start_time, tb, AV_TIME_BASE_Q);
        auto length = v.stream->duration > 0
                          ? av_rescale_q(v.stream->duration, tb, AV_TIME_BASE_Q)
                          : v.fmt->duration;
        if (!exact)
            ts = av_rescale_q(av_sat_add64(start, ts), AV_TIME_BASE_Q, tb);
        auto opened = av_gettime_relative();
        // Some indexes seek by DTS, so a reordered sync frame can land
        // after the requested PTS. Retry from an earlier keyframe in that case.
        auto locate = [&](int64_t from) {
            v.seek(from);
            while (v.next()) {
                if (interrupt(user))
                    throw AVERROR_EXIT;
                auto pts = v.frame->best_effort_timestamp;
                if (ts == AV_NOPTS_VALUE || pts == ts || (!exact && (pts >= ts || pts == AV_NOPTS_VALUE)))
                    return true;
                if (pts != AV_NOPTS_VALUE && pts > ts)
                    return false;
            }
            return false;
        };
        if (!locate(ts)) {
            auto earlier = av_sat_sub64(ts, av_rescale_q(2, AVRational{1, 1}, v.stream->time_base));
            if (ts == AV_NOPTS_VALUE || !locate(earlier))
                throw -20;
        }
        if (!soft && v.frame->format != AV_PIX_FMT_D3D12)
            throw -22;
        float aspect = 1, angle = 0;
        int mirror = 0;
        gallery_geometry(v.fmt, v.stream, v.frame, &aspect, &angle, &mirror);
        gallery_configure(session, user, k, aspect, angle, mirror, gallery_eye(v.frame, v.stream), length);
        auto decoded = av_gettime_relative();
        Renderer renderer(dev, queue, ring);
        renderer.copy = copy != 0;
        if (limit)
            renderer.enableStats();
        Projection projection(session, user, renderer, k);
        projection.start();
        UINT64 submitted = 0;
        auto origin = v.pts;
        int64_t base = 0, previous = 0, peak = 0;
        int drops = 0, repeated = 0;
        int64_t lastPts = INT64_MIN, first = 0;
        std::vector<int64_t> sync;
        std::vector<int64_t> intervals;
        int64_t readMax = 0, decodeMax = 0, audioMax = 0;
        v.measure = limit != 0;
        auto nextFrame = [&] {
            if (!limit)
                return v.next();
            auto start = av_gettime_relative();
            v.readTime = 0;
            auto ok = v.next();
            readMax = std::max(readMax, v.readTime);
            decodeMax = std::max(decodeMax, av_gettime_relative() - start - v.readTime);
            return ok;
        };
        int64_t positionMax = 0, refillMax = 0;
        Timer timer;
        int64_t endTime = 0;
        auto wait = [&](int64_t due) {
            for (;;) {
                int state = gallery_control(user, 0);
                if (state >= 2)
                    return false;
                if (state == 1) {
                    auto pause = av_gettime_relative();
                    if (audio.wave)
                        waveOutPause(audio.wave);
                    gallery_control(user, -1);
                    base += av_gettime_relative() - pause;
                    if (audio.wave && gallery_control(user, 0) == 0)
                        waveOutRestart(audio.wave);
                    continue;
                }
                auto now = av_gettime_relative();
                if (audio.wave && !audio.drained) {
                    try {
                        audio.last = audio.samples();
                        // waveOut may wake a suspended endpoint after a long hold.
                        // Pair its sample position with the time the query returned.
                        auto position = av_gettime_relative();
                        audio.fill();
                        if (limit) {
                            auto filled = av_gettime_relative();
                            positionMax = std::max(positionMax, position - now);
                            refillMax = std::max(refillMax, filled - position);
                            audioMax = std::max(audioMax, filled - now);
                        }
                        now = position;
                        // Position is quantized by the endpoint period. Interpolate between
                        // observations, trim drift gradually and relock immediately after stalls.
                        auto error = now - base - av_rescale(audio.last, 1000000, 48000);
                        base += std::abs(error) > 30000 ? error : error / 16;
                        audio.drained = audio.eof && audio.last >= audio.queued;
                    } catch (int) {
                        audio.close();
                    }
                }
                auto remaining = due - (now - base);
                if (remaining <= 0) {
                    peak = std::max<int64_t>(peak, -remaining);
                    return true;
                }
                timer.sleep(user, remaining);
            }
        };
        auto end = length > 0 ? av_sat_add64(start, length - 1) : INT64_MAX;
        auto logical = origin;
        bool seeking = false;
        int64_t seekTime = 0, decodeTime = 0;
        bool resumed = false;
        for (;;) {
            if (interrupt(user))
                break;
            bool sparse = false;
            bool jump = submitted && gallery_control(user, 0) == 3;
            if (jump) {
                if (!seeking && audio.wave)
                    waveOutPause(audio.wave);
                seeking = true;
                auto steps = gallery_take_steps(user);
                logical = std::clamp(av_sat_add64(logical, steps * 60000000LL), start, end);
                auto beginSeek = limit ? av_gettime_relative() : 0;
                auto tick = av_rescale_q(logical, AV_TIME_BASE_Q, tb);
                v.readTime = 0;
                // Let the demuxer translate presentation time to its index (often DTS).
                // Require a decoder-confirmed access point, never just an I picture.
                auto land = [&](int flags) {
                    if (!v.seek(tick, flags))
                        return false;
                    if (limit)
                        seekTime = av_gettime_relative() - beginSeek - v.readTime;
                    try {
                        return v.next(user) && (v.frame->flags & AV_FRAME_FLAG_KEY) &&
                               !(v.frame->flags & AV_FRAME_FLAG_CORRUPT);
                    } catch (int error) {
                        if (error != AVERROR_INVALIDDATA)
                            throw;
                        return false;
                    }
                };
                // Index timestamps are hints only. Prefer the closer side and
                // force progress across a GOP longer than one step.
                auto left = avformat_index_get_entry_from_timestamp(
                    v.stream, tick, AVSEEK_FLAG_BACKWARD);
                // Borrowed entries expire at the next stream API call.
                auto behind = left ? av_sat_sub64(tick, left->timestamp) : INT64_MAX;
                auto right = avformat_index_get_entry_from_timestamp(v.stream, tick, 0);
                auto ahead = right ? av_sat_sub64(right->timestamp, tick) : INT64_MAX;
                sparse = behind != INT64_MAX && ahead != INT64_MAX &&
                         av_sat_add64(behind, ahead) > 60000000;
                bool forward = ahead < behind;
                bool ok = land(forward ? 0 : AVSEEK_FLAG_BACKWARD);
                if (gallery_control(user, 0) >= 2)
                    continue;
                if (!ok || (steps > 0 && v.pts <= lastPts && logical > lastPts) ||
                    (steps < 0 && v.pts >= lastPts && logical < lastPts)) {
                    // A GOP can exceed the step. Try the following sync sample.
                    ok = land(forward ? AVSEEK_FLAG_BACKWARD : 0);
                    if (!ok && gallery_control(user, 0) < 2)
                        ok = land(AVSEEK_FLAG_BACKWARD);
                }
                if (gallery_control(user, 0) >= 2)
                    continue;
                if (!ok) {
                    tick = av_rescale_q(lastPts, AV_TIME_BASE_Q, tb);
                    if (!land(AVSEEK_FLAG_BACKWARD)) {
                        if (gallery_control(user, 0) >= 2)
                            continue;
                        break;
                    }
                }
                if (limit)
                    decodeTime = av_gettime_relative() - beginSeek - seekTime - v.readTime;
                origin = v.pts;
                endTime = 0;
            } else if (submitted) {
                if (!nextFrame()) {
                    if (endTime > 0 && !wait(endTime) && gallery_control(user, 0) == 3)
                        continue;
                    break;
                }
            }
            auto due = av_sat_sub64(v.pts, origin);
            if (due < -60000000 || due > av_sat_add64(endTime, 60000000))
                throw -23;
            endTime = av_sat_add64(
                due, av_rescale_q(v.frame->duration, v.stream->time_base, AV_TIME_BASE_Q));
            if (submitted && !jump) {
                if (!wait(due))
                    continue;
                if (av_gettime_relative() - base - due > 50000) {
                    drops++;
                    continue;
                }
            } else if (interrupt(user))
                return 0;
            if (submitted && gallery_control(user, 0) >= 2)
                continue;
            auto before = limit ? av_gettime_relative() : 0;
            if (!projection.submit(v.frame, av_sat_sub64(v.pts, start)))
                continue;
            gallery_position(user, av_sat_sub64(v.pts, start));
            ++submitted;
            auto now = av_gettime_relative();
            if (lastPts == v.pts)
                repeated++;
            lastPts = v.pts;
            if (jump) {
                if (limit)
                    fprintf(stderr, "jump_us=%llu error_us=%lld seek_us=%lld read_us=%lld "
                                    "decode_us=%lld draw_us=%lld pts_us=%lld\n",
                            gallery_elapsed_seek(user, 0), av_sat_sub64(origin, logical), seekTime, v.readTime,
                            decodeTime, now - before, origin);
                if (sparse || av_sat_sub64(origin, logical) >= 30000000 ||
                    av_sat_sub64(logical, origin) >= 30000000)
                    logical = origin;
                if (gallery_control(user, -1) != 0)
                    continue;
                if (audio.wave) {
                    try {
                        waveOutReset(audio.wave);
                        waveOutPause(audio.wave);
                        audio.restart(origin);
                    } catch (int) {
                        audio.close();
                    }
                }
                base = av_gettime_relative();
                if (gallery_control(user, 0) == 0 && audio.wave)
                    waveOutRestart(audio.wave);
                seeking = false;
                resumed = true;
                if (limit) {
                    sync.clear();
                    fprintf(stderr, "drops_before_resume=%d\n", drops);
                    fprintf(stderr, "resume_us=%llu audio=%d\n", gallery_elapsed_seek(user, 1), !!audio.wave);
                }
            }
            if (!jump && resumed) {
                if (limit)
                    fprintf(stderr, "resume_frame_us=%llu\n", gallery_elapsed_seek(user, 1));
                resumed = false;
            }
            logical = v.pts;
            if (limit && !jump && submitted > 1 && audio.wave && !audio.drained)
                sync.push_back(std::abs(due - av_rescale(audio.samples(), 1000000, 48000)));
            if (submitted == 1) {
                first = now;
                if (prepare.valid())
                    prepare.get();
                else if (av_find_best_stream(v.fmt, AVMEDIA_TYPE_AUDIO, -1, -1, nullptr, 0) >= 0) {
                    try {
                        audio.init(path, user, origin);
                    } catch (int) {
                        audio.close();
                    }
                }
                base = av_gettime_relative();
                if (limit)
                    fprintf(stderr,
                            "open_us=%lld seek_decode_us=%lld render_us=%lld audio_wait_us=%lld\n",
                            opened - begin, decoded - opened, now - decoded, base - now);
                if (audio.wave && gallery_control(user, 0) == 0)
                    waveOutRestart(audio.wave);
                if (limit)
                    fprintf(stderr,
                            "first_us=%lld pts_error_ticks=%lld hw=%d audio=%d fps=%.3f size=%dx%d "
                            "ring=%d\n",
                            now - begin, av_sat_sub64(v.frame->best_effort_timestamp, ts),
                            v.frame->format == AV_PIX_FMT_D3D12, !!audio.wave,
                            av_q2d(v.stream->avg_frame_rate), v.frame->width, v.frame->height,
                            ring);
            } else if (limit && !jump)
                intervals.push_back(now - previous);
            previous = now;
            if (limit > 0 && submitted >= limit)
                break;
        }
        projection.stop();
        projection.clearCaption();
        if (limit) {
            projection.report();
            renderer.reportStats();
            fprintf(stderr, "peak_position_us=%lld peak_refill_us=%lld\n", positionMax, refillMax);
            fprintf(stderr,
                    "peak_read_us=%lld peak_decode_us=%lld peak_audio_us=%lld\n",
                    readMax, decodeMax, audioMax);
            check(dev->GetDeviceRemovedReason());
            std::sort(sync.begin(), sync.end());
            fprintf(
                stderr,
                "repeat=%d av_p95_us=%lld upload_bytes=%llu gpu_copy_bytes=%llu submit_fps=%.3f\n",
                repeated, sync.empty() ? -1LL : sync[sync.size() * 95 / 100], renderer.uploadBytes,
                renderer.copyBytes,
                (submitted - 1) * 1e6 / std::max<int64_t>(1, previous - first));
            std::sort(intervals.begin(), intervals.end());
            auto pct = [&](int p) {
                return intervals.empty() ? 0 : intervals[intervals.size() * p / 100];
            };
            fprintf(stderr,
                    "submitted=%llu drops=%d p50=%lld p95=%lld p99=%lld max_late_us=%lld "
                    "wall_us=%lld\n",
                    submitted, drops, pct(50), pct(95), pct(99), peak,
                    av_gettime_relative() - begin);
        }
        return 0;
    } catch (int error) {
        if (limit)
            fprintf(stderr, "play error=%d\n", error);
        return error;
    } catch (...) {
        return -1;
    }
}
