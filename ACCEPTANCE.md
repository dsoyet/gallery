# Acceptance

## Look M4 shared Grid, 2026-12-30

CS64 passed task build, task test (10 tests, Clippy), Android ARM64 thumbnails Clippy and Look on-device rendering of a 2×2 PNG Grid and the 12-cell static sample directory using the shared renderer. The first Windows fixture contained only 25 frames. The existing reg8 fixture completed task playback FRAMES=120 with direct_srv=1, hw=1, upload_bytes=0, gpu_copy_bytes=0, 59.988 FPS, 0 drops and preview_restored=true. [Playback log](evidence/look-m4.log). No Android video claim at this stage.

## M6 · Quest hardware video, 2026-12-30

CS64 passed task check:xr, Windows task build and task test (10 tests and Clippy). The separate Android app build was also checked after extracting the shared import code. The Windows D3D12VA backend is unchanged. On Quest 3 the [runtime log](evidence/look-media.log) records c2.qti.avc.decoder, PRIVATE gralloc external format 506 and synchronous acquisition. The 640 × 368 allocation was sampled at the 640 × 360 crop. PTS held at 1,875,000 µs across pause and resume and returned from 3,125,000 µs to the first sync point on seek. 133 acquisitions and 1,078 stereo draws preceded stop and Grid restoration.

The importer binds dedicated hardware buffer memory and uses an immutable YCbCr sampler. The native pass borrows the host wgpu encoder for both OpenXR targets. Source inspection and device logs show no pixel mapping, transfer image or upload. The producer fence is waited by AImageReader and the host submission fence by Device::poll before release. This is application-level zero-copy evidence. No vendor-internal memory trace or performance guarantee is claimed.

## M7 · VR180, 2026-12-30

The same run used a 1024 × 512 H.264 SBS pattern. The window, left-first immersion, return to window and reversed eye order were confirmed in Look's dual-layer captures and the same log. 460 decoded buffer acquisitions and 1,381 draws preceded stop. Testing was unattended and limited to the two local AVC samples.

## M8 · Quest audio, 2026-12-30

