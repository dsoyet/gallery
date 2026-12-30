use super::{Cue, Format, Line, MAX_LINES};
use encoding_rs::{BIG5, Encoding, GB18030, UTF_16BE, UTF_16LE};
use std::{borrow::Cow, collections::HashMap};

pub(super) fn decode(data: &[u8]) -> Option<Cow<'_, str>> {
    if let Some((encoding, skip)) = Encoding::for_bom(data) {
        return encoding.decode_without_bom_handling_and_without_replacement(&data[skip..]);
    }
    // BOM-less UTF-16: timecodes and section names are ASCII.
    if data.contains(&0) {
        let mut zeros = [0usize; 2];
        for (i, &b) in data.iter().take(1024).enumerate() {
            zeros[i % 2] += usize::from(b == 0);
        }
        let encoding = if zeros[1] > zeros[0] {
            UTF_16LE
        } else {
            UTF_16BE
        };
        return encoding.decode_without_bom_handling_and_without_replacement(data);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        return Some(Cow::Borrowed(text));
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(data, true);
    // GB18030 also decodes GBK. Limit the fallback to Chinese encodings.
    let encodings = if detector.guess(None, false) == BIG5 {
        [BIG5, GB18030]
    } else {
        [GB18030, BIG5]
    };
    encodings
        .into_iter()
        .find_map(|enc| enc.decode_without_bom_handling_and_without_replacement(data))
}

fn timestamp(raw: &str) -> Option<i64> {
    let (clock, fraction) = raw.trim().split_once([',', '.'])?;
    fn number(s: &str) -> Option<i64> {
        if s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    }
    let mut parts = clock.rsplit(':');
    let s = number(parts.next()?)?;
    let m = number(parts.next()?)?;
    let h = number(parts.next().unwrap_or("0"))?;
    if parts.next().is_some()
        || m >= 60
        || s >= 60
        || h > 9999
        || !(1..=6).contains(&fraction.len())
    {
        return None;
    }
    let us = number(fraction)? * 10_i64.pow(6 - fraction.len() as u32);
    Some(((h * 60 + m) * 60 + s) * 1_000_000 + us)
}

pub(super) fn cues(text: &str, kind: Format) -> Vec<Cue> {
    if matches!(kind, Format::Ass | Format::Ssa) {
        return ass(text);
    }
    let mut cues = Vec::new();
    let mut lines = text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if kind == Format::Vtt && (line.starts_with("NOTE") || matches!(line, "STYLE" | "REGION")) {
            lines.by_ref().take_while(|s| !s.is_empty()).for_each(drop);
            continue;
        }
        if let Some((from, to)) = line.split_once("-->")
            && let Some(start) = timestamp(from)
            && let Some(end) = to.split_whitespace().next().and_then(timestamp)
            && start < end
        {
            let mut style = Style::default();
            let mut body = Vec::new();
            for raw in lines.by_ref().take_while(|s| !s.is_empty()) {
                if body.len() < MAX_LINES
                    && let Some(line) = caption(raw, &mut style, None)
                {
                    body.push(line);
                }
            }
            if !body.is_empty() {
                cues.push(Cue {
                    start,
                    end,
                    lines: body,
                });
            }
        }
    }
    cues
}

#[derive(Clone, Copy, Default)]
struct Style {
    bold: bool,
    italic: bool,
    underline: bool,
}

fn ass(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut styles = HashMap::new();
    let mut fields = Vec::new();
    let mut events = false;
    let mut style_section = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            events = line.eq_ignore_ascii_case("[Events]");
            style_section = line.eq_ignore_ascii_case("[V4+ Styles]")
                || line.eq_ignore_ascii_case("[V4 Styles]");
            fields.clear();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.eq_ignore_ascii_case("Format") {
            fields = value.split(',').take(64).map(str::trim).collect();
            continue;
        }
        let index = |key: &str| fields.iter().position(|f| f.eq_ignore_ascii_case(key));
        if style_section && key.eq_ignore_ascii_case("Style") {
            let args: Vec<_> = value.split(',').take(64).map(str::trim).collect();
            let field = |key: &str| index(key).and_then(|i| args.get(i)).copied();
            let enabled = |key| matches!(field(key), Some("-1" | "1"));
            if let Some(name) = field("Name") {
                styles.insert(
                    name,
                    Style {
                        bold: enabled("Bold"),
                        italic: enabled("Italic"),
                        underline: enabled("Underline"),
                    },
                );
            }
        } else if events && key.eq_ignore_ascii_case("Dialogue") {
            // The final Text field may contain commas in both SSA and ASS.
            let args: Vec<_> = value
                .splitn(index("Text").unwrap_or(9) + 1, ',')
                .map(str::trim)
                .collect();
            let field = |key, default| args.get(index(key).unwrap_or(default)).copied();
            if let Some(start) = field("Start", 1).and_then(timestamp)
                && let Some(end) = field("End", 2).and_then(timestamp)
                && start < end
                && let Some(body) = field("Text", 9)
            {
                let base = field("Style", 3)
                    .and_then(|name| styles.get(name))
                    .copied()
                    .unwrap_or_default();
                let mut style = base;
                let lines: Vec<_> = body
                    .replace("\\N", "\n")
                    .replace("\\n", "\n")
                    .replace("\\h", " ")
                    .lines()
                    .filter_map(|s| caption(s, &mut style, Some(base)))
                    .take(MAX_LINES)
                    .collect();
                if !lines.is_empty() {
                    cues.push(Cue { start, end, lines });
                }
            }
        }
    }
    cues
}

// Use the style at the start of visible text for this line. Continue
// updating the state so overrides spanning subsequent lines still apply.
fn caption(mut raw: &str, style: &mut Style, base: Option<Style>) -> Option<Line> {
    if raw.len() > 4096 {
        return None;
    }
    let mut initial = None;
    let mut text = String::new();
    while let Some(ch) = raw.chars().next() {
        raw = &raw[ch.len_utf8()..];
        if ch == '{'
            && raw.starts_with('\\')
            && let Some((tags, rest)) = raw.split_once('}')
        {
            for tag in tags.split('\\') {
                match tag {
                    "i1" | "i0" => style.italic = tag == "i1",
                    "b1" | "b0" => style.bold = tag == "b1",
                    "u1" | "u0" => style.underline = tag == "u1",
                    "r" => *style = base.unwrap_or_default(),
                    _ => (),
                }
            }
            raw = rest;
        } else if ch == '<'
            && base.is_none()
            && let Some((tag, rest)) = raw.split_once('>')
        {
            match tag.to_ascii_lowercase().as_str() {
                "i" | "/i" => style.italic = !tag.starts_with('/'),
                "b" | "/b" => style.bold = !tag.starts_with('/'),
                "u" | "/u" => style.underline = !tag.starts_with('/'),
                _ => (),
            }
            raw = rest;
        } else {
            if !ch.is_whitespace() {
                initial.get_or_insert(*style);
            }
            text.push(ch);
        }
    }
    let Style {
        bold,
        italic,
        underline,
    } = initial?;
    if base.is_none() && text.contains('&') {
        text = text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&nbsp;", " ")
            .replace("&amp;", "&");
    }
    Some(Line {
        text,
        bold,
        italic,
        underline,
    })
}
