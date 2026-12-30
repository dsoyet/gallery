# Gallery

Windows x64, Rust stable (MSVC), MSVC + Windows SDK (including fxc.exe), Task and PowerShell 7.
Run in a developer PowerShell. With portable MSVC, activate it first.

```powershell
$root = msvc get-path
. "$root\activate.ps1"
task build
task test
task run -- D:\Videos --grid 3x3 --animated
task run -- D:\Videos --animated --interval 1.5
task bench -- D:\Videos -Repeat 3
```

The first build downloads the pinned Gyan FFmpeg 9.1 shared build into
`target/` and checks its SHA-256. Task stages the five runtime DLLs beside
the release executable. No FFmpeg PATH changes are needed.

```powershell
.\target\release\gallery.exe D:\Videos
```

Use a vertical drag, the wheel or Page Up/Down. Hold ↑/← for previous
pages or ↓/→ for next pages. Click a loaded thumbnail to fill the screen.
Press Space in the preview to play from the displayed sample. Space pauses
or resumes. During playback or pause, ←/→ jumps about 60 seconds to a
random access frame. Hold to repeat every 150 ms with audio muted. Release
to continue from the displayed frame or stay paused. Q stops playback and restores the preview, as does end of video.
Q in preview returns to the same grid page. Esc exits.
Animated previews cycle through ten samples per video. The default interval
is three seconds. `--interval` accepts positive seconds, including fractions.
The first image appears as soon as it is ready.
VR180 SBS previews show a forward-facing perspective of the left eye.
During VR playback, hold the left mouse button and drag right or down to
look right or down. Scroll up to zoom in and down to zoom out. Each wheel
step changes vertical FOV by 5° within 30°–120°. Drag sensitivity is
0.002 radians per logical pixel. Pause and seeking preserve the view and
allow changes. Each new playback starts facing forward at 1.465 radians.
Directions outside the recorded hemisphere appear black.
Without stereo or projection metadata, a width/height ratio strictly
between 1.8 and 2.2 triggers projection.
The FFmpeg build includes GPL components. See its bundled LICENSE and
README.txt before redistribution. No FFmpeg binaries are tracked here.

## Windows playback library

The root package builds both the CLI and the library. A host can use
`gallery = { git = "https://github.com/dsoyet/gallery" }`. Disable the default
`app` feature to skip the CLI dependencies, WGSL and thumbnail extractor.
Use the same wgpu major version throughout the host.

```toml
[dependencies]
gallery = { git = "https://github.com/dsoyet/gallery", default-features = false }
wgpu = { version = "31", default-features = false, features = ["std", "dx12"] }
```

To pin the library, add `rev = "<full commit SHA>"` inside the gallery table.
The [standalone host](example) has its own Cargo workspace and uses the Git
dependency. Copy that directory anywhere. From the copy, in an x64 MSVC
developer PowerShell with Windows SDK `fxc.exe` on PATH, run the following.
Use the extracted [Gyan FFmpeg 9.1 shared SDK](https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-full_build-shared.7z)
with `include`, `lib` (MSVC import libraries) and `bin` from the same archive.
The SHA-256 is in Taskfile.yml. The build script compiles HLSL from the
package into Cargo's OUT_DIR and downloads nothing.

```powershell
$env:FFMPEG_DIR = 'D:\SDK\ffmpeg-9.1-full_build-shared'
cargo build --release
foreach ($dll in 'avcodec-63','avformat-63','avutil-61','swscale-10','swresample-7') {
    Copy-Item "$env:FFMPEG_DIR\bin\$dll.dll" target\release -Force
}
.\target\release\gallery-host.exe D:\Videos\sample.mp4
```

Deploy those DLLs beside the final executable, adjusting the destination for
custom target directories. The example accepts Space, arrows, left drag,
wheel and Escape.

```rust
use gallery::{Player, Projection, Start};
use std::time::Duration;

// surface is an Arc<wgpu::Surface<'static>> configured for Bgra8Unorm.
let player = Player::open(path, Start::At(Duration::from_secs(12)),
    Projection::Auto, &device, &queue, surface.clone(),
    move |state| { let _ = proxy.send_event(state); })?;
// Keep player in the host until completion.
```

- Supply the DX12 device and queue used to configure the surface, with no
  outstanding frame. Fifo and a maximum frame latency of one match Gallery.
  The player retains the handles and owns full-window acquisition and Present.
  Keep the window alive. On resize or close, call `stop()` and wait for the
  completion event before reconfiguring, drawing again or destroying the window.
- Opening starts playback on a worker. `Start::At` uses relative media time
  (microsecond precision). `Start::Frame` accepts exact video stream PTS ticks
  and an optional absolute audio origin in microseconds. `position()` reports
  the last submitted frame, `duration()` the stream or container duration.
  Both return optional durations. Missing timing information can limit accuracy.
- `state()` reports playback intent during startup. `set_paused(true/false)`
  pauses/resumes. `seek(-1)` or `seek(1)` requests a keyframe about 60 seconds
  away. Pending steps accumulate in one slot. For Gallery-style holds use
  `hold(direction, down)` and drive `repeat(now)` at its returned deadline.
