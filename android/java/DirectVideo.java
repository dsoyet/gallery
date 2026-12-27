package local.gallery;

import android.media.*;
import android.net.Uri;
import android.util.Log;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicInteger;

// For streams decoded successfully by MIME despite failing codec capability lookup.
// MediaPlayer keeps the audio clock. Only the video track needs explicit decoding.
final class DirectVideo implements Runnable {
    private final Gallery gallery;
    private final MediaPlayer clock;
    private final Uri source;
    private final Surface surface;
    final AtomicInteger target = new AtomicInteger(-1);

    DirectVideo(Gallery g, Uri file, Surface output) {
        gallery = g;
        clock = g.player;
        source = file;
        surface = output;
    }

    // Android extractors deliver Annex B. TRAIL_N pictures are never references.
    private static boolean disposable(ByteBuffer data, int size) {
        return size >= 6 && data.get(0) == 0 && data.get(1) == 0 && data.get(2) == 0
            && data.get(3) == 1 && (data.get(4) & 0x7e) == 0;
    }

    public void run() {
        MediaExtractor ex = new MediaExtractor();
        MediaCodec codec = null;
        boolean hevc = false;
        try {
            ex.setDataSource(gallery, source, null);
            for (int i = 0; i < ex.getTrackCount(); i++) {
                MediaFormat format = ex.getTrackFormat(i);
                String mime = format.getString(MediaFormat.KEY_MIME);
                if (!mime.startsWith("video/"))
                    continue;
                hevc = MediaFormat.MIMETYPE_VIDEO_HEVC.equals(mime);
                ex.selectTrack(i);
                codec = MediaCodec.createDecoderByType(mime);
                format.setInteger(MediaFormat.KEY_PRIORITY, 0);
                format.setFloat(MediaFormat.KEY_OPERATING_RATE, format.getNumber(MediaFormat.KEY_FRAME_RATE, 60).floatValue());
                codec.configure(format, surface, null, 0);
                codec.start();
                Log.i(Gallery.TAG, "direct=" + codec.getName());
                break;
            }
            if (codec == null)
                throw new IllegalStateException("Missing video track");
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            int count = 0;
            boolean first = false, eos = false, started = false;
            while (gallery.player == clock) {
                int ms = target.getAndSet(-1);
                if (ms >= 0) {
                    if (started)
                        codec.flush();
                    ex.seekTo(ms * 1000L, MediaExtractor.SEEK_TO_CLOSEST_SYNC);
                    long sync = ex.getSampleTime();
                    if (sync < 0)
                        throw new IllegalStateException("Missing sync point");
                    gallery.ui.post(() -> {
                        if (gallery.player == clock)
                            clock.seekTo(sync / 1000, MediaPlayer.SEEK_CLOSEST);
                    });
                    started = first = true;
                    eos = false;
                }
                if (!first && (!started || !clock.isPlaying())) {
                    Thread.sleep(8);
                    continue;
                }
                int input = eos ? -1 : codec.dequeueInputBuffer(1000);
                if (input >= 0) {
                    ByteBuffer data = codec.getInputBuffer(input);
                    int bytes = ex.readSampleData(data, 0);
                    if (hevc && !first && disposable(data, bytes)) {
                        // Leave enough time for queued input and frame reordering at 8K.
                        long deadline = clock.getCurrentPosition() * 1000L + 180000;
                        while (ex.getSampleTime() < deadline && disposable(data, bytes)) {
                            ex.advance();
                            data.clear();
                            bytes = ex.readSampleData(data, 0);
                        }
                    }
                    eos = bytes < 0;
                    codec.queueInputBuffer(input, 0, Math.max(0, bytes), eos ? 0 : ex.getSampleTime(),
                        eos ? MediaCodec.BUFFER_FLAG_END_OF_STREAM : ex.getSampleFlags() & 1);
                    if (!eos)
                        ex.advance();
                }
                int out = codec.dequeueOutputBuffer(info, input >= 0 ? 0 : 5000);
                if (out < 0)
                    continue;
                long delay = 0;
                while (!first && gallery.player == clock && target.get() < 0) {
                    delay = info.presentationTimeUs / 1000 - clock.getCurrentPosition();
                    if (delay <= 0)
                        break;
                    Thread.sleep(Math.min(delay, 8));
                }
                if (gallery.bench && ++count % 60 == 0)
                    Log.i(Gallery.TAG, "video_delay_ms=" + delay);
                boolean render = info.size > 0 && target.get() < 0;
                codec.releaseOutputBuffer(out, render);
                if (render)
                    first = false;
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0)
                    started = false;
            }
        } catch (Exception e) {
            gallery.ui.post(() -> {
                if (gallery.player == clock) {
                    Log.w(Gallery.TAG, "Video decoder stopped", e);
                    gallery.stop();
                }
            });
        } finally {
            if (codec != null)
                codec.release();
            ex.release();
            surface.release();
        }
    }
}
