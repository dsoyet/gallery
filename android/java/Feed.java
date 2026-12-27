package local.gallery;

// UI-thread layout. Only the aspect ratios are retained for offscreen rows.
final class Feed {
    final float[] ratios;
    int first, offset, width, height, end;
    int grid;
    int direction = 1;

    Feed(int count) {
        ratios = new float[count];
    }

    // Match the Windows cover and midpoint sampling policy (src/frame.c).
    static long sampleUs(long durationUs, int slot, boolean animated) {
        return animated ? durationUs * (2L * slot + 1) / 20 : durationUs / 8;
    }

    static float aspect(int width, int height, int rotation, int sarWidth, int sarHeight) {
        float ratio = (float) width / height;
        if (sarWidth > 0 && sarHeight > 0)
            ratio *= (float) sarWidth / sarHeight;
        return rotation % 180 == 0 ? ratio : 1f / ratio;
    }

    static float display(float ratio, boolean vr) {
        return vr ? 16f / 9 : ratio;
    }

    // Keep the full cover so the same texture can be re-framed after rotation.
    static int[] texture(int w, int h, float aspect, boolean vr, int boxW, int boxH) {
        float height = Math.max(boxH, boxW / aspect);
        if (vr) {
            // Angular span of the center row and column within one hemisphere.
            w = Math.round(w * .5f * .644f);
            h = Math.round(h * 1.465f / (float)Math.PI);
        }
        return new int[] {Math.max(1, Math.min(w, Math.round(height * aspect))),
                          Math.max(1, Math.min(h, Math.round(height)))};
    }

    int pixels(int i) {
        float ratio = ratios[i];
        return Math.max(1, Math.round(width / (ratio > 0 ? ratio : 16f / 9)));
    }

    void size(int w, int h) {
        if (width != 0 && width != w)
            offset = grid > 0 ? 0 : Math.round((float) offset * w / width);
        width = w;
        height = h;
        move(0);
    }

    int pageSize() {
        return grid * grid;
    }

    void layout(int columns) {
        int anchor = first + (offset > height / 2 ? pageSize() : 0);
        grid = columns;
        first = anchor / pageSize() * pageSize();
        offset = 0;
        move(0);
    }

    int snap(int speed) {
        boolean forward = speed == 0 ? offset > height / 2 : speed > 0;
        return (forward && offset > 0 ? height : 0) - offset;
    }

    boolean move(int delta) {
        if (width <= 0 || ratios.length == 0)
            return false;
        int old = first, before = offset;
        if (delta != 0)
            direction = Integer.signum(delta);
        if (grid > 0 && height > 0) {
            int size = pageSize();
            int last = (ratios.length - 1) / size;
            int pos = Math.max(0, Math.min(last * height, first / size * height + offset + delta));
            first = pos / height * size;
            offset = pos % height;
            end = Math.min(ratios.length, first + (offset == 0 ? size : 2 * size));
            return old != first || before != offset;
        }
        offset += delta;
        while (offset < 0 && first > 0) offset += pixels(--first);
        offset = Math.max(0, offset);
        while (first + 1 < ratios.length && offset >= pixels(first)) offset -= pixels(first++);
        int bottom = -offset;
        end = first;
        while (end < ratios.length && bottom < height) bottom += pixels(end++);
        if (bottom < height) {
            offset -= height - bottom;
            while (offset < 0 && first > 0) offset += pixels(--first);
            offset = Math.max(0, offset);
        }
        return old != first || before != offset;
    }

    int hit(int x, int y) {
        if (grid == 0)
            return hit(y);
        if (x < 0 || x >= width || y < 0 || y >= height)
            return -1;
        int row = ((y + offset + 1) * grid - 1) / height;
        int i = first + row * grid + ((x + 1) * grid - 1) / width;
        return i < end ? i : -1;
    }

    int hit(int y) {
        if (y < 0 || y >= height)
            return -1;
        int bottom = -offset;
        for (int i = first; i < end; i++)
            if (y < (bottom += pixels(i)))
                return i;
        return -1;
    }
}