- Centered cover is automatic. Select `Auto`, `Flat`, `Vr180Left` or
  `Vr180Right` at open. For SBS use `set_view(yaw, pitch, vertical_fov)`
  in radians or `drag(down)` and `motion(dx, dy, wheel_steps)`. A dedicated
  VR worker can redraw the retained decoder surface while paused.
- Setup errors return immediately. After a successful open, the completion
  callback runs once on the playback worker after resource cleanup with
  `State::Ended`, `Stopped` or `Failed(code)`. Forward it to the UI thread.
  Stop and Drop request cancellation asynchronously.

## Thumbnail rendering

Windows overlaps extraction with device startup. It packs cropped limited-range
8-bit 4:2:0 eye planes into an R8 texture when possible. Other formats use
FFmpeg color conversion. The projection pass writes the physical cell directly
for unrotated VR. Ordinary covers keep enough pixels for the rotated crop.
Preview upgrades reuse the sampling slot and must match its decoded PTS.
Benchmark builds report texture extents, input bytes and asynchronous GPU
projection timestamps when supported.

### Windows thumbnail cache

Gallery and Look keep separate GPU caches. Each starts with a 2 GiB soft
budget and samples the actual DX12 adapter's local and nonlocal DXGI
segments on a worker. System memory, queued uploads and resources awaiting
GPU completion count toward pressure. When headroom permits, thumbnails
survive page changes. Under pressure, the current page and imminent
rotation take precedence over distant animation samples.

Both programs share the persistent cache under
`$env:XDG_CACHE_HOME\gallery\thumbnails`, falling back to
`$env:LOCALAPPDATA\gallery\thumbnails`. The initial 32 GiB soft budget
reserves no disk space. The writer adjusts it with available space.
Thumbnails may reveal the contents of media you opened. Run
`gallery.exe --clear-thumbnail-cache` or `look.exe --clear-thumbnail-cache`
to clear the shared thumbnail files. Close both viewers first to prevent
new thumbnail writes during cleanup. Original media stays untouched.

Versioned file identity, sampling policy, dimensions and rendering settings
control reuse. Each saved sample retains the actual video timestamp,
audio origin, eye order and rotation. An adequately sized compatible entry
can serve a smaller cell. Ordinary video samples use the existing scaled
RGBA output. For VR180 the renderer reads back only the finished projection.
Restoring it skips FFmpeg and the projection shader. D3D12VA playback
continues to sample the decoder's textures directly.

For a repeatable resolution check on an NVENC host, run
`task fixture:detail` and open `target/detail`. The 8192×4096 HEVC frame
contains alternating five-pixel vertical bars in the left eye and a uniform
right eye. Compare the center 200 physical pixels of the first tile with
the expected square wave. For each pixel center at horizontal offset x
from the tile center, the source coordinate is
`4096 * (0.5 + atan(2 * x * tan(1.465 / 2) / H) / pi)`, where H is the
larger of tile height and 9/16 of tile width. Values modulo ten below
five are bright. Correlation with the expected polarity rejects false
detail from aliasing. Use the actual tile boundaries on each device.

## Benchmark

Choose a directory with at least 18 videos. The release benchmark runs
both grid sizes in static and animated modes. Each run starts a new process
with an empty GPU cache. Set `XDG_CACHE_HOME` to an empty temporary
directory for a cold disk cache. Reuse it for a warm restart. Windows file
caching is left intact.
`loader_ms` estimates launch to Rust entry. Add it to `first_ms` and
`page_ms` for launch-to-present times. These measure CPU submission through
present, excluding compositor and panel latency. Failed slots count as
resolved and are reported separately.

`warm_ms` includes initialization, the visible previews and the next
page's static frames. Throughput divides uploaded frames by this full time.
`hit_us` times a cached turn through present. Drag percentiles measure
consecutive presents during synthetic continuous movement between the first
two pages. The benchmark then advances 30 times at intervals of at least
15 ms, wrapping to the start. `rapid_page_ms` measures the final visible
page from the last request. `settle_ms` includes remaining preview and
prefetch work. Stage means cover uploaded frames. CPU is normalized across
logical processors. Windows GPU 3D usage and dedicated memory are sampled
approximately every 200 ms. Ignore GPU fields when there are no samples.

Set `$env:DRAG_MS` (default 2000) and `$env:RAPID_STEPS` (default 30)
for longer trials. The benchmark task restores the normal release build.

## Playback

