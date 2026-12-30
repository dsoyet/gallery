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
