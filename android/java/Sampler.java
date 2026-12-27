package local.gallery;

import static android.opengl.GLES30.*;

import android.graphics.SurfaceTexture;
import android.media.*;
import android.net.Uri;
import android.util.Log;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.concurrent.*;

// Sparse sampling: submit one sync sample followed by EOS, drain, then flush.
// Cache only a scaled RGB texture. Decoded YUV stays in the producer's BufferQueue.
final class Sampler implements AutoCloseable {
    private final Gallery g;
    private final int generation;
    private MediaCodec codec;
    private final SurfaceTexture stream = new SurfaceTexture(false);
    private final Surface surface = new Surface(stream);
    private final MediaExtractor extractor = new MediaExtractor();
    private final Semaphore available = new Semaphore(0);
    private int width, height, rotation;
    private float displayRatio;
    private long duration;
    private boolean used, direct;

    Sampler(Gallery gallery, int job) {
        g = gallery;
        generation = job;
        stream.setOnFrameAvailableListener(st -> available.release(), g.ui);
    }
    static float display(MediaFormat format) {
        int w = format.getInteger(MediaFormat.KEY_WIDTH), h = format.getInteger(MediaFormat.KEY_HEIGHT);
        int rotation = format.getInteger(MediaFormat.KEY_ROTATION, 0);
        float raw = Feed.aspect(w, h, rotation, 1, 1);
        return Feed.display(Feed.aspect(w, h, rotation, format.getInteger("sar-width", 1),
                                format.getInteger("sar-height", 1)),
            raw > 1.8 && raw < 2.2);
    }
    void open(Uri file, boolean software) throws Exception {
        extractor.setDataSource(g, file, null);
        MediaFormat format = null;
        for (int i = 0; i < extractor.getTrackCount(); i++) {
            MediaFormat f = extractor.getTrackFormat(i);
            if (f.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                extractor.selectTrack(i);
                format = f;
                break;
            }
        }
        if (format == null)
            throw new IllegalArgumentException("Video track unavailable");
        width = format.getInteger(MediaFormat.KEY_WIDTH);
        height = format.getInteger(MediaFormat.KEY_HEIGHT);
        rotation = format.getInteger(MediaFormat.KEY_ROTATION, 0);
        displayRatio = display(format);
        duration = format.getLong(MediaFormat.KEY_DURATION);
        String mime = format.getString(MediaFormat.KEY_MIME);

        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (info.isEncoder() || !(software ? info.isSoftwareOnly() : info.isHardwareAccelerated()))
                continue;
            for (String type : info.getSupportedTypes())
                if (mime.equals(type) && info.getCapabilitiesForType(type).isFormatSupported(format)) {
                    codec = MediaCodec.createByCodecName(info.getName());
                    break;
                }
            if (codec != null)
                break;
        }
        // Some tablet decoders accept real streams beyond their advertised size/rate.
        if (codec == null && g.tablet && !software) {
            direct = true;
            codec = MediaCodec.createDecoderByType(mime);
            if (!codec.getCodecInfo().isHardwareAccelerated())
                throw new IllegalArgumentException("No hardware decoder");
        }
        if (codec == null)
            throw new IllegalArgumentException("No matching decoder");
        codec.configure(format, surface, null, 0);
        codec.start();
        Log.i(Gallery.TAG, "sampler=" + codec.getName() + " size=" + width + "x" + height);
    }
    Gallery.Tile frame(int index, int w, int h) throws Exception {
        if (used)
            codec.flush();
        used = true;
        extractor.seekTo(Feed.sampleUs(duration, index, g.animated), MediaExtractor.SEEK_TO_CLOSEST_SYNC);
        if ((extractor.getSampleFlags() & MediaExtractor.SAMPLE_FLAG_SYNC) == 0)
            throw new IllegalStateException("Missing sync sample");
        int slot = codec.dequeueInputBuffer(500000);
        if (slot < 0)
            throw new TimeoutException("Input");
        ByteBuffer data = codec.getInputBuffer(slot);
        int size = extractor.readSampleData(data, 0);
        if (size <= 0)
            throw new IllegalStateException("Empty sync sample");
        codec.queueInputBuffer(
            slot, 0, size, extractor.getSampleTime(), MediaCodec.BUFFER_FLAG_KEY_FRAME);
        slot = codec.dequeueInputBuffer(500000);
        if (slot < 0)
            throw new TimeoutException("EOS");
        codec.queueInputBuffer(slot, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        long deadline = Gallery.now() + 1000;
        while (g.generation == generation && Gallery.now() < deadline) {
            int out = codec.dequeueOutputBuffer(info, 10000);
            if (out < 0)
                continue;
            boolean ok = info.size > 0;
            codec.releaseOutputBuffer(out, ok);
            if (!ok)
                throw new IllegalStateException("Empty output");
            if (!available.tryAcquire(500, TimeUnit.MILLISECONDS))
                throw new TimeoutException("Surface");
            Gallery.Tile tile = new Gallery.Tile();
            tile.direct = direct;
            tile.ptsUs = info.presentationTimeUs;
            tile.ms = info.presentationTimeUs / 1000;
            tile.width = width;
            tile.height = height;
            tile.rotation = rotation;
            tile.ratio = Feed.aspect(width, height, rotation, 1, 1);
            tile.vr = tile.ratio > 1.8 && tile.ratio < 2.2;
            tile.display = displayRatio;
            FutureTask<Void> job = new FutureTask<>(() -> {
                if (generation == g.generation)
                    scale(tile, w, h);
                return null;
            });
            g.view.queueEvent(job);
            job.get();
            return tile;
        }
        throw new TimeoutException("Decode");
    }

    private void scale(Gallery.Tile t, int w, int h) {
        int[] name = {0};
        glActiveTexture(GL_TEXTURE1);
        glGenTextures(1, name, 0);
        stream.attachToGLContext(name[0]);
        try {
            stream.updateTexImage();
            float[] transform = new float[16];
            stream.getTransformMatrix(transform);
            render(g, t, w, h, transform, 0);
        } finally {
            glActiveTexture(GL_TEXTURE1);
            stream.detachFromGLContext();
        }
    }

    static void render(Gallery g, Gallery.Tile t, int boxW, int boxH, float[] transform, int source) {
        int[] size = t.size(boxW, boxH), fbo = {0};
        int w = t.tw = size[0], h = t.th = size[1];
        glActiveTexture(GL_TEXTURE0);
        try {
            t.epoch = g.glEpoch;
            t.texture = g.texture(GL_TEXTURE_2D);
            glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, w, h);
            glGenFramebuffers(1, fbo, 0);
            glBindFramebuffer(GL_FRAMEBUFFER, fbo[0]);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t.texture, 0);
            glBindTexture(GL_TEXTURE_2D, source);
            glViewport(0, 0, w, h);
            // FBO row zero must contain the top row, before applying the producer transform.
            glUniform2f(g.cropLoc, 1, -1);
            glUniform3f(g.anglesLoc, 0, 0, 1.465f);
            glUniform1i(g.vrLoc, t.vr ? 1 : 0);
            glUniform1i(g.videoLoc, transform != null ? 1 : 0);
            if (transform != null)
                glUniformMatrix4fv(g.xfLoc, 1, false, transform, 0);
            boolean measure = g.beginTimer(t.vr);
            glDrawArrays(GL_TRIANGLES, 0, 3);
            if (measure)
                glEndQuery(0x88BF);
        } finally {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glDeleteFramebuffers(1, fbo, 0);
        }
    }
    public void close() {
        if (codec != null)
            codec.release();
        extractor.release();
        surface.release();
        stream.release();
    }
}
