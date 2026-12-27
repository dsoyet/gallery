package local.gallery;

import static android.opengl.GLES30.*;

import android.app.Activity;
import android.content.*;
import android.content.pm.ActivityInfo;
import android.database.Cursor;
import android.graphics.*;
import android.media.*;
import android.net.Uri;
import android.opengl.*;
import android.os.*;
import android.provider.DocumentsContract;
import android.util.Log;
import android.view.*;
import android.widget.OverScroller;
import java.io.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.opengles.GL10;

public class Gallery extends Activity implements GLSurfaceView.Renderer {
    static {
        System.loadLibrary("gallery");
    }

    static native int target(int pos, int dir, int duration);
    static final String TAG = "GalleryBench";
    static long now() {
        return SystemClock.elapsedRealtime();
    }
    final long launch = now();
    final Handler ui = new Handler(Looper.getMainLooper());
    final ThreadPoolExecutor io =
        new ThreadPoolExecutor(1, 1, 0, TimeUnit.SECONDS, new ArrayBlockingQueue<>(64));
    GLSurfaceView view;
    List<Uri> files = Collections.emptyList();
    int selected = -1, phase;
    Feed feed = new Feed(0);
    OverScroller fling;
    VelocityTracker velocity;
    int lastFling;
    final BitSet sampling = new BitSet();
    int displayMode;
    boolean tablet;
    float refreshRate = 144;
    int columns = 2;
    int glEpoch;
    final ExecutorService headers = Executors.newSingleThreadExecutor();
    boolean probing;
    final BitSet probed = new BitSet();
    int cropLoc, anglesLoc, vrLoc, videoLoc, xfLoc;
    final BitSet failed = new BitSet();
    static final int CAPACITY = 108;
    boolean pressure;
    int timer;
    boolean timing, timedVr;
    long turnStart;
    volatile Frame previousFrame;
    volatile Frame frame = new Frame(new Tile[0], new int[0], 0, 0, false, 0, 0);
    static final class Frame {
        final Tile[] tiles;
        final int[] heights;
        final int first, offset, grid;
        final boolean preview;
        final long turn;
        Frame(Tile[] t, int[] h, int i, int y, boolean p, long time, int columns) {
            grid = p ? 0 : columns;
            tiles = t;
            heights = h;
            first = i;
            offset = y;
            preview = p;
            turn = time;
        }
    }
    boolean animated, active;
    volatile int generation;
    static class Tile {
        long ms;
        float ratio, display;
        int width, height, rotation;
        boolean vr, direct;
        int texture, epoch, tw, th;
        long ptsUs;
        int[] size(int w, int h) {
            boolean swap = rotation % 180 != 0;
            return Feed.texture(swap ? height : width, swap ? width : height, display, vr, w, h);
        }
        boolean fits(int w, int h) {
            int[] d = size(w, h);
            return tw >= d[0] && th >= d[1];
        }
    }
    final LinkedHashMap<Integer, Tile> cache = new LinkedHashMap<>(128, .75f, true);

    volatile float yaw, pitch, fov = 1.465f;
    volatile MediaPlayer player;
    DirectVideo direct;
    volatile Vulkan vk;
    boolean disableVk;
    volatile SurfaceTexture output;
    volatile boolean ready, received;
    boolean paused, seeking;
    final Runnable firstFrameTimeout = () -> {
        if (player != null && active && !received && !paused) {
            Log.w(TAG, "No video output");
            stop();
        }
    };
    int pending = -1, logical;
    long seekStart, playStart;
    final AtomicLong seekInput = new AtomicLong();
    volatile boolean bench;
    long lastTurn;
    boolean firstComplete;
    final AtomicBoolean available = new AtomicBoolean();
    final float[] matrix = new float[16];
    int program, external, width, height;
    boolean showing;
    long frames, draws, report;