The selected sample stores the decoded frame timestamp in video stream ticks.
One worker owns the surface during playback. For VR, a dedicated thread
waits for either a due frame or a view change. The decoder lends one frame
until the render thread acknowledges it. Input coalesces while waiting for
the FIFO swap chain. After acquisition the renderer reads the latest angles
and FOV into D3D12 root constants. The vertex shader rotates unnormalized
rays, then the pixel shader maps them to the selected hemisphere and clamps
both plane filters within the eye. Redraws reuse the presented frame without
waiting on the decoder. On replacement, the old frame moves to the new
draw's fence slot. With no input, paused playback blocks. FFmpeg D3D12VA uses the
wgpu DX12 device. The graphics queue waits for the video fence, samples
the NV12 or P010 planes directly and renders to the existing BGRA back buffer.
The draw restores both resources to COMMON/PRESENT. Each in-flight slot
retains its AVFrame until its graphics fence completes. The shader handles
SDR range, matrix, cover, orientation and VR180 projection in a single draw.
Unsupported hardware starts a software decoder with BGRA conversion and
upload. Audio uses 48 kHz stereo PCM and the Windows waveOut sample cursor.
Without an audio endpoint or audio stream, playback uses a monotonic clock.

Use a directory containing one video for comparable trials. With several
videos, cycles rotate through the first grid page. Use a developer PowerShell.

```powershell
task decode FILE=D:\Videos\example.mp4 START=100
task playback FRAMES=240 -- D:\Videos -Repeat 3
task playback FRAMES=240 -- D:\Videos -Ring 1 -Copy
task playback FRAMES=240 -- D:\Videos -Software
task playback FRAMES=12 -- D:\Videos -Cycles 100 -Animated -Pause
task playback FRAMES=54100 -- D:\Long30fps
task playback FRAMES=108100 -- D:\Long60fps
```

### VR interaction

Use a VR directory with enough footage after the preview timestamp.
The benchmark injects motion directly into the playback input handler.
MS controls duration, US controls the requested event period, and MODE
selects drag (0), wheel (1) or both (2). Use -Pause for a stationary source.

```powershell
task view MS=62000 -- D:\Copy
task view MS=5000 MODE=1 -- D:\Copy -Pause
task view MS=5000 MODE=2 US=125 -- D:\Copy
$env:VIEW_MS=7000
$env:VIEW_US=1000
task seek COUNT=35 -- D:\Copy
Remove-Item Env:VIEW_MS,Env:VIEW_US
```

`video` counts newly submitted video frames and `redraw` counts presentations
of the retained surface. `view_interval` and `view_fps` include both types
when they consume new input. `input_present` measures the latest coalesced
input to Present return, excluding OS delivery and scanout. `gpu_draw` uses
timestamp pairs around the first 32,768 draws, including projection,
sampling and color conversion. Query readback carries no video pixels.

### Keyframe seeking

```powershell
task seek -- D:\Videos
task seek COUNT=1100 MS=30 SPAN=3 -- D:\Videos
task seek COUNT=20 MS=30 SPAN=1 -- D:\Videos -Pause -Software
task seek COUNT=100 MS=3 EXIT=1 -- D:\Videos
```

Use one long video per directory for comparisons. The benchmark injects
40 requests at 150 ms intervals by default into the same player command
handler, reversing every three requests. COUNT, MS and SPAN override these
values. EXIT=1 stops during the hold. With -Pause, playback stays paused
until 250 ms after release. Otherwise the benchmark allows two seconds of
playback after release before stopping.

jump_us measures command dispatch through return from present, excluding
OS keyboard delivery and scanout. Compare requests with presented to see
coalescing. Percentiles use submitted jumps only. error_us is signed frame
PTS minus the clamped logical target. seek_us includes index lookup, demux
seek and flush, read_us covers packet reads, decode_us covers remaining
decoder work, and draw_us includes surface acquisition and submission.
resume_us ends at clock restart and resume_frame_us at the next normal
presentation. peak_position_us and peak_refill_us separate audio device
position queries from queue refills. av_p95_us uses samples after restart.
A short run may include cold reads. Repeat with the same source to measure warm caches.

The player uses container sync entries as hints, checks the packet and
decoded keyframe flags, and tries the other side on failure or lack of
progress. For sparse indexes it can skip up to 4096 packets looking for a
sync packet. Long GOPs can make the jump larger than 60 seconds. At the
edges the nearest available access point can repeat. The audio device
stays paused while seeking and is refilled at the actual video timestamp.

### Playback metrics

The decode task measures 300 frames to a null sink per backend. Divide
the actual frame count by FFmpeg rtime. Playback starts via the same
Space handler as manual input. Use FRAMES=-1 for natural EOF. The ring
accepts 1–3 slots. Copy adds one GPU copy per frame. Pause toggles twice
per pause point after frames 3 and 8. The cycle check requires one report
per session and exact first PTS. Use a long enough source for soak tests.

Times are microseconds unless labeled otherwise. space_us ends after the
first present call. Frame intervals cover submitted frames, including pauses.
fps is stream metadata, submit_fps is measured from first to last submission,
and neither measures monitor scanout. drops counts late discards, repeat
counts consecutive equal PTS. av_p95_us compares submitted PTS with audio
device position (-1 without audio). direct_srv compares native resource
identity. first_ps_invocations is a GPU pipeline query. Transfer counters
cover application video pixel data only, excluding decoder-internal work,
compressed packets, benchmark statistics and compositor activity. Copy
engine utilization does not account for copies executed on the 3D queue.