Look on CS64 exercised 30 fps AVC with a white stripe and 1 kHz pulse every second. MediaCodec c2.android.aac.decoder fed 48 kHz stereo PCM to AAudio. AudioFlinger showed the application track active. PTS held at 3,200,000 µs over pause and resume. The 60 s seek restarted audio at the decoded 65,000,000 µs sync sample. Absolute video PTS versus AAudio clock P95 at draw time measured 28.062 / 31.979 / 28.833 / 32.792 ms for startup, resume, seek and VR180. One xrun was logged on the last VR sample during drain. All 576,512 written frames drained. Silent video reached EOS after 150 acquisitions. No acoustic recording or subjective listening test. [Look evidence](https://github.com/dsoyet/look/tree/main/evidence/m8).

Windows Release, 10 tests, Clippy and ARM64 task check:xr passed. The 120-frame 1080p60 Windows run measured 59.983 FPS with hardware direct sampling, no drops, repeats, uploads or intermediate copies, and successful preview restoration.

## M9 · Quest Grid sampling, 2026-12-30

A mixed 16-entry directory produced ten samples per visible video. The first two video covers arrived before follow-up batches. The folder combined a video and an image. MetaCam pairs confirmed changes in 2×2, 3×3 and 4×4. Four stale jobs were cancelled, including two when entering the folder. At most one video decoder was open and all opens had matching closes. The host cache reached 106 entries and 69,676,800 bytes against a 134,217,728 byte budget. Operator selected 3,600,000 µs and the first presented PTS matched, after 18 preroll frames from 3,000,000 µs. Static mode generated one sample. With a 1.5 s interval the third sample and first playback PTS both measured 18,000,000 µs. [Logs, screenshots and results](https://github.com/dsoyet/look/tree/main/evidence/m9).

## M10 · Quest codec and rendering matrix, 2026-12-30

The regular c2.qti AVC, HEVC and AV1 components on Quest 3 API 34 advertised 7680×4320 at 60 fps. Actual tests covered AVC 1080p60, HEVC Main and Main10 4K60, AV1 8/10-bit 4K60, HEVC Main10 7680×4320 and SBS 7680×3840 at both 30 and 60. All reached EOS with zero missing source frames or scheduler drops. PRIVATE images returned Qualcomm NV12 UBWC (0x7fa30c06, external 506) or TP10 UBWC (0x7fa30c09, external 654). Rechecked four HEVC streams after handling the Android extended color standard 77 as BT.709 coefficients. Vulkan selected model 2 and narrow range 1. The first run also exposed an unattached NDK worker. Look now attaches it to the NativeActivity VM. The application samples the original buffers directly. No claim about vendor-internal copies, HDR output or physical display timing.

The [per-case measurements](https://github.com/dsoyet/look/tree/main/evidence/m10) include dequeue, distinct video PTS, stereo draw timing, memory, and AAudio position at draw time. All nine final samples reported one xrun near drain with all PCM already written and the played count ultimately equal to the written count. These short fixtures establish the tested combinations only. CS64 passed task check:xr, Windows Release, 11 tests and Clippy. Existing Windows 4K playback and 8K VR180 view checks returned 29.996 and 59.952 FPS respectively, with direct D3D12VA sampling, zero playback uploads, copies or drops and restored preview.

## M12 and M14 · Quest custom input, 2026-12-30

CS64 passed Windows Release, 11 tests, Clippy and task check:xr. Look verified ordinary projection above passthrough, VR180 on black and restoration. [Stream timings](evidence/look-m14/streams.json) use signed SMB 3.1.1 on an isolated read-only share. HEVC Main10 3840×2160 and SBS 7680×3840 at 60 Hz each decoded all 420 frames with c2.qti.hevc.decoder, 53 preroll frames, no scheduler drops and no unshown scheduled frames. Steady video ran at 59.928 and 59.961 FPS. First draws used 5,767,168 and 1,835,008 compressed bytes. The normal sample recorded one audio xrun. Existing M13 follow-up remains open.

[Control test](evidence/look-m14/browser.json) exercised animated thumbnail PTS, pause, resume, a forced SMB session close, reconnection, seek and stop. This separate interrupted run recorded one empty video queue transition and four drops. The host retains the full traces. GPU copy claims cover application code only. No subjective audio or sustained throughput assessment.

## M15 and M17 · GPU colour transform and video projection

CS64 passed `task check:xr` for ARM64 Clippy, the release library and both Vulkan shaders. `task test:xr-color` executed the production GLSL colour function on a GeForce RTX 4080 Laptop GPU in a desktop OpenGL compute harness. All ten greys remained ordered, including 400, 600, 800 and 1000 cd/m² in PQ and HLG. The maximum absolute normalized linear-light errors against the reference curve were 2.51×10⁻⁷ for SDR, 8.10×10⁻⁶ for PQ and 1.78×10⁻⁷ for HLG. The six colour bars preserved channel ordering. [Measured vectors](evidence/look-m15/hdr-gpu.json).

The host harness uses synthetic RGB values after the YCbCr stage. It cannot certify hardware decoding, the external-image sampler, curved projection, the OpenXR runtime or native HDR display. Look's Android fixture generator verified HEVC stream tags, black and highlight Y codes for limited BT.709 (16–235), full BT.601 (0–255), limited BT.2020 PQ (64–723 for 0–1000 cd/m²) and full BT.2020 HLG (0–1023). The PQ sample contains mastering, MaxCLL 1000 and MaxFALL 400 metadata. Quest acceptance requires separate decoder, import, eye and capture evidence.

### Quest 3 · M15–M18, 2026-12-30

Look Test on Android 14 passed the four tagged HEVC samples through c2.qti.hevc.decoder and direct Vulkan external-image sampling. See the [decoder and AHB trace](evidence/look-m15/hdr.log) and [runtime capabilities and MetaCam samples](evidence/look-m15/hdr.json). Formats 506 and 654 carried 8 and 10 bits respectively. PQ reported MaxCLL 1000 and MaxFALL 400. Both HDR charts produced ordered window grey levels 0, 27, 89, 163, 196, 222, 242, 255. The six visible VR180 levels matched the middle six. Colour bars passed channel dominance checks. The sRGB swapchain used GPU HDR-to-SDR mapping. REC2020 and floating-point formats were available without a verified native HDR presentation contract. No physical luminance measurements.

[Projection and lifetime excerpts](evidence/look-m15/projection.log) cover ordinary video on a 1.2 rad curved screen with passthrough, VR180 without passthrough, and return. M16 input is owned by Look and xr-runtime. In M18 an SMB player coexisted with a local Grid on the same device and queue. Opening a second player was refused until the SMB reader closed. Closing the local window during playback released the player and imported buffers. No application pixel readback or video texture copy was added. Driver-internal copies remain unmeasured.

CS64 passed Release, 11 tests, Windows and Android Clippy and the GPU reference test. Look's Windows short playback checks used D3D12VA direct SRVs, including the WinMM audio case, with zero drops, repeats, video upload or GPU copy bytes. M13 and sustained playback remain deferred.

## Look M21–M22 · Quest 3 · 2026-12-31

The locked Operator run used two existing long files in Movies. Each received four forward, four reverse, four alternating and one paused seek. On AVC 1920×1080p30 the median time from the player control call to recording the first new image for both eyes fell from 168.265 to 28.322 ms. On HEVC 8192×4096p60 in VR180 only one of 13 baseline requests drew a new target (3256.179 ms). All 13 previews drew after the change (median 84.131 ms). The first four distinct targets increased from one to four. The worst sampled predicted interval fell from 83.324 to 13.895 ms. The final long-GOP refinement still took 3105.708 ms. PCM playback advanced 31 ms after settle in the final trace. These are pre-submit and endpoint-clock observations, without physical display or subjective assessment.

Look also sampled the shared thumbnail view in both eyes and returned from playback. No generated media or changes to Windows playback. Windows Release, formatting, Clippy, 12 tests and Android ARM64 Release and Clippy passed. See Look M20–M22 for aggregate data and limitations.

## Look M24–M26 · 2026-12-31

Release and Clippy passed for Windows and the shared ARM64 library. All 17 Windows tests passed. The standalone Android Rust and Java tests, APK build and signing passed. The standalone app was not deployed during this run.

Look exercised the Vulkan Surface adapter on an Adreno 825 phone and a Mali-G925 tablet. Both played existing 4096×2048 VR180 and 1920×1080 flat video through MediaCodec, AHardwareBuffer import and direct Vulkan sampling on the host queue with AAudio. The first image matched the clicked tile PTS on all four runs. Median absolute audio clock vs. video PTS differences were 9.45 / 15.50 ms on the phone and 8.54 / 19.63 ms on the tablet (VR180 / flat). The four runs logged 5, 12, 6 and 11 caption layouts respectively. All were within their sidecar cue intervals, including seeks. Both flat runs reached EOS after repeated seeks. The phone rejected 8192×4096 HEVC60 at AMediaCodec_configure (-10000). The tablet decoded that stream but lagged after rotation and resume, with a 225 ms median over that trial. No software substitute was used.

On Quest 3 the shared backend drew both eye targets from existing AVC and HEVC video. The Operator text probe matched 13/13 seek draw PTS on each stream. This separately tests GPU presentation and does not measure file discovery. Windows matched a real long WhisperJAV suffix, presented 354 frames in both six-second trials with no drops, uploads or intermediate video copies, and retained exclusive Surface ownership until the player callback. A subtitle visible on the final image was removed with a direct GPU redraw in flat and VR180 modes. The end condition was triggered in a short benchmark. Look stores the per-platform metrics under evidence/m26-*.json. Live SMB sidecars were not exercised.

## Look M26.1 · Redmi Turbo 4 Pro · 2026-12-31

The only device used was the 25053RT47C (SM8735, API 35). The system reported two regular hardware HEVC candidates including the low-latency variant. Both advertise Main and Main10 with a maximum width of 7680. Both rejected the 8192×4096 Main 60 fps format in the capability query. The selected c2.qti.hevc.decoder returned -10000 at configuration for both the thumbnail and player. No frame was decoded or imported. Both error paths released their resources and now report dimensions and status to Look.

On existing AVC material, c2.qti.avc.decoder produced 8-bit PRIVATE buffers sampled directly by Vulkan. In the Look integration, 1920×1080p30 and 4096×2048p60 VR180 both started exactly at the displayed second thumbnail sample. A 3840×2160p60 cover also matched playback. The separate continuous-scroll scheduling fix is in Look. No 6K source was indexed in the two test directories and no Main10 source was verified in this sample. No model-specific codec override or software fallback was added. Windows formatting, Clippy and 17 tests passed. The shared ARM64 XR Clippy and Release build passed. No tablet or headset was accessed.

## Look M26.3 · Redmi K80 Ultra · 2026-12-31

On the MT6991 phone (25060RK16C, dali, API 35), Gallery 1407127 discarded the hardware decoder selected by Android. Both thumbnail and player logged `c2.mtk.hevc.decoder hardware=0` on an existing 8192×4096 Main 60 fps file and closed before configuration, with zero output. The Android media service identified the regular MediaTek AVC, HEVC and AV1 decoders as accelerated. Adding these exact names corrected the shared admission check.

The [Look measurements](https://github.com/dsoyet/look/blob/main/evidence/m26-3-mtk.json) separate MediaCodecList queries, delivery to an independent Surface backed by SurfaceTexture, and the Look test APK. The regular HEVC decoder reported widths up to 8192 and accepted 8192×4096 at 60 fps in its size/rate query. All four original HEVC tracks delivered a frame on the named decoder's Surface, including the 3840×2160 Level 6.2 track for which `isFormatSupported` returned false. The SPS for both 8192-wide tracks signalled Main tier Level 6.1 and 8/10-bit samples respectively. The tracks supplied no operating rate or vendor parameters.

| HEVC source | PRIVATE format / Vulkan external | Full visible crop | YCbCr conversion | Dropped frames, controls / second start |
| --- | --- | --- | --- | --- |
| Main 3840×2160p30 | 0x7f000010 / 238 | 3840×2160 | BT.2020 limited | 3 / 0 |
| Main 4096×2048p60 VR180 | 0x7f000010 / 238 | 4096×2048 | BT.709 limited | 9 / 0 |
| Main 8192×4096p60 VR180 | 0x7f000010 / 238 | 8192×4096 | BT.709 limited | 10 / 0 |
| Main10 8192×4096p60 VR180 | 0x7f000030 / 265 | 8192×4096 | BT.709 limited | 11 / 0 |

Both 8192-wide buffers were opaque. Vulkan reported 51,118,080 and 76,283,904 allocation bytes respectively. The reported stride was zero and no public format established output precision. The importer used synchronous acquisition, FOREIGN ownership transfers, direct YCbCr sampling and the existing queue completion wait. No video pixel readback, software decode or intermediate image copy was added.

All four HEVC sources and 1080p30 AVC and AV1 played. The initial cover and the next animated sample started at the displayed PTS on all 12 attempts. Each first session kept the paused PTS through resume, completed a seek and returned to Grid. VR180 used the left eye and received a drag while paused. Both 8192-wide samples logged one real subtitle layout inside the corresponding SRT interval. AV1 logged two. The other short samples had no observed layouts. Draw counts measure command recording, and the drop counts include controls and seeks. No sustained frame-rate, physical display or subjective quality claim. No 6K or 7680-wide sources were present in the two directories.

On CS64, `task check:xr` passed ARM64 Release and Clippy. To repeat the measurements in Look, run `task build:android` and `task test:k80-media`. The latter uses the XR physical-device lock and removes its temporary probe and test package. The production package and vendor configuration were untouched by this test.

## Look M27 and M27.1 · Quest 3 and shared scheduling

The instrumented Look test used existing Movies files, the physical Quest lock and Operator. In matching navigation sequences, planning to 15 ready tiles fell from 15,179.688 to 2,945.035 ms. Thumbnail decoder contention P95 fell from 2,534.225 to 4.186 ms. Post-submit GPU wait P95 was 0.642 and 0.580 ms. The single-window baseline peaked at 43,110,400 bytes, below its old limit. No pressure evictions were observed. The new sequence opened more thumbnail decoders (71 versus 58) and inserted more samples (92 versus 59) in less time. These counts do not establish that the old cache size caused the delay.

All ten 4K and ten 8K playback attempts in the candidate reached the clicked PTS. Controller hit to the first submitted real stereo video P95 was under 0.64 s and 0.47 s respectively. Decoded previews, exact convergence, audio clock progress and cancellation are reported separately in [Look acceptance](https://github.com/dsoyet/look/blob/main/ACCEPTANCE.md). The measurements use runtime submission and do not measure display scanout. No GPU fault was injected. Windows Release, format, Clippy, 18 tests and the Android ARM64 shared backend checks passed on CS64.

## M30 · Windows shared thumbnails

The instrumented Release builds on CS64 used an RTX 4080 Laptop GPU and a
2560×1600 Fifo surface. The two 2×2 pages linked to four existing 4K and
four existing 8K videos. Each contributed ten samples. Tests used temporary
`XDG_CACHE_HOME` directories and left the Windows file cache intact.
Each row represents one short run. First-page times start at Rust entry and
end at application present. The one-second drag measurements use consecutive
application presents. They exclude compositor and panel latency.

| Gallery run | Full first page, ms | Drag intervals, P50 / P95 / P99 ms | Decoded samples | Disk hits |
|---|---:|---:|---:|---:|
| Before | 644.60 | 4.155 / 4.554 / 6.043 | — | — |
| A · Cold | 503.14 | 4.175 / 4.400 / 4.573 | 80 | 0 |
| B · Restart | 453.38 | 4.168 / 4.312 / 4.436 | 0 | 80 |
| E · After Look | 491.38 | 4.169 / 4.480 / 4.918 | 0 | 80 |
| F · Concurrent cold launch with Look | 862.15 | 4.156 / 4.654 / 6.662 | 12 | 68 |

Gallery A issued 32 sparse extraction batches and wrote 345,862,400 bytes
including headers. The restart reused eight covers and 72 animation samples.
All 80 PTS values agreed in both directions. The in-process return and drag
needed no new texture uploads or extractions. During the concurrent launch
Look generated 68 samples and read 12, for 80 generated across the two
processes. Each reached 345,856,000 resident texture bytes. The local DXGI
budget was 11,772,362,752 bytes. The 2 GiB and 32 GiB soft budgets saw no
pressure or growth in this sequence. One damaged entry triggered one new
decode. Restart after forcibly ending the temporary benchmark reused two
completed entries, generated 78 and restored all sampled timestamps.

From Gallery preview to first submitted video frame, 3840×2160 AVC ran in
205.356 ms and 8192×4096 HEVC Main10 in 113.681 ms. The two 120-frame
runs submitted 57.274 and 59.312 fps respectively at a source rate of
59.94 fps. Both used D3D12VA and WinMM, sampled NV12 or P010 directly,
reported zero PTS error, drops, playback uploads and intermediate GPU copy
bytes, and returned the surface to preview. These runs cover startup and a
short playback window. They do not establish sustained frame rate.

To reproduce with instrumented binaries, use
[`windows_cache.py` in Look](https://github.com/dsoyet/look/blob/main/windows_cache.py).
Supply the two executable paths, FFprobe, local source directories and the
JSON destination. The script creates temporary links and never copies media.

## Look M30 · Shared budget and storage checks

The Windows library passed Clippy with the thumbnails feature. Three `schedule::budget` tests passed with injected readings for growth, GPU and playback reserves, pressure, delayed recovery, queued disk writes and existing stores larger than the starting target. These tests used no device memory or storage pressure. `task check:xr` passed Clippy and the Android ARM64 shared library Release build.

A separate two-process Windows check used an isolated temporary directory. A competing generation lock returned WouldBlock while a reader could still open the committed entry. Duplicate writes preserved the first record. A stale eviction candidate was skipped after a hit. A scan removed the abandoned partial record, a corrupt exact hit fell back to the smallest compatible larger record, and clearing the store preserved an unrelated file. The check used test bytes and exercised the file protocol independently of video decoding.

## M30 persistent thumbnail format

The CS64 Windows Release comparison used 16 existing records selected by digest order from 74 generated test thumbnails. Three paired rounds alternated encoding order. Every round restored identical RGBA8 bytes, PTS and rendering metadata. File writes include creation, sync and close. Reads immediately followed each write and benefited from the OS cache. Encoding and decoding include checksums. These timings exclude lock acquisition, atomic rename, decoder startup, GPU upload and presentation.

| Encoding | Stored bytes | Median encode and write | Median read and decode |
|---|---:|---:|---:|
| Raw RGBA8 | 69,626,880 | 136.656 ms | 95.386 ms |
| Zstd level 1 | 24,160,355 | 278.969 ms | 134.009 ms |

Zstd used 34.7% of the raw space. Raw remains the default for its lower restore time and writer cost on this sample. See the [three individual trials](evidence/m30-format.json). The test only wrote temporary records under the test project. The source cache was read-only. Independent tests covered compatible larger hits, file and policy changes, a damaged PTS, abandoned writes, duplicate publication, playback preemption, injected storage pressure and isolated clearing.

## M30 mobile HEVC sampling

On Xiaomi Pad 7S Pro (25053RP5CC), three Main and one Main10 HEVC 8192×4096@60 files produced real decoder output but exceeded the four-second thumbnail deadline while seeking. In one instance the decoder emitted 180 frames without reaching the requested midpoint. Reusing the segment-local sync sample path on mobile produced a cover, a distinct rotation, at least 60 playback draws and exact first-frame PTS for all four. The surface path remained direct Vulkan YCbCr sampling.

For one Main10 clip MediaExtractor returned 113630183 µs for a previous-sync lookup at 116583133 µs. A lookup one microsecond later returned exactly 116583133 µs. An inclusive first local Surface lookup with fallback reduced tap to first recorded frame from 6209.023 to 381.779 ms on this clip, with zero PTS error. These are short device checks, not a sustained frame-rate guarantee. See [Look acceptance](https://github.com/dsoyet/look/blob/main/ACCEPTANCE.md).

## Look M31–M33 · Partial thumbnails, folder records and mobile views

On Quest 3, a read-only NDK probe identified the original 8192×4096 HEVC Main10 track by its M30 position and duration. The movie duration was 819.328 s and the video track declared 819.285133 s, starting at zero. The actual file ended 701,102,770 bytes before the declared end of mdat. The last accessible sync PTS was 647.730416 s. A bounded walk from there reached the last sample at 650.716733 s after 176 advances. The ninth interval starts at 655.428106 s. Neither of the last two intervals returned a sync sample with previous, next or closest positioning.

The M30 trace reached 612.695416 s in slot 7 (zero-based), imported the image and completed its GPU work. Slot 8 failed in MediaExtractor seek with status −10006 after a successful Flush, before submitting any compressed input. The batch error discarded the earlier success. A merged batch also discarded three additional successes. The new interface returns per-slot results and preserves the original timeline. See [the integrated measurements](https://github.com/dsoyet/look/blob/main/ACCEPTANCE.md) for per-slot outcomes and versioned cache reuse.

Windows Gallery and Look used the same disk store in a short two-way 4K/8K run. Each reader reused seven published records. Ten PTS values agreed in each direction. Four 120-frame playback runs used hardware decoding, direct SRV sampling and Surface return, with zero measured playback uploads, extra GPU copies or dropped frames. The Windows folder check restored four final composites with zero child enumeration, decoding and composition before display. Revalidation accepted all four.

On the Pad 7S Pro a separate paused seek after zooming hit the old 12 s timeout during reference decoding. A local Surface seek can now continue for up to 18 s if reference frames are still arriving. The Main10 retest settled in 13.033 s with the transform retained. The same 8K clip delivered 22.01 distinct PTS per second without touch and 22.36 during zoom, well below its source rate. This is a functional gesture check. It does not establish smooth 8K60 or adequate audio sync.

The library and application passed 26 Windows tests, including nonzero origins, an unreadable tail, slot backoff across reopen and atomic folder replacement without child invalidation. Windows and Android ARM64 Clippy and Release builds passed. No firmware, vendor capability, runtime or global settings changes.