    public void onCreate(Bundle b) {
        super.onCreate(b);
        bench = getIntent().getBooleanExtra("bench", false);
        tablet = getResources().getConfiguration().smallestScreenWidthDp >= 600;
        int workers = tablet ? 4 : 2;
        io.setMaximumPoolSize(workers);
        io.setCorePoolSize(workers);
        if (tablet && bench && getIntent().getIntExtra("grid", 2) == 3)
            columns = 3;
        setRequestedOrientation(tablet ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                                       : ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT);
        fling = new OverScroller(this);
        animated = getIntent().getBooleanExtra("animated", !bench);
        view = new GLSurfaceView(this);
        view.setEGLContextClientVersion(3);
        view.setPreserveEGLContextOnPause(true);
        view.setRenderer(this);
        view.setRenderMode(GLSurfaceView.RENDERMODE_WHEN_DIRTY);
        view.setOnTouchListener((v, e) -> touch(e));
        setContentView(view);
        Display screen = getDisplay();
        Display.Mode current = screen.getMode();
        if (tablet) {
            refreshRate = current.getRefreshRate();
            for (Display.Mode mode : screen.getSupportedModes())
                if (mode.getPhysicalWidth() == current.getPhysicalWidth()
                    && mode.getPhysicalHeight() == current.getPhysicalHeight())
                    refreshRate = Math.max(refreshRate, mode.getRefreshRate());
        }
        if (bench)
            refreshRate = getIntent().getIntExtra("hz", Math.round(refreshRate));
        for (Display.Mode mode : screen.getSupportedModes()) {
            if (mode.getPhysicalWidth() == current.getPhysicalWidth()
                && mode.getPhysicalHeight() == current.getPhysicalHeight()
                && Math.abs(mode.getRefreshRate() - refreshRate) < 0.1f) {
                WindowManager.LayoutParams params = getWindow().getAttributes();
                displayMode = mode.getModeId();
                params.preferredDisplayModeId = displayMode;
                getWindow().setAttributes(params);
                break;
            }
        }
        if (bench)
            io.execute(() -> {
                for (MediaCodecInfo info :
                    new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                    if (info.isEncoder() || !info.isHardwareAccelerated())
                        continue;
                    for (String mime : info.getSupportedTypes()) {
                        if (!mime.equals("video/avc") && !mime.equals("video/hevc")
                            && !mime.equals("video/av01"))
                            continue;
                        MediaCodecInfo.CodecCapabilities caps = info.getCapabilitiesForType(mime);
                        MediaCodecInfo.VideoCapabilities video = caps.getVideoCapabilities();
                        Log.i(TAG,
                            "codec=" + info.getName() + " instances=" + caps.getMaxSupportedInstances()
                                + " 4k60=" + video.areSizeAndRateSupported(3840, 2160, 60)
                                + " 6k30=" + video.areSizeAndRateSupported(6144, 3072, 30)
                                + " 8k60=" + video.areSizeAndRateSupported(7680, 4320, 60));
                    }
                }
            });
        getWindow().getInsetsController().setSystemBarsBehavior(2);
        getWindow().getInsetsController().hide(WindowInsets.Type.systemBars());
        if (bench) {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            String folder = getIntent().getStringExtra("initial");
            if (folder == null) {
                scan(null);
            } else {
                Intent picker = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                picker.putExtra(DocumentsContract.EXTRA_INITIAL_URI,
                    DocumentsContract.buildDocumentUri("com.android.externalstorage.documents", "primary:" + folder));
                startActivityForResult(picker, 1);
            }
        } else {
            String saved = getPreferences(0).getString("tree", null);
            if (saved == null)
                pick();
            else
                scan(Uri.parse(saved));
        }
    }
    Uri currentTree;
    void pick() {
        startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), 1);
    }
    protected void onActivityResult(int request, int result, Intent data) {
        Uri tree = result == RESULT_OK && data != null ? data.getData() : null;
        if (tree == null) {
            if (currentTree == null)
                finish();
            return;
        }
        if (tree.equals(currentTree))
            return;
        if (bench) {
            // A real-media benchmark uses only the temporary system picker grant.
            scan(tree);
            return;
        }
        try {
            getContentResolver().takePersistableUriPermission(
                tree, Intent.FLAG_GRANT_READ_URI_PERMISSION);
        } catch (SecurityException e) {
            Log.w(TAG, "Read grant unavailable");
            if (currentTree == null)
                finish();
            return;
        }
        Uri old = currentTree;
        getPreferences(0).edit().putString("tree", tree.toString()).apply();
        scan(tree);
        if (old != null) {
            try {
                getContentResolver().releasePersistableUriPermission(
                    old, Intent.FLAG_GRANT_READ_URI_PERMISSION);
            } catch (SecurityException ignored) { /* Already revoked. */ }
        }
    }
    void scan(Uri tree) {
        currentTree = tree;
        resetJobs();
        files = Collections.emptyList();
        feed = new Feed(0);
        probing = false;
        probed.clear();
        failed.clear();
        phase = 0;
        previousFrame = null;
        refresh();
        cache.values().forEach(this::discard);
        cache.clear();
        pressure = false;
        headers.execute(() -> {
            TreeMap<String, Uri> found = new TreeMap<>();
            try {
                if (tree == null) {
                    File dir = new File(getExternalFilesDir(null), "fixtures");
                    dir.mkdirs();
                    File[] clips = dir.listFiles();
                    if (clips != null)
                        for (File f : clips)
                            if (f.isFile()
                                && f.getName().startsWith(getIntent().getStringExtra("prefix") == null
                                        ? ""
                                        : getIntent().getStringExtra("prefix")))
                                found.put(f.getName(), Uri.fromFile(f));
                } else {
                    Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(
                        tree, DocumentsContract.getTreeDocumentId(tree));
                    try (Cursor c = getContentResolver().query(children,
                             new String[] {"document_id", "_display_name", "mime_type"}, null, null,
                             null)) {
                        while (c.moveToNext())
                            if (c.getString(2).startsWith("video/"))
                                found.put(c.getString(1) + "\n" + c.getString(0),
                                    DocumentsContract.buildDocumentUriUsingTree(tree, c.getString(0)));
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "Directory unavailable", e);
                ui.post(() -> {
                    if (!isDestroyed()) {
                        currentTree = null;
                        pick();
                    }
                });
                return;
            }
            Log.i(TAG, "files=" + found.size());
            ui.post(() -> {
                if (!isDestroyed()) {
                    files = new ArrayList<>(found.values());
                    feed = new Feed(files.size());
                    if (tablet)
                        feed.grid = columns;
                    if (view.getWidth() > 0 && (tablet || view.getWidth() < view.getHeight()))
                        feed.size(view.getWidth(), view.getHeight());
                    load();
                }
            });
        });
    }
    void refresh() {
        boolean preview = selected >= 0;
        int start = preview ? selected : feed.first;
        int n = preview ? 1 : feed.end - start;
        Tile[] list = new Tile[n];
        int[] heights = tablet ? null : new int[n];
        for (int i = 0; i < n; i++) {
            int index = start + i, key = index * 10;
            Tile t = cache.get(key + phase);
            list[i] = t == null ? cache.get(key) : t;
            if (!tablet)
                heights[i] = feed.pixels(index);
        }
        frame = new Frame(list, heights, start, feed.offset, preview, turnStart, feed.grid);
        view.requestRender();
    }

    void resetJobs() {
        generation++;
        sampling.clear();
        io.getQueue().clear();
    }
    void load() {
        refresh();
        if (selected < 0)
            trim();
        schedule();
    }

    // Read only track headers. Keep the current row anchored while resolving nearby heights.
    void probe() {
        if (tablet || probing || selected >= 0 || !active || feed.width == 0 || files.isEmpty())
            return;
        int direction = feed.direction;
        for (int j = 0; j < feed.end - feed.first + 8; j++) {
            int i = direction > 0 ? feed.first + j : feed.end - 1 - j;
            if (i < 0 || i >= files.size())
                break;
            if (probed.get(i) || feed.ratios[i] > 0 || sampling.get(i))
                continue;
            probed.set(i);
            probing = true;
            Feed owner = feed;
            Uri file = files.get(i);
            headers.execute(() -> {
                float ratio = 0;
                try (MediaExtractorHandle h = new MediaExtractorHandle()) {
                    h.ex.setDataSource(this, file, null);
                    for (int track = 0; track < h.ex.getTrackCount(); track++) {
                        MediaFormat f = h.ex.getTrackFormat(track);
                        if (f.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                            ratio = Sampler.display(f);
                            break;
                        }
                    }
                } catch (Exception ignored) { /* sampler handles unsupported files */
                }
                float result = ratio;
                ui.post(() -> {
                    if (isDestroyed() || feed != owner)
                        return;
                    probing = false;
                    if (result > 0 && feed.ratios[i] == 0) {
                        feed.ratios[i] = result;
                        if (i >= feed.first && i < feed.end && selected < 0) {
                            feed.move(0);
                            load();
                        }
                    }
                    probe();
                });
            });
            return;
        }
    }

    // Bounded active batches, no backlog. Re-evaluate the viewport after every completion.
    void schedule() {
        if (!active || player != null || feed.width == 0 || files.isEmpty() || feed.end == feed.first)
            return;
        int lo = selected < 0 ? feed.first : selected, hi = selected < 0 ? feed.end : selected + 1;
        int dir = feed.direction;
        int ahead = selected < 0 ? (tablet ? feed.pageSize() : 3) : 0;
        int visible = sampling.nextSetBit(lo);
        if (!sampling.isEmpty() && (visible < 0 || visible >= hi) && missingFirst(lo, hi))
            resetJobs();
        while (sampling.cardinality() < io.getCorePoolSize()) {
            int count = sampling.cardinality();
            enqueue(lo, hi, dir, ahead);
            if (sampling.cardinality() == count)
                break;
        }
    }
    void enqueue(int lo, int hi, int dir, int ahead) {
        if (selected >= 0) {
            // Upgrade the displayed sample first. Only prepare the next turn.
            int shown = cache.containsKey(selected * 10 + phase) ? phase : 0;
            if (!start(selected, shown) && animated)
                start(selected, (phase + 1) % 10);
            return;
        }
        for (int i = lo; i < hi; i++)
            if (start(i, 0)) {
                probe();
                return;
            }
        probe();
        if (tablet && (velocity != null || !fling.isFinished()))
            return;
        if (pressure) {
            if (animated && fling.isFinished() && velocity == null)
                for (int delta = 0; delta <= 1; delta++)
                    for (int i = lo; i < hi; i++)
                        if (cache.containsKey(i * 10) && start(i, (phase + delta) % 10))
                            return;
            return;
        }
        for (int j = 0; j < ahead; j++)
            if (start(dir > 0 ? hi + j : lo - 1 - j, 0))
                return;
        if (start(dir > 0 ? lo - 1 : hi, 0))
            return;
        if (animated && fling.isFinished() && velocity == null) {
            // Reserve the first image of each visible and prefetched row.
            int batches = Math.min(3, Math.max(0, (CAPACITY - (hi - lo) - 4) / (3 * (hi - lo))));
            for (int f = 1; f <= 3 * batches; f += 3)
                for (int i = lo; i < hi; i++)
                    if (cache.containsKey(i * 10) && start(i, f))
                        return;
        }
    }
    boolean missingFirst(int lo, int hi) {
        for (int i = lo; i < hi; i++)
            if (!cache.containsKey(i * 10) && !failed.get(i * 10))
                return true;
        return false;
    }
    boolean start(int index, int slot) {
        if (index < 0 || index >= files.size() || sampling.get(index))
            return false;
        int key = index * 10 + slot;
        int n = selected >= 0 ? 1 : columns;
        int w = tablet ? (feed.width + n - 1) / n : selected >= 0 ? feed.height : feed.width;
        int h = tablet ? (feed.height + n - 1) / n : selected >= 0 ? feed.width : 0;
        int bits = 0;
        for (int k = 0; k < (selected >= 0 || pressure || slot == 0 ? 1 : 3); k++)
            if (!failed.get(key + k) && (!cache.containsKey(key + k) || !cache.get(key + k).fits(w, h)))
                bits |= 1 << k;
        if (bits == 0)
            return false;
        int g = generation, mask = bits;
        Uri file = files.get(index);
        sampling.set(index);
        io.execute(() -> {
            int missing = sample(g, file, key, mask, w, h);
            ui.post(() -> {
                if (g != generation)
                    return;
                sampling.clear(index);
                // A successfully published tile may already have been evicted.
                for (int k = 0; k < 3; k++)
                    if ((missing & (1 << k)) != 0)
                        failed.set(key + k);
                schedule();
            });
        });
        return true;
    }
    // Keep dynamic frames for the viewport and one neighbour on each side.
    // First frames are cheaper to retain and useful on a quick reversal.
    void trim() {
        Iterator<Map.Entry<Integer, Tile>> it = cache.entrySet().iterator();
        while (it.hasNext()) {
            Map.Entry<Integer, Tile> entry = it.next();
            int key = entry.getKey(), i = key / 10;
            int margin = tablet ? (key % 10 == 0 ? feed.pageSize() : 0) : (key % 10 == 0 ? 8 : 1);
            if (i < feed.first - margin || i >= feed.end + margin) {
                discard(entry.getValue());
                it.remove();
            }
        }
    }
    // On pressure keep the visible cover, current and next turn. Never refill
    // evicted background batches until the working set shrinks.
    void limitCache() {
        long bytes = 0, budget = (tablet ? 512L : 320L) << 20;
        for (Tile t : cache.values())
            bytes += 4L * t.tw * t.th;
        if (bytes < budget * 3 / 4 && cache.size() < CAPACITY * 3 / 4)
            pressure = false;
        for (int pass = 0; pass < 2 && (bytes > budget || cache.size() > CAPACITY); pass++) {
            pressure = true;
            Iterator<Map.Entry<Integer, Tile>> it = cache.entrySet().iterator();
            while ((bytes > budget || cache.size() > CAPACITY) && it.hasNext()) {
                Map.Entry<Integer, Tile> entry = it.next();
                int index = entry.getKey() / 10, slot = entry.getKey() % 10;
                if (index == selected || (index >= feed.first && index < feed.end)) {
                    if (pass == 0 || slot == 0 || slot == phase || slot == (phase + 1) % 10)
                        continue;
                }
                Tile tile = entry.getValue();
                bytes -= 4L * tile.tw * tile.th;
                it.remove();
                discard(tile);
            }
        }
    }
    void discard(Tile t) {
        if (t != null)
            view.queueEvent(() -> {
                if (t.texture != 0 && t.epoch == glEpoch)
                    glDeleteTextures(1, new int[] {t.texture}, 0);
            });
    }
    void publish(int g, int key, Tile t) {
        ui.post(() -> {
            if (g != generation) {
                discard(t);
                return;
            }
            int i = key / 10;
            boolean geometryChanged = !tablet && feed.ratios[i] == 0 && i >= feed.first && i < feed.end;
            if (feed.ratios[i] == 0) {
                feed.ratios[i] = t.display;
                feed.move(0);
            }
            Tile old = cache.get(key);
            if (old != null && old.ptsUs != t.ptsUs) {
                discard(t);
                failed.set(key);
                return;
            }
            discard(cache.put(key, t));
            limitCache();
            if (geometryChanged && selected < 0)
                load();
            else if ((selected < 0 ? i >= feed.first && i < feed.end : i == selected)
                && (key % 10 == phase || key % 10 == 0))
                refresh();
            if (bench && selected == i)
                Log.i(TAG, "upgrade_ms=" + (System.nanoTime() - turnStart) / 1000000
                    + " slot=" + key % 10 + " pts_us=" + t.ptsUs);
            if (bench)
                Log.i(TAG,
                    "tile=" + key + " elapsed_ms=" + (now() - launch) + " cache=" + cache.size()
                        + " tex=" + t.tw + "x" + t.th + " ratio=" + t.ratio + " pts_ms=" + t.ms);
        });
    }
    int sample(int g, Uri file, int start, int mask, int w, int height) {
        if (g != generation)
            return mask;
        String mode = getIntent().getStringExtra("sampler");
        if (!"system".equals(mode)) {
            try (Sampler sampler = new Sampler(this, g)) {
                sampler.open(file, "software".equals(mode));
                for (int offset = 0; offset < 3 && g == generation; offset++) {
                    if ((mask & (1 << offset)) == 0)
                        continue;
                    int key = start + offset;
                    publish(g, key, sampler.frame(key % 10, w, height));
                    mask &= ~(1 << offset);
                }
                return mask;
            } catch (Exception e) {
                if (g == generation)
                    Log.w(TAG, "System sampler fallback", e);
            }
        }
        if (g != generation)
            return mask;
        try (MediaMetadataRetriever r = new MediaMetadataRetriever();
            MediaExtractorHandle h = new MediaExtractorHandle()) {
            r.setDataSource(this, file);

            long duration = Long.parseLong(r.extractMetadata(9));
            MediaExtractor ex = h.ex;
            float display = 0;
            ex.setDataSource(this, file, null);
            for (int i = 0; i < ex.getTrackCount(); i++)
                if (ex.getTrackFormat(i).getString("mime").startsWith("video/")) {
                    ex.selectTrack(i);
                    display = Sampler.display(ex.getTrackFormat(i));
                    break;
                }
            for (int offset = 0; offset < 3 && generation == g; offset++) {
                if ((mask & (1 << offset)) == 0)
                    continue;
                int key = start + offset;
                ex.seekTo(Feed.sampleUs(duration * 1000, key % 10, animated), MediaExtractor.SEEK_TO_CLOSEST_SYNC);
                long pts = ex.getSampleTime();
                if (pts < 0) {
                    Log.w(TAG, "Missing sync frame");
                    return mask;
                }
                Tile t = new Tile();
                t.ms = pts / 1000;
                t.width = Integer.parseInt(r.extractMetadata(18));
                t.height = Integer.parseInt(r.extractMetadata(19));
                t.rotation = Integer.parseInt(r.extractMetadata(24));
                t.ptsUs = pts;
                Bitmap bitmap = r.getFrameAtTime(pts, MediaMetadataRetriever.OPTION_CLOSEST_SYNC);
                if (bitmap == null) {
                    Log.w(TAG, "No bitmap");
                    return mask;
                }
                t.ratio = Feed.aspect(t.width, t.height, t.rotation, 1, 1);
                t.vr = t.ratio > 1.8 && t.ratio < 2.2;
                t.display = display > 0 ? display : Feed.display(t.ratio, t.vr);
                FutureTask<Void> upload = new FutureTask<>(() -> {
                    if (generation == g) {
                        glActiveTexture(GL_TEXTURE0);
                        int source = texture(GL_TEXTURE_2D);
                        try {
                            GLUtils.texImage2D(GL_TEXTURE_2D, 0, bitmap, 0);
                            Sampler.render(this, t, w, height, null, source);
                        } finally {
                            glDeleteTextures(1, new int[]{source}, 0);
                        }
                    }
                    return null;
                });
                view.queueEvent(upload);
                upload.get();
                bitmap.recycle();
                publish(g, key, t);
                mask &= ~(1 << offset);
            }
        } catch (Exception e) {
            Log.w(TAG, "Sample failed " + start, e);
        }
        return mask;
    }
    static class MediaExtractorHandle implements AutoCloseable {
        MediaExtractor ex = new MediaExtractor();
        public void close() {
            ex.release();
        }
    }
    final Runnable tick = new Runnable() {
        public void run() {
            if (player == null && animated) {
                phase = (phase + 1) % 10;
                refresh();
                schedule();
            }
            if (active && animated)
                ui.postDelayed(this, 3000);
        }
    };
    void fallback() {
        Log.w(TAG, "Switching to external GLES");
        disableVk = true;
        stop();
        play();
    }
    void redraw() {
        if (vk != null)
            vk.request();
        else
            view.requestRender();
    }
    void play() {
        if (output == null || frame.tiles.length != 1 || frame.tiles[0] == null)
            return;
        resetJobs();
        yaw = pitch = 0;
        fov = 1.465f;
        received = false;
        playStart = now();
        MediaPlayer p = player = new MediaPlayer();
        Tile t = frame.tiles[0];
        if (Build.VERSION.SDK_INT >= 33 && !disableVk && t.rotation == 0
            && !getIntent().getBooleanExtra("gles", false)) {
            try {
                vk = new Vulkan(this, t);
                if (!t.direct)
                    p.setSurface(vk.input());
            } catch (RuntimeException e) {
                Log.w(TAG, "Vulkan initialization", e);
                if (vk != null)
                    vk.release();
                vk = null;
            }
        }
        if (t.direct) {
            direct = new DirectVideo(this, files.get(selected),
                vk == null ? new Surface(output) : vk.input());
            io.execute(direct);
        } else if (vk == null) {
            Surface surface = new Surface(output);
            p.setSurface(surface);
            surface.release();
        }
        if (bench && getIntent().getBooleanExtra("loop", false))
            p.setLooping(true);
        p.setOnErrorListener((m, a, b) -> {
            if (player == m) {
                Log.w(TAG, "Playback error " + a + "/" + b);
                if (vk != null)
                    fallback();
                else
                    stop();
            }
            return true;
        });
        p.setOnCompletionListener(m -> {
            if (player == m)
                stop();
        });
        p.setOnPreparedListener(m -> {
            if (player != m)
                return;
            ready = true;
            ui.postDelayed(firstFrameTimeout, 5000);
            logical = (int) t.ms;
            if (direct != null || logical > 0)
                seek(logical);
            else if (active && !paused)
                m.start();
        });
        p.setOnSeekCompleteListener(m -> {
            if (player != m)
                return;
            if (pending >= 0) {
                int next = pending;
                pending = -1;
                seek(next);
                return;
            }
            seeking = false;
            Log.i(
                TAG, "seek_callback_ms=" + (now() - seekStart) + " position=" + m.getCurrentPosition());
            if (!paused && active && !held)
                m.start();
        });
        Uri source = files.get(selected);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        io.execute(() -> {
            try {
                ParcelFileDescriptor fd = getContentResolver().openFileDescriptor(source, "r");
                if (fd == null)
                    throw new FileNotFoundException();
                ui.post(() -> {
                    try (fd) {
                        if (player != p)
                            return;
                        p.setDataSource(fd.getFileDescriptor());
                        p.prepareAsync();
                    } catch (Exception e) {
                        Log.w(TAG, "Prepare failed", e);
                        if (player == p)
                            stop();
                    }
                });
            } catch (Exception e) {
                Log.w(TAG, "Open failed", e);
                ui.post(() -> {
                    if (player == p)
                        stop();
                });
            }
        });
    }
    void seek(int ms) {
        seeking = true;
        seekStart = now();
        if (direct != null)
            direct.target.set(ms);
        else
            player.seekTo(ms, MediaPlayer.SEEK_CLOSEST_SYNC);
    }
    void jump(int d) {
        if (!ready)
            return;
        if (bench)
            seekInput.set(System.nanoTime());
        if (!seeking && !held)
            logical = player.getCurrentPosition();
        logical = target(logical, d, player.getDuration());
        if (vk != null && paused && !getIntent().getBooleanExtra("uncached", false)) {
            if (!seeking)
                vk.pausedSeek(logical, !held);
            else
                vk.clearSeek();
        }
        if (player.isPlaying())
            player.pause();
        if (seeking)
            pending = logical;
        else
            seek(logical);
    }
    void stop() {
        cancel();
        ui.removeCallbacks(firstFrameTimeout);
        ready = false;
        MediaPlayer p = player;
        player = null;
        direct = null;
        if (p != null)
            p.release();
        if (vk != null) {
            vk.release();
            vk = null;
        } else {
            output.setOnFrameAvailableListener(null);
            SurfaceTexture previous = output;
            output = null;
            view.queueEvent(() -> {
                previous.release();
                glDeleteTextures(1, new int[] {external}, 0);
                createOutput();
            });
        }
        seekInput.set(0);
        if (bench)
            Log.i(TAG, "play_exit");
        paused = seeking = false;
        pending = -1;
        yaw = pitch = 0;
        fov = 1.465f;
        if (!bench)
            getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        load();
    }
    public void onBackPressed() {
        if (player != null)
            stop();
        else if (selected >= 0) {
            rotate(-1);
        } else
            finish();
    }
    protected void onPause() {
        active = false;
        stopScroll();
        cancel();
        ui.removeCallbacks(tick);
        ui.removeCallbacks(firstFrameTimeout);
        if (ready && player.isPlaying())
            player.pause();
        view.onPause();
        super.onPause();
    }
    protected void onResume() {
        super.onResume();
        active = true;
        view.onResume();
        schedule();
        if (ready && !paused && !seeking) {
            player.start();
            if (!received)
                ui.postDelayed(firstFrameTimeout, 5000);
        }
        if (animated)
            ui.postDelayed(tick, 3000);
    }
    protected void onDestroy() {
        generation++;
        io.shutdownNow();
        headers.shutdownNow();
        ui.removeCallbacks(repeat);
        ui.removeCallbacks(tick);
        if (player != null)
            player.release();
        if (vk != null) {
            vk.release();
            vk = null;
        }
        player = null;
        if (output != null)
            output.release();
        super.onDestroy();
    }
    float x, y, lastX, lastY, span;
    int edge;
    boolean moved, multi, held;
    final Runnable repeat = new Runnable() {
        public void run() {
            jump(edge);
            held = true;
            ui.postDelayed(this, 150);
        }
    };
    void cancel() {
        ui.removeCallbacks(repeat);
        if (held && active && ready && !paused && !seeking)
            player.start();
        held = false;
    }
    void rotate(int index) {
        stopScroll();
        previousFrame = tablet ? null : frame;
        resetJobs();
        selected = index;
        turnStart = System.nanoTime();
        WindowManager.LayoutParams params = getWindow().getAttributes();
        params.preferredDisplayModeId = tablet || index < 0 ? displayMode : 0;
        getWindow().setAttributes(params);
        if (bench)
            Log.i(TAG,
                "rotate=" + index + " anchor=" + feed.first + " offset=" + feed.offset
                    + " cache=" + cache.size());
        load();
        if (!tablet)
            setRequestedOrientation(index < 0 ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                                          : ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
    }
    final Runnable chooseFolder = () -> {
        if (active && velocity != null && !multi && !moved && selected < 0) {
            stopScroll();
            pick();
        }
    };
    void stopScroll() {
        ui.removeCallbacks(chooseFolder);
        if (velocity != null) {
            velocity.recycle();
            velocity = null;
        }
        fling.forceFinished(true);
        view.removeCallbacks(advance);
    }
    boolean scroll(int pixels) {
        int first = feed.first, end = feed.end, dir = feed.direction;
        if (!feed.move(pixels))
            return false;
        if (tablet && bench && feed.offset == 0)
            turnStart = settleStart;
        if (first != feed.first || end != feed.end) {
            load();
        } else {
            Frame old = frame;
            frame = new Frame(old.tiles, old.heights, first, feed.offset, false, turnStart, feed.grid);
            view.requestRender();
            if (dir != feed.direction)
                schedule();
        }
        return true;
    }
    final Runnable advance = new Runnable() {
        public void run() {
            if (!fling.isFinished() && fling.computeScrollOffset()) {
                int pos = fling.getCurrY(), delta = pos - lastFling;
                lastFling = pos;
                if (delta == 0 || scroll(delta)) {
                    view.postOnAnimation(this);
                    return;
                }
            }
            fling.forceFinished(true);
            schedule();
        }
    };
    long settleStart;
    void settle(int speed) {
        if (bench)
            settleStart = System.nanoTime();
        int delta = feed.snap(speed);
        if (delta != 0) {
            lastFling = 0;
            fling.startScroll(0, 0, 0, delta, 200);
            view.postOnAnimation(advance);
        }
    }

    boolean browse(MotionEvent e) {
        float px = e.getX(), py = e.getY();
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN) {
            boolean braking = !fling.isFinished();
            stopScroll();
            velocity = VelocityTracker.obtain();
            x = px;
            y = lastY = py;
            moved = braking;
            multi = false;
            int row = feed.hit((int) px, (int) py);
            if (!braking && row >= 0 && frame.tiles[row - feed.first] != null)
                ui.postDelayed(chooseFolder, 500);
        }
        if (velocity == null)
            return true;
        velocity.addMovement(e);
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_POINTER_DOWN:
                if (tablet && !multi)
                    span = (float) Math.hypot(px - e.getX(1), py - e.getY(1));
                multi = true;
                break;
            case MotionEvent.ACTION_MOVE:
                if (Math.hypot(px - x, py - y) > ViewConfiguration.get(this).getScaledTouchSlop())
                    moved = true;
                if (tablet && multi && span > 0 && e.getPointerCount() == 2) {
                    double scale = Math.hypot(px - e.getX(1), py - e.getY(1)) / span;
                    if ((columns == 2 && scale < .8) || (columns == 3 && scale > 1.25)) {
                        columns = 5 - columns;
                        resetJobs();
                        feed.layout(columns);
                        span = 0;
                        turnStart = System.nanoTime();
                        load();
                    }
                }
                if (moved && !multi) {
                    int dy = Math.round(lastY - py);
                    lastY -= dy;
                    scroll(dy);
                }
                break;
            case MotionEvent.ACTION_CANCEL:
                stopScroll();
                if (tablet)
                    settle(0);
                schedule();
                break;
            case MotionEvent.ACTION_UP:
                ViewConfiguration config = ViewConfiguration.get(this);
                velocity.computeCurrentVelocity(1000, config.getScaledMaximumFlingVelocity());
                int speed = -(int) velocity.getYVelocity();
                stopScroll();
                if (!multi && !moved) {
                    int index = feed.hit((int) px, (int) py);
                    if (index >= 0 && frame.tiles[index - feed.first] != null) {
                        rotate(index);
                        return true;
                    }
                } else if (tablet) {
                    settle(!multi && Math.abs(speed) >= config.getScaledMinimumFlingVelocity() ? speed : 0);
                } else if (!multi && Math.abs(speed) >= config.getScaledMinimumFlingVelocity()) {
                    lastFling = 0;
                    fling.fling(0, 0, 0, speed, 0, 0, Integer.MIN_VALUE, Integer.MAX_VALUE);
                    view.postOnAnimation(advance);
                }
                schedule();
                break;
        }
        return true;
    }
    boolean touch(MotionEvent e) {
        if (selected < 0)
            return browse(e);
        if (!tablet && view.getWidth() < view.getHeight())
            return true;
        float a = e.getX(), b = e.getY();
        int w = view.getWidth(), h = view.getHeight();
        boolean vr =
            player != null && frame.tiles.length == 1 && frame.tiles[0] != null && frame.tiles[0].vr;
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                x = lastX = a;
                y = lastY = b;
                moved = multi = false;
                span = 0;
                edge = x < w * .2 ? -1 : x > w * .8 ? 1 : 0;
                if (ready && edge != 0)
                    ui.postDelayed(repeat, 350);
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                multi = true;
                cancel();
                break;
            case MotionEvent.ACTION_MOVE:
                if (held)
                    break;
                if (Math.hypot(a - x, b - y) > ViewConfiguration.get(this).getScaledTouchSlop()) {
                    moved = true;
                    cancel();
                }
                if (vr && multi && e.getPointerCount() == 2) {
                    float s = (float) Math.hypot(a - e.getX(1), b - e.getY(1));
                    if (span > 0 && s > 0)
                        fov = Math.max(.524f, Math.min(2.094f, fov * span / s));
                    span = s;
                    redraw();
                } else if (vr && moved && !multi) {
                    yaw -= (a - lastX) * fov / h;
                    pitch = Math.max(-1.57f, Math.min(1.57f, pitch - (b - lastY) * fov / h));
                    redraw();
                }
                lastX = a;
                lastY = b;
                break;
            case MotionEvent.ACTION_CANCEL:
                cancel();
                break;
            case MotionEvent.ACTION_UP:
                boolean skip = held || multi;
                cancel();
                if (skip)
                    break;
                if (moved)
                    break;
                if (player == null)
                    play();
                else if (ready) {
                    if (edge != 0)
                        jump(edge);
                    else {
                        paused = !paused;
                        if (vk != null)
                            vk.clearSeek();
                        if (paused)
                            player.pause();
                        else if (!seeking)
                            player.start();
                    }
                }
        }
        return true;
    }
    int shader(int type, String source) {
        int id = glCreateShader(type);
        glShaderSource(id, source);
        glCompileShader(id);
        int[] ok = {0};
        glGetShaderiv(id, GL_COMPILE_STATUS, ok, 0);
        if (ok[0] == 0)
            throw new IllegalStateException(glGetShaderInfoLog(id));
        return id;
    }
    int texture(int type) {
        int[] ids = {0};
        glGenTextures(1, ids, 0);
        glBindTexture(type, ids[0]);
        glTexParameteri(type, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(type, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(type, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(type, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        return ids[0];
    }
    int loc(String name) {
        return glGetUniformLocation(program, name);
    }
    static final int OES = GLES11Ext.GL_TEXTURE_EXTERNAL_OES;
    public void onSurfaceCreated(GL10 gl, EGLConfig config) {
        glEpoch++;
        timer = 0;
        timing = false;
        if (bench && glGetString(GL_EXTENSIONS).contains("GL_EXT_disjoint_timer_query")) {
            int[] id = new int[1];
            glGenQueries(1, id, 0);
            timer = id[0];
        }
        program = glCreateProgram();
        glAttachShader(program,shader(GL_VERTEX_SHADER,"""
#version 300 es
            uniform vec2 crop;
            uniform vec3 angles;
            uniform bool vr;
            out vec3 ray;
            void main(){
            vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
            gl_Position = vec4(p * vec2(2, -2) + vec2(-1, 1), 0, 1);
            p = (p - .5) * crop;
            ray = vec3(p + .5, 1);
            if (vr) {
                vec2 s = sin(angles.xy), c = cos(angles.xy);
                p *= 2. * vec2(16. / 9., 1) * tan(angles.z * .5);
                float z = c.y - s.y * p.y;
                ray = vec3(c.x * p.x + s.x * z, c.y * p.y + s.y, c.x * z - s.x * p.x);
            }
            }
            """));
        glAttachShader(program,shader(GL_FRAGMENT_SHADER,"""
#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
            precision highp float;
            in vec3 ray;
            uniform bool vr,video;
            uniform sampler2D still;
            uniform highp samplerExternalOES movie;
            uniform mat4 xf;
            out vec4 color;
            void main(){
            vec2 uv = ray.xy;
            if (vr) {
                if (ray.z <= 0.) {
                    color = vec4(0, 0, 0, 1);
                    return;
                }
                uv = .5 + vec2(atan(ray.x / ray.z), atan(ray.y / length(ray.xz))) / 3.14159265;
                uv.x = min(.499, uv.x * .5);
            }
            // Projection and cached rows start at the top. SurfaceTexture expects GL coordinates.
            color = video ? texture(movie, (xf * vec4(uv.x, 1. - uv.y, 0, 1)).xy) : texture(still, uv);
            }
            """));
        glLinkProgram(program);glUseProgram(program);
        glUniform1i(loc("movie"),1);
        cropLoc=loc("crop");anglesLoc=loc("angles");vrLoc=loc("vr");videoLoc=loc("video");xfLoc=loc("xf");
        createOutput();
        Log.i(TAG,"renderer="+glGetString(GL_RENDERER));
    }
    // Read a previous pass only when complete. Never stall the render thread.
    boolean beginTimer(boolean vr) {
        if (timer == 0)
            return false;
        int[] result = new int[1];
        if (timing) {
            glGetQueryObjectuiv(timer, GL_QUERY_RESULT_AVAILABLE, result, 0);
            if (result[0] == 0)
                return false;
            glGetIntegerv(0x8FBB, result, 0); // GPU_DISJOINT_EXT
            if (result[0] == 0) {
                glGetQueryObjectuiv(timer, GL_QUERY_RESULT, result, 0);
                Log.i(TAG, "scale_gpu_ns=" + result[0] + " vr=" + timedVr);
            }
        }
        timedVr = vr;
        timing = true;
        glBeginQuery(0x88BF, timer); // TIME_ELAPSED_EXT
        return true;
    }
    void createOutput() {
        available.set(false);
        glActiveTexture(GL_TEXTURE1);
        external = texture(OES);
        SurfaceTexture old = output;
        output = new SurfaceTexture(external);
        output.setOnFrameAvailableListener(st -> {
            if (st == output && player != null) {
                available.set(true);
                view.requestRender();
            }
        }, ui);
        showing = false;
        if (old != null)
            ui.post(() -> {
                if (player != null && vk == null) {
                    Surface s = new Surface(output);
                    player.setSurface(s);
                    s.release();
                }
                old.release();
                if (player == null)
                    resetJobs();
                cache.clear();
                pressure = false;
                if (player == null)
                    load();
            });
    }
    public void onSurfaceChanged(GL10 gl, int w, int h) {
        width = w;
        height = h;
        ui.post(() -> {
            if (vk != null)
                vk.attach(view.getSurfaceControl());
            if (tablet || (w < h && selected < 0)) {
                feed.size(w, h);
                load();
            }
        });
        view.getHolder().getSurface().setFrameRate(
            refreshRate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
    }
    public void onDrawFrame(GL10 gl) {
        glClear(GL_COLOR_BUFFER_BIT);
        Frame snapshot = frame;
        Frame previous = previousFrame;
        if (!tablet && snapshot.preview != (width > height) && previous != null)
            snapshot = previous;
        Tile[] list = snapshot.tiles;
        if (list.length == 0)
            return;
        SurfaceTexture stream = output;
        if (stream != null && player != null && available.getAndSet(false)) {
            stream.updateTexImage();
            received = true;
            stream.getTransformMatrix(matrix);
            if (!showing) {
                Log.i(TAG, "first_latch_ms=" + (now() - playStart));
                report = now();
                frames = draws = 0;
            }
            showing = true;
            frames++;
        }
        boolean video = showing && player != null;
        if (video) {
            draws++;
            if (now() - report >= 1000) {
                Log.i(TAG, "window_ms=" + (now() - report) + " frames=" + frames + " draws=" + draws);
                report = now();
                frames = draws = 0;
            }
        }
        boolean complete = true;
        glUniform3f(anglesLoc, yaw, pitch, fov);
        glUniform1i(videoLoc, video ? 1 : 0);
        int top = -snapshot.offset;
        for (int i = 0; i < list.length; i++) {
            int h = snapshot.preview || snapshot.grid > 0 ? height : snapshot.heights[i];
            int bottom = snapshot.preview ? 0 : height - top - h;
            top += h;
            Tile t = list[i];
            if (t == null) {
                complete = false;
                continue;
            }
            int left = 0, w = width, n = snapshot.grid;
            if (n > 0) {
                int col = i % n, row = i / n;
                left = col * width / n;
                w = (col + 1) * width / n - left;
                h = (row + 1) * height / n - row * height / n;
                bottom = height + snapshot.offset - (row + 1) * height / n;
                if (bottom >= height || bottom + h <= 0)
                    continue;
            }
            glViewport(left, bottom, w, h);
            float ratio = n > 0 ? (float) w / h / t.display
                : snapshot.preview ? (float) width / h / t.display : 1;
            glUniform2f(cropLoc, Math.min(1, ratio), Math.min(1, 1 / ratio));

            glUniform1i(vrLoc, video && t.vr ? 1 : 0);

            if (video) {
                glActiveTexture(GL_TEXTURE1);
                glBindTexture(OES, external);
                glUniformMatrix4fv(xfLoc, 1, false, matrix, 0);
            } else {
                glActiveTexture(GL_TEXTURE0);
                if (t.texture == 0 || t.epoch != glEpoch)
                    continue;
                glBindTexture(GL_TEXTURE_2D, t.texture);
            }
            glDrawArrays(GL_TRIANGLES, 0, 3);
        }
        if (bench && complete && !snapshot.preview && !firstComplete) {
            firstComplete = true;
            Log.i(TAG, "feed_complete_ms=" + (now() - launch) + " rows=" + list.length);
        }
        if (snapshot.turn != 0 && snapshot.turn != lastTurn && (tablet || snapshot.preview == (width > height))) {
            lastTurn = snapshot.turn;
            if (bench)
                Log.i(TAG,
                    "preview=" + snapshot.preview + " turn_us="
                        + ((System.nanoTime() - lastTurn) / 1000) + " anchor=" + snapshot.first
                        + " offset=" + snapshot.offset + " surface=" + width + "x" + height
                        + " grid=" + snapshot.grid + " complete=" + complete);
        }
    }
}