The source must have enough footage after the selected sample. A positive
frame limit fails the task if EOF arrives early. Playback benchmarks leave
the restored preview idle for 800 ms to sample resource release. Process
CPU and engine averages include startup and this idle period. The last
working set and VRAM samples are estimates and may include driver caches.


The peak stage times separate packet reads, decoder calls, audio servicing,
surface acquisition and draw through present. They measure CPU elapsed
time, including waits. GPU execution can overlap these calls. Audio starts
opening at Space. audio_wait_us captures any remaining initialization after
the first present. The video clock starts when the audio device resumes.

### Windows wgpu 31 acceptance

CS64, RTX 4080 Laptop GPU, 2560×1600 FIFO, FFmpeg 9.1, Release.
Short runs used the same local fixtures on `24e78ef` and wgpu 31.0.1.
Rates and intervals measure application submissions.

| Check | wgpu 26 | wgpu 31 |
| --- | ---: | ---: |
| 8K60 HEVC Main 10, 300 frames, FPS | 59.998 | 59.999 |
| 8K60 interval P50 / P95 / P99 (ms) | 16.946 / 17.370 / 18.393 | 16.930 / 17.267 / 17.879 |
| 8K60 peak working set / dedicated GPU memory (MiB) | 761 / 1210 | 769 / 1082 |
| 7680×3840 VR180, 3.5 s drag, view updates/s | 240.013 | 240.017 |
| VR180 interval P99 (ms) / peak working set (MiB) | 4.402 / 388 | 4.419 / 390 |
| Animated 2×2 / 3×3 warm throughput (frames/s) | 101.8 / 204.1 | 103.6 / 210.2 |
| Animated 2×2 / 3×3 drag P99 (ms) | 4.442 / 4.541 | 4.754 / 4.522 |

`task playback FRAMES=300 -- target/reg8` confirmed D3D12VA P010
direct sampling on both versions, zero video upload and copy bytes, exact
starting PTS, no drops or repeats and successful preview restoration.
`task view MS=3500 -- target/regvr` exercised 631 view redraws on each.
`task bench -- target/1080` completed all four grid modes on 36 clips
without failed slots. The animated color fixture cycled through ten levels.
The 1080p60 H.264 check submitted 120 frames without drops.
`task test` passed all 10 tests, formatting and Clippy. Release builds
passed for the app, playback-only library, library with just `thumbnails`
and the standalone host.

### Reproduce the synthetic 8K soak

On an HEVC NVENC-capable GPU, create a seven-second P010 input and remux
306 copies. This requires about 1.8 GB. Keep the output directory empty
before generating the fixture. The command plays 108,100 submissions
starting at the static thumbnail, about 30 minutes at 60 fps.

```powershell
task deps
$ff = ".\target\ffmpeg-9.1-full_build-shared\bin\ffmpeg.exe"
New-Item -ItemType Directory -Force target/soak8
& $ff -f lavfi -i testsrc2=size=7680x4320:rate=60 -vf format=p010le -t 7 -c:v hevc_nvenc -g 60 target/seed8.mkv
& $ff -stream_loop 305 -i target/seed8.mkv -map 0:v -c copy target/soak8/test.mkv
task playback FRAMES=108100 -- target/soak8
```

## Android ARM64

Build on Windows with Rust stable (aarch64-linux-android), cargo-apk2 1.7,
Temurin 25, SDK 36, NDK r30 and Build Tools 36.0.0. Set ANDROID_HOME and
ANDROID_NDK_HOME. Use a single authorized ARM64 device running API 31 or
later. Vulkan playback requires API 33 or later.

```powershell
task build:android
task test:android
task run:android
task run:android -- --ez animated false
task bench:android
task bench:android -- -Mode samplers -Rounds 3
task bench:android -- -Mode scroll -Hz 120
task bench:android -- -Mode scroll -Hz 144
task bench:android -- -Mode rotation -Rounds 10
task bench:android -- -Mode matrix
task bench:android -- -Mode seek -Uncached
task bench:android -- -Mode seek
task bench:android -- -Mode stress
task bench:android -- -Mode view
task bench:android -- -Mode soak -Seconds 1800
```

The ARM64 release build is in `dist/gallery-arm64.apk`. The build creates
a local test key in `android/target`. Keep that key to install subsequent
updates. Use cargo-apk2 signing overrides for distribution. The build sets
the Java bytecode target to 17 for D8. No Gradle project is needed.

On first launch choose a document tree. Gallery persists read access and
lists videos directly in that directory. Scroll vertically through full-width
thumbnails in portrait. Video heights account for rotation and pixel aspect
ratio. VR180 previews use a 16:9 projection. Tap a thumbnail for landscape
fullscreen preview and tap again to play. Tap the middle to
pause or resume, or tap the outer 20% to seek by about a minute. Hold an
edge for repeated seeks. Drag VR180 video to look around and pinch to zoom.
Back returns to landscape preview, then restores the portrait scroll position.
Hold a thumbnail for half a second to choose another folder. Cancel to
keep the current scroll position. Gallery remembers the last selected folder
and releases the previous read grant.

