package local.gallery;

public class FeedTest {
    public static void main(String[] args) {
        assert Feed.sampleUs(80000000, 0, false) == 10000000;
        assert Feed.sampleUs(80000000, 0, true) == 4000000;
        assert Feed.sampleUs(80000000, 9, true) == 76000000;
        assert java.util.Arrays.equals(Feed.texture(8192, 4096, 16f/9, true, 1280, 0),
            new int[] {1280, 720});
        assert java.util.Arrays.equals(Feed.texture(7680, 3840, 16f/9, true, 1600, 1068),
            new int[] {1899, 1068});
        assert java.util.Arrays.equals(Feed.texture(640, 360, 16f/9, false, 3200, 2136),
            new int[] {640, 360});
        Feed f = new Feed(12);
        f.ratios[0] = Feed.aspect(1920, 1080, 0, 1, 1);
        f.ratios[1] = Feed.aspect(1920, 1080, 90, 1, 1);
        f.ratios[2] = Feed.display(Feed.aspect(6144, 3072, 0, 1, 1), true);
        f.ratios[3] = Feed.aspect(720, 576, 270, 16, 15);
        f.size(1280, 2772);
        assert f.pixels(0) == 720 && f.pixels(1) == 2276 && f.pixels(2) == 720 && f.pixels(3) == 1707;
        assert f.end == 2 && f.hit(719) == 0 && f.hit(720) == 1 && f.hit(2772) == -1;
        f.move(888);
        assert f.first == 1 && f.offset == 168 && f.hit(2108) == 2;
        f.ratios[0] = 1;
        f.size(1280, 2772);
        assert f.first == 1 && f.offset == 168;
        f.move(90000);
        assert f.end == 12 && f.hit(2771) == 11 && !f.move(100);
        f.move(-90000);
        assert f.first == 0 && f.offset == 0;
        f = new Feed(1);
        f.size(1280, 2772);
        assert !f.move(123) && f.hit(720) == -1;

        f = new Feed(14);
        f.layout(2);
        f.size(3200, 2136);
        assert f.end == 4 && f.hit(1600, 1068) == 3 && !f.move(-1);
        f.move(500);
        assert f.end == 8 && f.hit(0, 1636) == 4 && f.snap(0) == -500;
        f.move(f.snap(1000));
        assert f.first == 4 && f.offset == 0;
        f.layout(3);
        assert f.first == 0 && f.end == 9 && f.hit(1065, 711) == 0 && f.hit(1066, 712) == 4;
        f.move(9999);
        assert f.first == 9 && f.end == 14 && f.hit(3199, 2135) == -1;
        f.layout(2);
        assert f.first == 8 && f.offset == 0;
    }
}
