# Acceptance

## Look M4 shared Grid, 2026-12-30

CS64 passed task build, task test (10 tests, Clippy), Android ARM64 thumbnails Clippy and Look on-device rendering of a 2×2 PNG Grid and the 12-cell static sample directory using the shared renderer. The first Windows fixture contained only 25 frames. The existing reg8 fixture completed task playback FRAMES=120 with direct_srv=1, hw=1, upload_bytes=0, gpu_copy_bytes=0, 59.988 FPS, 0 drops and preview_restored=true. [Playback log](evidence/look-m4.log). No Android video claim at this stage.

## M6 · Quest hardware video, 2026-12-30

CS64 passed task check:xr, Windows task build and task test (10 tests and Clippy). The separate Android app build was also checked after extracting the shared import code. The Windows D3D12VA backend is unchanged. On Quest 3 the [runtime log](evidence/look-media.log) records c2.qti.avc.decoder, PRIVATE gralloc external format 506 and synchronous acquisition. The 640 × 368 allocation was sampled at the 640 × 360 crop. PTS held at 1,875,000 µs across pause and resume and returned from 3,125,000 µs to the first sync point on seek. 133 acquisitions and 1,078 stereo draws preceded stop and Grid restoration.

The importer binds dedicated hardware buffer memory and uses an immutable YCbCr sampler. The native pass borrows the host wgpu encoder for both OpenXR targets. Source inspection and device logs show no pixel mapping, transfer image or upload. The producer fence is waited by AImageReader and the host submission fence by Device::poll before release. This is application-level zero-copy evidence. No vendor-internal memory trace or performance guarantee is claimed.

## M7 · VR180, 2026-12-30

The same run used a 1024 × 512 H.264 SBS pattern. The window, left-first immersion, return to window and reversed eye order were confirmed in Look's dual-layer captures and the same log. 460 decoded buffer acquisitions and 1,381 draws preceded stop. Testing was unattended and limited to the two local AVC samples.