Normal launches animate thumbnails by default. They target the midpoint
of each of ten equal intervals and advance every three seconds. Playback
starts at the sampled frame. Benchmarks default to static thumbnails,
which seek to the closest sync frame at one eighth of the duration.

For device tests, `--ez bench true --es initial Download/Copy` opens the
system folder picker at that location without replacing the saved folder.

The Android feed uses its own viewport scheduler. Android
framework code handles SAF, touch, MediaCodec thumbnail extraction and
MediaPlayer playback including audio and clocks. The preferred renderer
imports PRIVATE ImageReader hardware buffers through the Android Vulkan
external memory extension, waits on the acquire fence and samples with
YCbCr conversion in one draw. A foreign queue ownership transfer and a
submission fence precede image reuse. The shader uses the driver conversion
recommendation. HDR tone mapping and metadata-based stereo overrides are
not implemented. The VR heuristic assumes left-eye SBS for ratios strictly
between 1.8 and 2.2. Rotated video and older devices use SurfaceTexture
with GLES. Force the comparison path with `--ez gles true`.

The thumbnail sampler sends a sync sample to MediaCodec. A GLES pass samples
the original external texture, projects the left eye for VR and scales to a
physical-pixel cover. The cache holds the projected result and original PTS.
This costs one GPU render into the cache. The system retriever fallback
uses a Bitmap upload. Playback uses a separate surface and does not upload
decoded bitmaps. The feed schedules visible first frames, up to three
ahead and one behind. It retains dynamic images only within one row of
the viewport and first images within eight rows. The cache has a 108-tile
limit and soft byte budgets of 320 MiB on phones and 512 MiB on tablets.
Under pressure, visible covers and the current and next turns take priority.
Use `task install:android SERIAL=<serial>` or set ANDROID_SERIAL when multiple
devices are connected. Decoder imports are bounded
to 32 per Vulkan session. During paused seeks one previous settled image is
retained for exact repeat requests. A hit can be displayed before the
MediaPlayer seek completes.

Scroll and rotation benchmarks use FFmpeg with libx264 on the host.
The codec matrix also requires NVENC and libsvtav1. Benchmarks generate synthetic
clips under `target/feed-fixtures` or `target/android-fixtures` and deploy to the app-specific
`files/fixtures` directory. They restart Gallery and use ADB gestures at
1280×2772 in the feed and 2772×1280 during playback. Leave the phone unlocked and dedicated to the run. The test
entry accepts `--ez bench true`, an optional `--es prefix f.mp4`, and
`--es sampler hardware`, `software` or `system`. The soak loops a short
synthetic 8K60 clip. Use `adb logcat -s GalleryBench` for component names,
frame counts, Vulkan imports and timings. The seek callback measures player
completion. The next present measures the first subsequent Vulkan draw,
which can differ from target display time. The scroll task uses 48 synthetic
clips, including a rotated track. It samples SurfaceFlinger timestamps for
30 seconds. Check the actual display mode before labelling results. Rotation
timing ends at the first GL draw in the requested orientation. The rotation
task checks that the top item and pixel offset survive each round trip.
The view task captures FrameTimeline to `target/view.pftrace`. Optionally
place Perfetto trace_processor_shell at `target/trace.exe` to run
`android/display.sql`. Its distribution is for display composition.
For GLES layer timestamps run `pwsh -File android/present.ps1` during motion.

## Host thumbnails

Enable `thumbnails` without `app`. Run `thumbnails::sample` on bounded workers using
`schedule::plan` batch indices and an optional AtomicBool cancellation flag. Drop stale results before `Renderer::upload`.
Use one Renderer per host device and call draw once per submission. Pass the
displayed Tile's pts and optional audio origin (MIN means absent) to Start::Frame.
On Windows, call `thumbnails::finish_cache()` after the event loop exits
to drain queued readbacks and writes. Keep this call off the render path.

## Android Grid integration (Look M4)

Use default-features = false and enable thumbnails for the wgpu 31.0.1 Vulkan tile renderer, scheduling, extension classification and player controls. The Android host supplies static textures and owns the GPU. FFmpeg batch extraction and D3D12VA playback stay on Windows.

## Quest 3 playback library

Enable `xr` for `android::Video`. Run `task check:xr` with the Android NDK and
Rust ARM64 target installed to build the library and run Clippy. The independent
`android/` app keeps its own build and shares the external-format Vulkan import code.

`Video::open` takes a local path, `Start::At`, the host's wgpu 31.0.1 Vulkan
device and per-eye extent. The device needs Android hardware buffer import,
foreign queue family ownership transfers and sampler YCbCr conversion. Use the
returned `Player` for pause, resume, stop and coalesced 60-second seeks. Before each draw, pass the stick state to `Video::set_scrubbing` (false on release or tracking loss).
Repeated requests accumulate against the pending target. A single worker owns the codecs during seeks, previews the preceding sync image and decodes forward to the requested PTS on release. The render thread keeps drawing its last valid image until another is ready. Callers that never set the flag get asynchronous precise seeking. Call `Video::draw` every XR frame, including while paused,
with predicted display time in nanoseconds and both eye matrices. Pass
`None` for the spatial screen, `Some(false)` for left-first VR180 SBS and
`Some(true)` for right-first. The host selects the layout. Forward the terminal
`Video::state` once, then drop the video before destroying the eye views.

