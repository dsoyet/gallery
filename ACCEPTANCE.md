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
