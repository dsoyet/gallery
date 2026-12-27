package local.gallery;

import android.graphics.ImageFormat;
import android.hardware.HardwareBuffer;
import android.hardware.SyncFence;
import android.media.Image;
import android.media.ImageReader;
import android.os.*;
import android.util.Log;
import android.view.*;
import java.util.concurrent.atomic.AtomicBoolean;

// One child layer of the gallery SurfaceView. The preview stays visible until
// the first present. All acquired Images and Vulkan handles belong to worker.
final class Vulkan {
    private static native long open(Surface surface, boolean bench);
    private static native void close(long state);
    private static native int draw(
        long state, HardwareBuffer buffer, float aspect, float yaw, float pitch, float fov, float eye);

    private final Gallery gallery;
    private final Gallery.Tile tile;
    private final SurfaceControl layer;
    private final Surface surface;
    private final HandlerThread thread =
        new HandlerThread("GalleryVulkan", android.os.Process.THREAD_PRIORITY_DISPLAY);
    private final Handler worker;
    private final ImageReader reader;
    private final AtomicBoolean scheduled = new AtomicBoolean();
    private volatile boolean closed;
    private long state;
    private Image current;
    // Keep only the previous settled paused frame. Alternate seeks can show
    // it immediately while MediaPlayer repositions its audio and video clocks.
    private Image previous;
    private int previousTarget = -1, currentTarget = -1, requested = -1;
    private long lastFrame;
    private volatile long requestId;
    private long report;
    private int frames, draws;
    private boolean shown;
    private final float aspect;

    Vulkan(Gallery g, Gallery.Tile t) {
        gallery = g;
        tile = t;
        int w = g.view.getWidth(), h = g.view.getHeight();
        aspect = (float) w / h / (t.vr ? 16f / 9 : t.ratio);
        reader = ImageReader.newInstance(
            t.width, t.height, ImageFormat.PRIVATE, 4, HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE);
        layer = new SurfaceControl.Builder()
                    .setName("GalleryVideo")
                    .setParent(g.view.getSurfaceControl())
                    .setOpaque(true)
                    .setBufferSize(w, h)
                    .setHidden(true)
                    .build();
        surface = new Surface(layer);
        surface.setFrameRate(gallery.refreshRate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
        thread.start();
        worker = new Handler(thread.getLooper());
        worker.post(() -> {
            state = open(surface, gallery.bench);
            if (state == 0)
                fail();
        });
        reader.setOnImageAvailableListener(r -> request(), worker);
    }
    Surface input() {
        return reader.getSurface();
    }
    void request() {
        if (!closed && scheduled.compareAndSet(false, true))
            worker.post(this::render);
    }
    private void fail() {
        gallery.ui.post(() -> {
            if (gallery.vk == this)
                gallery.fallback();
        });
    }
    void pausedSeek(int target, boolean settled) {
        long id = ++requestId;
        worker.post(() -> {
            if (closed || id != requestId)
                return;
            Image hit = previousTarget == target ? previous : null;
            if (settled && currentTarget >= 0 && current != null && Gallery.now() - lastFrame >= 30) {
                if (previous != null && previous != hit)
                    previous.close();
                previous = current;
                previousTarget = currentTarget;
                current = hit;
            } else {
                hit = null;
            }
            requested = target;
            currentTarget = -1;
            if (hit != null) {
                long input = gallery.seekInput.getAndSet(0);
                try {
                    present(input, true);
                } catch (Exception e) {
                    fail();
                }
            }
        });
    }
    void clearSeek() {
        requestId++;
        worker.post(() -> {
            if (previous != null)
                previous.close();
            previous = null;
            previousTarget = currentTarget = requested = -1;
        });
    }
    private void render() {
        scheduled.set(false);
        if (closed || state == 0)
            return;
        try {
            Image next = reader.acquireLatestImage();
            if (next != null) {
                if (current != null)
                    current.close();
                current = next;
                try (SyncFence fence = next.getFence()) {
                    if (fence.isValid() && !fence.awaitForever()) {
                        fail();
                        return;
                    }
                }
                lastFrame = Gallery.now();
                currentTarget = requested;
                requested = -1;
                frames++;
            }
            if (current == null && previous == null)
                return;
            long input = next != null ? gallery.seekInput.getAndSet(0) : 0;
            present(input, false);
        } catch (Exception e) {
            Log.e(Gallery.TAG, "Vulkan frame", e);
            fail();
        }
    }
    private void present(long input, boolean cached) {
        try (HardwareBuffer buffer = (current == null ? previous : current).getHardwareBuffer()) {
            if (buffer == null
                || draw(state, buffer, aspect, gallery.yaw, gallery.pitch, gallery.fov,
                       tile.vr ? 1f / tile.width : 0)
                    == 0) {
                fail();
                return;
            }
        }
        if (input != 0)
            Log.i(Gallery.TAG,
                "next_present_us=" + ((System.nanoTime() - input) / 1000) + " cached=" + cached);
        if (!shown) {
            try (SurfaceControl.Transaction tr = new SurfaceControl.Transaction()) {
                tr.setLayer(layer, 1).setVisibility(layer, true).apply();
            }
            shown = true;
            if (gallery.vk == this)
                gallery.received = true;
            report = Gallery.now();
            Log.i(Gallery.TAG, "vk_first_present_ms=" + (report - gallery.playStart));
        }
        draws++;
        long elapsed = Gallery.now() - report;
        if (elapsed >= 1000) {
            Log.i(Gallery.TAG, "vk_window_ms=" + elapsed + " frames=" + frames + " draws=" + draws);
            report = Gallery.now();
            frames = draws = 0;
        }
    }
    void attach(SurfaceControl parent) {
        worker.post(() -> {
            if (closed)
                return;
            try (SurfaceControl.Transaction tr = new SurfaceControl.Transaction()) {
                tr.reparent(layer, parent).apply();
            }
            request();
        });
    }
    void release() {
        closed = true;
        worker.post(() -> {
            try (SurfaceControl.Transaction tr = new SurfaceControl.Transaction()) {
                tr.reparent(layer, null).apply();
            }
            close(state);
            if (current != null)
                current.close();
            if (previous != null)
                previous.close();
            reader.close();
            surface.release();
            layer.release();
            thread.quitSafely();
        });
    }
}