Quest uses Qualcomm MediaCodec hardware decoders. The decoder writes
PRIVATE AImageReader images. Synchronous acquisition waits for the producer's
fence. The Vulkan pipeline samples each imported AHardwareBuffer using its
reported external format, YCbCr conversion and visible crop. Both eyes render
directly into the XR views. The release barrier returns ownership to FOREIGN.
The host submits the supplied raw-only encoder on its wgpu queue. Video waits
for that submission before changing descriptors, releasing the previous image
or destroying framebuffers. See `GalleryXR` in logcat for the codec, import,
PTS, controls and eye order.
No pixel-copy fallback is provided.

Video playback uses the first audio track, a separate MediaCodec and an
AAudio output stream. Each XR tick services a bounded number of packets.
The presentation timestamp and monotonic clock estimate the played sample
position. During initialization the clock holds, then falls back to consumed
frames if timestamps are unavailable. Missing, failed or drained audio uses
XR time deltas. Seek discards old PCM and restarts at the actual video PTS.
The last image remains until audio drains. The AV log compares image PTS
with the output position at draw time. It does not measure acoustic latency.

With both `xr` and `thumbnails`, create one `android::thumbnail::Sampler` on
the session device and queue. Call `sample` from a cancellable worker for the
cover, then batches of at most three per scheduling key. Retain the returned texture views and
microsecond PTS. The XR thread must pump `submit` even while the Grid is idle.
Cancel all outstanding work before opening a player. The sampler withdraws
unsubmitted work or waits for its GPU submission before returning the single
decoder slot. Drop the player and call `close` before session teardown.
Sampling opens no audio track. Its only video render target is the cache tile.

AVC, HEVC and AV1 use the same importer. The image crop and allocation
dimensions define UVs. Recognized track or decoder color aspects select the
matrix and range, with Vulkan suggestions for unspecified values. Both
8-bit NV12 and 10-bit TP10 remain in their original external storage until
sampling. The destination is sRGB. For short diagnostics only, the Android log tag GalleryXR
at D or V enables per-frame dequeue and stereo draw times on the next open.
Restore the previous level afterwards.

## Android random-access input

The XR feature exposes android::ReadAt for fixed-length compressed streams. Implement size and read_at with bounded reads, EOF at the declared size, cancellation and I/O errors. Use Video::open_stream for an immediate Player, Video and StreamOpen. Pass the opener to a dedicated JVM-attached worker, open the input with opener.cancelled() and run it with an Arc of the reader. The worker owns the decoder slot through teardown. Continue drawing on the XR owner and drop Video on exit. Sampler::sample_stream accepts the same input for animated tiles.

Two Media NDK extractors use independent cursors over the reader. Each track queues at most 32 compressed packets with 12 MiB for video and 1 MiB for audio, plus one bounded packet being extracted per track. Seek discards earlier generations. The XR thread never waits on an extractor read for this path. The original local file descriptor API remains available. Flat rendering clears outside the screen to transparent for MR underlays.

## XR video colour and curved screens

