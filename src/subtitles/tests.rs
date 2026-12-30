use super::*;

const SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,000\r\n你好嗎\r\nHello\r\n\r\n2\r\n00:00:02,000 --> 00:00:02,500\r\n<i>你好</i>";

#[test]
fn boundaries_overlap_seek_and_stale_generation() {
    let mut session = Subtitles {
        cancel: Arc::new(AtomicBool::new(false)),
        pending: None,
        track: Some(Track::new(parse::cues(SRT, Format::Srt))),
        generation: 0,
    };
    assert!(session.at(999_999, 0).is_empty());
    assert_eq!(session.at(1_000_000, 0)[1].text, "Hello");
    assert!(session.at(2_000_000, 0)[2].italic);
    assert_eq!(session.at(2_500_000, 0).len(), 2);
    assert!(session.at(3_000_000, 0).is_empty());
    assert_eq!(session.at(2_200_000, 2).len(), 3);
    assert_eq!(session.at(4_000_000, 1).len(), 3);
    assert!(session.at(500_000, 3).is_empty());
}

#[test]
fn vtt_and_ssa_styles_and_timing() {
    let vtt = parse::cues(
        "WEBVTT\n\nNOTE\n00:01.0 --> 00:02.0\nDescription\n\nId\n00:03.125 --> 01:00.000 align:middle\n<v Test>你好 &amp; Hi",
        Format::Vtt,
    );
    assert_eq!(vtt.len(), 1);
    assert_eq!(vtt[0].start, 3_125_000);
    assert_eq!(vtt[0].lines[0].text, "你好 & Hi");
    for kind in [Format::Ass, Format::Ssa] {
        let cues = parse::cues(
            r"[V4+ Styles]
Format: Name, Bold, Italic, Underline
Style: Default,-1,0,0
[Events]
Format: Layer, Start, End, Style, Text
Dialogue: 0,0:00:01.23,0:00:04.50,Default,{\i1}測試\N{\i0\u1}hello, world",
            kind,
        );
        assert_eq!(cues[0].start, 1_230_000);
        assert_eq!(cues[0].end, 4_500_000);
        assert!(cues[0].lines[0].bold && cues[0].lines[0].italic);
        assert!(cues[0].lines[1].underline && !cues[0].lines[1].italic);
        assert_eq!(cues[0].lines[1].text, "hello, world");
    }
}

#[test]
fn chinese_encoding_round_trip() {
    use encoding_rs::{BIG5, GB18030, GBK};
    for (encoding, phrase) in [
        (BIG5, "這是繁體中文字幕"),
        (GBK, "这是简体中文字幕"),
        (GB18030, "你好吗😄"),
    ] {
        let expected = format!("00:00:00,000 --> 00:00:01,000\n{phrase}\n");
        let (data, _, errors) = encoding.encode(&expected);
        assert!(!errors);
        assert_eq!(parse::decode(&data).unwrap(), expected);
    }
    for bom in ["", "\u{feff}"] {
        let input = format!("{bom}{SRT}");
        let units = input.encode_utf16();
        let le: Vec<_> = units.clone().flat_map(u16::to_le_bytes).collect();
        let be: Vec<_> = units.flat_map(u16::to_be_bytes).collect();
        for bytes in [&le[..], &be, input.as_bytes()] {
            assert_eq!(parse::decode(bytes).unwrap(), SRT);
        }
    }
}

#[test]
fn exact_stem_boundary_and_language_markers() {
    for unrelated in [
        "abc.ja.whisperjav.srt",
        "abc-2.chinese.srt",
        "abc2.chinese.srt",
    ] {
        assert_eq!(rank("abc", unrelated), None);
    }
    assert_eq!(rank("abc", "abc.nonchinese.srt"), Some(Rank::Unmarked));
    assert_eq!(
        rank("abc", "abc tool_zh-hans.v2.srt"),
        Some(Rank::Simplified)
    );
    assert_eq!(rank("abc", "abc.zh_tw.srt"), Some(Rank::Traditional));
    assert!(!chinese(&parse::cues(
        &SRT.replace("你好嗎", "漢字です"),
        Format::Srt
    )));
    assert!(chinese(&parse::cues(SRT, Format::Srt)));
}

#[test]
fn background_read_only_selected_sibling() {
    struct Files;
    impl Source for Files {
        fn list(&self, dir: &Path, _: &AtomicBool) -> io::Result<Vec<String>> {
            assert_eq!(dir, Path::new("media"));
            Ok([
                "Café-1.ja.whisperjav.chinese.srt",
                "Café-2.ja.whisperjav.srt",
                "Café-2.ja.whisperjav.subtrans",
                "Café-2.chs.ass",
                "CAFÉ-2.ja.whisperjav.translate.v12.CHINESE.SRT",
                "Café-2.zh-TW.srt",
            ]
            .into_iter()
            .map(String::from)
            .collect())
        }
        fn read(&self, path: &Path, _: usize, _: &AtomicBool) -> io::Result<Vec<u8>> {
            assert_eq!(
                path,
                Path::new("media/CAFÉ-2.ja.whisperjav.translate.v12.CHINESE.SRT")
            );
            Ok(SRT.as_bytes().to_vec())
        }
    }
    let mut session = Subtitles::open(Path::new("media/cafe\u{301}-2.mp4"), Files);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !session.loaded() {
        session.at(1_000_000, 0);
        assert!(std::time::Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(session.at(1_000_000, 0).len(), 2);
}