The container and bitstream aspects exposed by MediaExtractor seed each decoder format. Recognized MediaCodec output aspects override individual fields. The importer separates matrix and primaries using the [Android colour standard packing](https://android.googlesource.com/platform/frameworks/av/+/master/media/module/foundation/ColorUtils.cpp). Vulkan supplies missing YCbCr settings and chroma siting. The immutable sampler applies BT.601, BT.709 or BT.2020 non-constant luminance coefficients and full or limited range once. The AHardwareBuffer storage format provides the bit-depth diagnostic.

The XR renderer targets sRGB. SDR preserves the existing code values. PQ and HLG share a floating-point GPU transform across window, VR180 and thumbnail draws. It converts HDR to linear light, maps source primaries to Rec.709 and compresses highlights and out-of-gamut colours before the sRGB store. PQ uses the 25-byte HDR10 static descriptor, preferring MaxCLL then the mastering peak within 203–10000 cd/m² and defaulting to 1000 cd/m². HLG uses a 1000 cd/m² reference display and system gamma 1.2. The log identifies `PQ-to-SDR` or `HLG-to-SDR`. This path does not provide native HDR presentation, Dolby Vision or HDR10+ dynamic metadata.

Use `Video::draw_curved` with the arguments of `Video::draw` and an additional horizontal angle from 0 to π in radians. Zero retains flat projection. Supply clip-from-screen matrices with local X and Z expressed in half-width units. The arc bends toward the viewer and keeps the centre fixed. VR180 ignores curvature. The same external image is sampled directly into both acquired eyes.

Run `task check:xr` to build the Android renderer and compile its Vulkan shaders. On a desktop with OpenGL 4.3, `task test:xr-color` evaluates the same GLSL colour function on synthetic greys and colour bars and saves `dist/hdr-gpu.json`. For Quest use existing tagged files on the headset and Look’s locked Operator workflow. Check the reported decoder, precision, transfer, colour spaces, eye order and captured patches separately.

### Quest seek measurements (Look M21)

The worker drops superseded images and primes PCM for the last generation. The XR owner waits for its submission fence before replacing an imported image. The decoder joins its worker before releasing audio or image-reader resources. Android Grid clients can borrow `Tile.view` to bind a cached thumbnail in both eye passes.

Use existing headset files and configured shares read-only. Never generate or transfer acceptance media. Record missing formats and keep any necessary captures local. GalleryXR reports seek targets, flush, extractor, preview, refinement, settle, audio and XR timings in microseconds. The draw marker measures CPU recording of both eyes before submission. Predicted OpenXR intervals and recording intervals measure different clocks.

## Look M24–M26 integration

Enable android and thumbnails for single-screen playback. The xr feature remains an alias for android. Create one Vulkan device with `android::request_device` using the Surface-compatible adapter. Video::open and open_stream use the existing Start, Player and ReadAt interfaces. On each successful draw_surface, composite the captions and present the same acquired texture on the same queue. Call suspend before losing the window and detach_surface before configuring it again. The same session can continue at a different extent. OpenXR retains draw_curved and its two acquired views. The standalone Android app keeps its own entry point.

Use `subtitles::Subtitles::local` or supply a read-only Source to open. Enumeration and bounded reads run on a worker. Files must share the whole normalized stem and a tag boundary. Independent chinese tags outrank simplified (zh-CN, zh-Hans, chs) and traditional (zh-TW, zh-Hant, cht). Conservative content detection applies only without a language tag. Ties use SRT, ASS, SSA, WebVTT, then normalized and original name. UTF-8/16, GBK/GB18030 and Big5 are supported. The limits are 8 MiB, 32 visible lines and 4096 bytes per line.

The owner samples the timeline with media-relative microseconds and the accepted generation. Video::presented_us returns None during a pending seek. Pass the returned timestamp and Video::generation to captions::Overlay. Use composite on the Surface or prepare/draw for a retained transparent layer. Text and glyphs are independent of the hardware image. The Windows presentation callback runs after the D3D12 draw has restored PRESENT and before Queue::present. Drop the session on stop or media change.

## Look M26.1 · Android decoder rejection

`Video::open`, `StreamOpen::run` and the Android thumbnail sampler return an error that can be inspected with `error.downcast_ref::<gallery::android::DecoderRejected>()` when MediaCodec rejects configuration. The fields give the track width, height and Android status. Other failures keep their original diagnostics. A single rejection can also reflect temporary resource pressure. Check the device's advertised dimensions and profiles before concluding that a stream exceeds its hardware limits.

## Look M26.3 · MediaTek and shared video errors

The shared Android backend accepts the regular `c2.mtk.avc.decoder`, `c2.mtk.hevc.decoder` and `c2.mtk.av1.decoder` components verified on the K80 Ultra. Both thumbnail sampling and playback still use the decoder selected by MIME, the source track dimensions and a PRIVATE ImageReader. No operating rate or vendor parameters are forced.

Use `error.downcast_ref::<gallery::android::DecoderError>()` on thumbnail, open and draw errors. The fields are `kind`, `width`, `height` and `status`. Zero means the native detail was unavailable. `kind.label()` gives a short English description. `Unsupported` covers an explicit unsupported-format report or a component outside the hardware list. `Init` covers other decoder failures, including an unknown configuration error. `Resources` and `Busy` identify resource exhaustion or temporary contention. `Ahb`, `Vulkan` and `Read` distinguish ImageReader or buffer access, GPU import or drawing, and source errors. A failed configuration still exposes `DecoderRejected` in the same error chain.

## Shared scheduling and Quest startup (Look M27 and M27.1)

Use `schedule::plan` and `Priority::order` for bounded page planning. Visible covers lead, followed by current and imminent batches, adjacent covers in scroll order and remaining samples. `pressure` estimates the expanded working set from resident covers. Under pressure retain covers and `Priority::protected` batches. `Failure::retry_delay` allows one delayed retry for transient failures. The host owns file versions, actual cache residency, generation cancellation and display state. The Windows application retains its FFmpeg workers and DX12 renderer.

For Android, `sample_range` can combine two adjacent low-priority batches in one decoder session. `Sampler::with_segment_sync` lets Quest select the preceding sync sample only within the requested time slice. Retain the output PTS. Keep the queue pumping, cancel samplers on a click and use `Video::open_stream` with `with_xr_queue`. Move the opener onto a JVM-attached worker. Use `run_local` for a file or `run` for a random-access source. Both use bounded compressed packet queues. A local file is opened once for both extractors.

A first real sync image can precede exact convergence. The seek worker primes audio for the final PTS. The worker keeps exclusive decoder ownership until the host releases the session. A timed-out submitted thumbnail keeps its decoder, target and image alive until the queue callback. The `xr-startup-test` feature adds phase logs only to diagnostic builds.

## Shared cache budgets (Look M30)

Use one `schedule::budget::Budget` per GPU cache and a separate one for the disk store. The initial targets are soft and allocate no storage.

| Platform | GPU cache | Disk store |
| --- | ---: | ---: |
| Windows | 2 GiB per process | 32 GiB shared by Look and Gallery |
| Android phone or tablet | 2 GiB | 16 GiB |
| Quest | 512 MiB across windows | 8 GiB |

`Budget::update` returns the total texture allowance. Count each allocation once across resident, in-flight and retiring resources. Subtract the last two amounts before selecting resident entries to evict. Reserve space for playback, decoder buffers and composition. `Budget::disk` accounts for queued bytes and a filesystem reserve. Both policies use current headroom to grow on demand. A pressure signal delays recovery for five seconds, then the target can rise in steps once per second.

On Windows, `Monitor::new` starts an off-thread survey of the rendering device's adapter LUID. `latest` returns the local and nonlocal DXGI segments and available physical RAM. A failed local query suppresses expansion. On Android, `android::memory_budget` reports the largest local Vulkan heap when the extension is enabled. `Sampler::decoder_bytes` covers imported hardware buffers across sessions. MediaCodec's private reference pool requires a separate reserve. `inflight_bytes` includes GPU targets and pictures awaiting cache insertion. An imported image returns to the decoder as soon as the thumbnail submission completes.

Use `sample_range` and `sample_stream_range` for missing slots only. `restore_rgba` stages a final-size thumbnail with the stored PTS on the existing queue. The next host submission makes it available to the renderer. The persistence path can read only the processed thumbnail target. Playback continues to sample hardware-decoded images directly.

## Persistent thumbnails (Look M30)

With the `thumbnails` feature, `disk::Cache` stores final RGBA8 thumbnails with their original PTS and render metadata. Windows hosts share `$XDG_CACHE_HOME/gallery/thumbnails`, falling back to `%LOCALAPPDATA%/gallery/thumbnails`. Use `Cache::windows()` and `Key::windows` on workers. Android hosts pass an app-private directory excluded from backup to `Cache::new`. Initial disk budgets are 32 GiB on Windows, 16 GiB on mobile and 8 GiB on Quest. The writer accounts for queued bytes and volume headroom, adjusts the target under pressure and evicts old entries first.

On an L1 miss, call `load` before opening a decoder. For shared generation, obtain a `claim`, recheck `load`, then transfer the claim to `store_claimed`. Use one key per sample with reliable file version data and a stable, credential-free source identity. Include projection, eye and color rules in the policy tag. Compatible larger hits report the actual buffer size in `Sample::extent`. Each shard coordinates readers, atomic publication and abandoned write cleanup. Keep `flush`, `clear` and diagnostics on workers or at shutdown.

Raw RGBA8 is the default. In the [Windows comparison](evidence/m30-format.json) it restored the same 16 thumbnails in 95.39 ms versus 134.01 ms for lossless Zstd level 1. Use `Cache::with_encoding` for the compressed option. Both encodings share the same reader and checksum. `Cache::compare` runs three paired trials on up to four existing records and returns aggregate timings.

On Android, use `Sampler::with_segment_sync` for animated thumbnails to avoid unnecessary long-GOP preroll while staying inside each sample interval. The local Surface path accounts for microsecond rounding when starting from an exact sync PTS. `DecoderErrorKind::ThumbnailTimeout` identifies an expired thumbnail request separately from a codec initialization failure.

## Partial Android sampling (Look M31)

Use `sample_range_partial` or `sample_stream_range_partial` on a worker. An open error applies to the request. After a successful open each slot returns its own picture or failure. Keep the actual output PTS and all successful slots even if later seeks fail. The earlier APIs remain available. With segment sync enabled, the extractor requests the nearest sync point, checks the other side on failure and limits reference work to 180 decoded frames. Samples have to fall inside their assigned interval. A missed seek without queued input needs no additional Flush.

The slot deadline is four seconds, with a one-second alternate attempt inside an eight-second batch deadline. Decoder reservation has its own eight-second limit. Submitted images remain leased through GPU completion, including cancellation. These deadlines bound application waits. A blocking platform call can still take longer.

Use `Cache::retry` only after a miss. `record_failure` and `recovered` apply to one versioned slot. The small marker uses exponential backoff and expires independently of valid pictures. A change to the source version or rendering policy selects a different key.

## Final folder textures (Look M32.2)

`Sample::manifest` can carry up to 8192 bytes of checksummed dependency metadata with one processed RGBA8 folder image. Ordinary M30 records have an empty manifest and keep their original representation. A folder update atomically replaces just its record under the shard lock. Use the same `persist_texture`, pressure policy, GPU staging and disk writer as for individual covers. Look owns child selection, validation and the folder overlay. Windows Gallery retains its original video ordering.

## Android Surface transforms (Look M33)

`Video::draw_surface_view` accepts a flat scale and translation in half-screen units, or yaw, pitch and vertical field of view in radians. The caller retains these values across playback commands. The function returns the aspect after pixel-aspect and rotation correction. `draw_surface` preserves the old default entry point. Use `needs_surface_frame` together with host redraw requests so a paused image can react to input without continuous presentation. Interactive transforms change the existing direct draw only.
