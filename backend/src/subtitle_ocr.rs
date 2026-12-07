//! Embedded subtitle track classification and image-subtitle (PGS) to text
//! conversion. Everything here is pure so it can be unit tested; process
//! spawning and queueing live in main.rs.

use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Track classification
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub(crate) struct ProbedSubtitleStream {
    pub index: u32,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub comment: bool,
    /// Muxer statistics (MKV `NUMBER_OF_FRAMES`). For PGS each subtitle is a
    /// show and a clear packet, so this is twice the number of lines.
    pub frames: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SubtitleRole {
    Full,
    Sdh,
    Forced,
    Commentary,
}

impl SubtitleRole {
    fn suffix(self) -> &'static str {
        match self {
            SubtitleRole::Full => "Full",
            SubtitleRole::Sdh => "SDH",
            SubtitleRole::Forced => "Forced",
            SubtitleRole::Commentary => "Commentary",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClassifiedSubtitle {
    pub index: u32,
    pub language: String,
    pub label: String,
    pub role: SubtitleRole,
    /// Bitmap (PGS) subtitles need OCR or burn-in; text tracks do not.
    pub image: bool,
}

pub(crate) fn is_image_subtitle_codec(codec: &str) -> bool {
    codec.eq_ignore_ascii_case("hdmv_pgs_subtitle")
}

fn is_supported_subtitle_codec(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "subrip" | "webvtt" | "ass" | "ssa" | "mov_text" | "hdmv_pgs_subtitle"
    )
}

fn is_english(language: &str) -> bool {
    matches!(language.to_ascii_lowercase().as_str(), "en" | "eng")
}

fn title_words(title: &str) -> Vec<String> {
    title
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Number of subtitle lines, when the container reports it.
fn line_count(stream: &ProbedSubtitleStream) -> Option<u64> {
    let frames = stream.frames?;
    Some(if is_image_subtitle_codec(&stream.codec) { frames / 2 } else { frames })
}

/// The title's explicit role keyword, if any.
fn title_role(title: &str) -> Option<SubtitleRole> {
    let lower = title.to_ascii_lowercase();
    let words = title_words(title);
    let has = |word: &str| words.iter().any(|candidate| candidate == word);
    if lower.contains("comment") {
        return Some(SubtitleRole::Commentary);
    }
    if has("forced") || lower.contains("foreign parts") || has("signs") {
        return Some(SubtitleRole::Forced);
    }
    if has("sdh") || has("cc") || lower.contains("hearing") || has("hi") {
        return Some(SubtitleRole::Sdh);
    }
    if has("full") || has("complete") || has("dialogue") || has("dialog") {
        return Some(SubtitleRole::Full);
    }
    None
}

/// Lists the English embedded subtitle tracks worth offering, with readable
/// labels and in the order viewers want them: full, SDH, forced. Commentary is
/// dropped, and an image track is dropped when a text track already covers the
/// same role.
pub(crate) fn classify_subtitle_streams(streams: &[ProbedSubtitleStream]) -> Vec<ClassifiedSubtitle> {
    let candidates = streams
        .iter()
        .filter(|stream| is_supported_subtitle_codec(&stream.codec) && is_english(&stream.language))
        .collect::<Vec<_>>();
    let longest = candidates.iter().filter_map(|stream| line_count(stream)).max().unwrap_or(0);

    struct Draft<'a> {
        stream: &'a ProbedSubtitleStream,
        role: SubtitleRole,
        explicit: bool,
    }
    let mut drafts = candidates
        .iter()
        .map(|stream| {
            let lines = line_count(stream);
            // A track a small fraction of the length of the main one only
            // covers foreign dialogue or signs, whatever its flags claim.
            let short = lines.is_some_and(|lines| longest >= 200 && lines * 100 <= longest * 15);
            let long = lines.is_some_and(|lines| longest >= 200 && lines * 100 >= longest * 50);
            let (role, explicit) = if stream.comment {
                (SubtitleRole::Commentary, true)
            } else if let Some(role) = title_role(&stream.title) {
                (role, true)
            } else if short {
                (SubtitleRole::Forced, true)
            } else if stream.forced && !long {
                (SubtitleRole::Forced, true)
            } else if stream.hearing_impaired {
                (SubtitleRole::Sdh, true)
            } else {
                (SubtitleRole::Full, stream.default)
            };
            Draft { stream, role, explicit }
        })
        .collect::<Vec<_>>();

    // Unlabeled commentary: a track with no role hint that is noticeably longer
    // than an explicitly identified full track is almost always commentary.
    let explicit_full_lines = drafts
        .iter()
        .filter(|draft| draft.role == SubtitleRole::Full && draft.explicit)
        .filter_map(|draft| line_count(draft.stream))
        .max();
    if let Some(full_lines) = explicit_full_lines {
        for draft in &mut drafts {
            if draft.role == SubtitleRole::Full
                && !draft.explicit
                && line_count(draft.stream).is_some_and(|lines| lines * 100 >= full_lines * 115)
            {
                draft.role = SubtitleRole::Commentary;
            }
        }
    }
    drafts.retain(|draft| draft.role != SubtitleRole::Commentary);

    // Prefer text to bitmaps for the same role.
    let text_roles = drafts
        .iter()
        .filter(|draft| !is_image_subtitle_codec(&draft.stream.codec))
        .map(|draft| draft.role)
        .collect::<Vec<_>>();
    drafts.retain(|draft| !is_image_subtitle_codec(&draft.stream.codec) || !text_roles.contains(&draft.role));

    drafts.sort_by(|left, right| {
        left.role
            .cmp(&right.role)
            .then_with(|| right.stream.default.cmp(&left.stream.default))
            .then_with(|| is_image_subtitle_codec(&left.stream.codec).cmp(&is_image_subtitle_codec(&right.stream.codec)))
            .then_with(|| left.stream.index.cmp(&right.stream.index))
    });

    let mut seen = HashMap::<SubtitleRole, usize>::new();
    let totals = drafts.iter().fold(HashMap::<SubtitleRole, usize>::new(), |mut totals, draft| {
        *totals.entry(draft.role).or_default() += 1;
        totals
    });
    drafts
        .into_iter()
        .map(|draft| {
            let position = seen.entry(draft.role).or_default();
            *position += 1;
            let label = if totals[&draft.role] > 1 && *position > 1 {
                format!("English ({} {})", draft.role.suffix(), position)
            } else {
                format!("English ({})", draft.role.suffix())
            };
            ClassifiedSubtitle {
                index: draft.stream.index,
                language: draft.stream.language.clone(),
                label,
                role: draft.role,
                image: is_image_subtitle_codec(&draft.stream.codec),
            }
        })
        .collect()
}

/// Image tracks converted to text in the background.
pub(crate) fn wants_ocr(track: &ClassifiedSubtitle) -> bool {
    track.image && matches!(track.role, SubtitleRole::Full | SubtitleRole::Forced)
}

// ---------------------------------------------------------------------------
// PGS parsing
// ---------------------------------------------------------------------------

/// One bitmap shown on screen, already rendered as dark text on white.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PgsBitmap {
    pub x: u16,
    pub y: u16,
    pub width: usize,
    pub height: usize,
    /// Grayscale pixels, row major; 255 is background.
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PgsEvent {
    pub start_ms: u64,
    pub end_ms: u64,
    pub bitmaps: Vec<PgsBitmap>,
}

struct CompositionObject {
    object_id: u16,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

struct Composition {
    pts_ms: u64,
    palette_id: u8,
    objects: Vec<CompositionObject>,
}

#[derive(Default, Clone)]
struct PgsObject {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

fn decode_rle(data: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut pixels = vec![0u8; width * height];
    let (mut x, mut y, mut at) = (0usize, 0usize, 0usize);
    let mut put = |x: &mut usize, y: usize, color: u8, count: usize| {
        for _ in 0..count {
            if *x < width && y < height {
                pixels[y * width + *x] = color;
            }
            *x += 1;
        }
    };
    while at < data.len() && y < height {
        let byte = data[at];
        at += 1;
        if byte != 0 {
            put(&mut x, y, byte, 1);
            continue;
        }
        let Some(&flag) = data.get(at) else { break };
        at += 1;
        if flag == 0 {
            x = 0;
            y += 1;
            continue;
        }
        let long = flag & 0x40 != 0;
        let mut count = (flag & 0x3F) as usize;
        if long {
            let Some(&low) = data.get(at) else { break };
            at += 1;
            count = (count << 8) | low as usize;
        }
        let color = if flag & 0x80 != 0 {
            let Some(&color) = data.get(at) else { break };
            at += 1;
            color
        } else {
            0
        };
        put(&mut x, y, color, count);
    }
    pixels
}

/// Renders indexed pixels as dark-on-white grayscale for OCR: the subtitle is
/// composited over black (light text, dark outline) and then inverted.
fn render_bitmap(object: &PgsObject, palette: &[[u8; 2]; 256], crop: Option<(u16, u16, u16, u16)>) -> Option<(usize, usize, Vec<u8>)> {
    if object.width == 0 || object.height == 0 {
        return None;
    }
    let indexed = decode_rle(&object.data, object.width, object.height);
    let (cx, cy, cw, ch) = crop
        .map(|(x, y, w, h)| (x as usize, y as usize, w as usize, h as usize))
        .filter(|(x, y, w, h)| *w > 0 && *h > 0 && x + w <= object.width && y + h <= object.height)
        .unwrap_or((0, 0, object.width, object.height));
    let mut pixels = Vec::with_capacity(cw * ch);
    let mut visible = false;
    for row in cy..cy + ch {
        for column in cx..cx + cw {
            let [luma, alpha] = palette[indexed[row * object.width + column] as usize];
            let value = (luma as u32 * alpha as u32 / 255) as u8;
            visible |= alpha > 32;
            pixels.push(255 - value);
        }
    }
    visible.then_some((cw, ch, pixels))
}

/// Parses a `.sup` stream into timed bitmap events. Display/clear times come
/// straight from the presentation timestamps.
pub(crate) fn parse_pgs(data: &[u8]) -> Vec<PgsEvent> {
    let mut palettes: HashMap<u8, [[u8; 2]; 256]> = HashMap::new();
    let mut objects: HashMap<u16, PgsObject> = HashMap::new();
    let mut pending: Option<Composition> = None;
    let mut events: Vec<PgsEvent> = Vec::new();
    let mut showing: Option<(u64, Vec<PgsBitmap>)> = None;
    let mut at = 0usize;

    while at + 13 <= data.len() {
        if &data[at..at + 2] != b"PG" {
            at += 1;
            continue;
        }
        let pts = u32::from_be_bytes([data[at + 2], data[at + 3], data[at + 4], data[at + 5]]) as u64;
        let kind = data[at + 10];
        let size = u16::from_be_bytes([data[at + 11], data[at + 12]]) as usize;
        let body_start = at + 13;
        let Some(body) = data.get(body_start..body_start + size) else { break };
        at = body_start + size;
        match kind {
            0x16 => {
                // Presentation composition.
                let Some(count) = body.get(10).copied() else { continue };
                let state = body.get(7).copied().unwrap_or(0);
                if state & 0xC0 != 0 {
                    // Epoch start / acquisition point: everything is resent.
                    if state & 0x80 != 0 {
                        objects.clear();
                        palettes.clear();
                    }
                }
                let mut offset = 11;
                let mut composition_objects = Vec::new();
                for _ in 0..count {
                    let (Some(object_id), Some(&flags), Some(x), Some(y)) =
                        (be16(body, offset), body.get(offset + 3), be16(body, offset + 4), be16(body, offset + 6))
                    else {
                        break;
                    };
                    offset += 8;
                    let crop = if flags & 0x80 != 0 {
                        let crop = (be16(body, offset), be16(body, offset + 2), be16(body, offset + 4), be16(body, offset + 6));
                        offset += 8;
                        match crop {
                            (Some(a), Some(b), Some(c), Some(d)) => Some((a, b, c, d)),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    composition_objects.push(CompositionObject { object_id, x, y, crop });
                }
                pending = Some(Composition {
                    pts_ms: pts / 90,
                    palette_id: body.get(9).copied().unwrap_or(0),
                    objects: composition_objects,
                });
            }
            0x14 => {
                // Palette definition: keep luma and alpha per entry.
                let Some(&id) = body.first() else { continue };
                let palette = palettes.entry(id).or_insert([[0, 0]; 256]);
                for entry in body.get(2..).unwrap_or_default().chunks_exact(5) {
                    palette[entry[0] as usize] = [entry[1], entry[4]];
                }
            }
            0x15 => {
                // Object definition, possibly split over several segments.
                let (Some(id), Some(&sequence)) = (be16(body, 0), body.get(3)) else { continue };
                if sequence & 0x80 != 0 {
                    let (Some(width), Some(height)) = (be16(body, 7), be16(body, 9)) else { continue };
                    objects.insert(
                        id,
                        PgsObject {
                            width: width as usize,
                            height: height as usize,
                            data: body.get(11..).unwrap_or_default().to_vec(),
                        },
                    );
                } else if let Some(object) = objects.get_mut(&id) {
                    object.data.extend_from_slice(body.get(4..).unwrap_or_default());
                }
            }
            0x80 => {
                // End of display set: apply the composition.
                let Some(composition) = pending.take() else { continue };
                let empty = [[0u8, 0u8]; 256];
                let palette = palettes.get(&composition.palette_id).unwrap_or(&empty);
                let bitmaps = composition
                    .objects
                    .iter()
                    .filter_map(|placed| {
                        let object = objects.get(&placed.object_id)?;
                        let (width, height, pixels) = render_bitmap(object, palette, placed.crop)?;
                        Some(PgsBitmap { x: placed.x, y: placed.y, width, height, pixels })
                    })
                    .collect::<Vec<_>>();
                if let Some((start, current)) = &showing {
                    if *current == bitmaps {
                        continue;
                    }
                    if composition.pts_ms > *start {
                        events.push(PgsEvent { start_ms: *start, end_ms: composition.pts_ms, bitmaps: current.clone() });
                    }
                    showing = None;
                }
                if !bitmaps.is_empty() {
                    showing = Some((composition.pts_ms, bitmaps));
                }
            }
            _ => {}
        }
    }
    if let Some((start, bitmaps)) = showing {
        events.push(PgsEvent { start_ms: start, end_ms: start + 4000, bitmaps });
    }
    events
}

/// Crops a bitmap to its ink and adds a white margin, which Tesseract needs.
pub(crate) fn prepare_for_ocr(bitmap: &PgsBitmap) -> Option<(usize, usize, Vec<u8>)> {
    let ink = |value: u8| value < 160;
    let (mut left, mut top, mut right, mut bottom) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for row in 0..bitmap.height {
        for column in 0..bitmap.width {
            if ink(bitmap.pixels[row * bitmap.width + column]) {
                left = left.min(column);
                right = right.max(column);
                top = top.min(row);
                bottom = bottom.max(row);
            }
        }
    }
    if left == usize::MAX {
        return None;
    }
    const MARGIN: usize = 20;
    let width = right - left + 1 + MARGIN * 2;
    let height = bottom - top + 1 + MARGIN * 2;
    let mut pixels = vec![255u8; width * height];
    for row in top..=bottom {
        for column in left..=right {
            pixels[(row - top + MARGIN) * width + column - left + MARGIN] = bitmap.pixels[row * bitmap.width + column];
        }
    }
    Some((width, height, pixels))
}

// ---------------------------------------------------------------------------
// OCR text cleanup and WebVTT output
// ---------------------------------------------------------------------------

fn fix_word(word: &str) -> String {
    // Italic capital I is often read as a slash: "/ thought", "/t's", "-/".
    let lead = word.find(|character: char| !matches!(character, '-' | '[' | '(' | '"' | '“')).unwrap_or(word.len());
    if word[lead..].starts_with('/') {
        let next = word[lead + 1..].chars().next();
        if next.is_none_or(|character| character.is_ascii_lowercase() || matches!(character, '\'' | '’' | ',' | '.' | '?' | '!')) {
            return fix_word(&format!("{}I{}", &word[..lead], &word[lead + 1..]));
        }
    }
    // Separate leading/trailing punctuation from the core of the word.
    let start = word.find(|character: char| character.is_alphanumeric() || character == '|').unwrap_or(word.len());
    let end = word
        .rfind(|character: char| character.is_alphanumeric() || character == '|')
        .map(|index| index + word[index..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(start);
    if start >= end {
        return word.to_owned();
    }
    let (prefix, core, suffix) = (&word[..start], &word[start..end], &word[end..]);
    let mut core = core.replace('|', "I");
    let letters = core.chars().filter(|character| character.is_alphabetic()).collect::<Vec<_>>();
    // "lT'S", "HELlO": a lowercase l inside an otherwise upper-case word.
    if letters.len() > 1
        && letters.iter().filter(|character| **character != 'l').all(|character| character.is_uppercase())
        && letters.iter().any(|character| character.is_uppercase())
    {
        core = core.replace('l', "I");
    }
    // Italic "T" read as 7: "7here", "7hat".
    if core.starts_with('7') && core[1..].chars().next().is_some_and(|character| character.is_ascii_lowercase()) {
        core.replace_range(0..1, "T");
    }
    // A lowercase l read as I after lowercase letters: "WiII", "fiIl", "AII".
    if matches!(core.as_str(), "AII" | "AIl" | "AlI") {
        core = "All".to_owned();
    } else if core.chars().any(char::is_lowercase) {
        let characters = core.chars().collect::<Vec<_>>();
        let mut fixed = String::with_capacity(core.len());
        for (index, character) in characters.iter().enumerate() {
            let after_lowercase = fixed.chars().last().is_some_and(char::is_lowercase);
            let next = characters.get(index + 1);
            if *character == 'I' && after_lowercase && next.is_none_or(|next| matches!(next, 'I' | 'l') || !next.is_alphabetic()) {
                fixed.push('l');
            } else {
                fixed.push(*character);
            }
        }
        core = fixed;
    }
    let lower = core.to_lowercase();
    // Tokens that are not English words but are a misread capital I.
    const I_WORDS: &[&str] = &[
        "l", "l'm", "l'll", "l've", "l'd", "lt", "lt's", "ls", "lsn't", "lf", "ln", "lt'll", "l’m", "l’ll", "l’ve", "l’d", "lt’s", "lsn’t",
    ];
    if core.starts_with('l') && I_WORDS.contains(&lower.as_str()) {
        core.replace_range(0..1, "I");
    }
    format!("{prefix}{core}{suffix}")
}

/// Symbols Tesseract produces for a music note at the edge of a line.
const NOTE_TOKENS: &[&str] = &[">", "}", "~", "$", "->)", "-)", ">)", "£", "#", "�", "♫", "2?", "Jf"];

fn fix_music_notes(words: &mut [String]) {
    let Some(last) = words.len().checked_sub(1) else { return };
    if NOTE_TOKENS.contains(&words[0].as_str()) {
        words[0] = "♪".to_owned();
    } else if words[0].strip_prefix('[').is_some_and(|rest| NOTE_TOKENS.contains(&rest)) {
        words[0] = "[♪".to_owned();
    }
    if last > 0 && NOTE_TOKENS.contains(&words[last].as_str()) {
        words[last] = "♪".to_owned();
    }
    // A leading 2 is a note when the line ends with another note marker.
    if last > 0 && words[0] == "2" && words[last] == "♪" {
        words[0] = "♪".to_owned();
    }
}

pub(crate) fn clean_ocr_text(text: &str) -> String {
    text.lines()
        .map(|line| {
            let mut words = line.split_whitespace().map(fix_word).collect::<Vec<_>>();
            fix_music_notes(&mut words);
            words
                .join(" ")
                .replace(" ,", ",")
                .replace(" .", ".")
                .replace(" ?", "?")
                .replace(" !", "!")
        })
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join("\n")
}

fn vtt_timestamp(milliseconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        milliseconds / 3_600_000,
        milliseconds / 60_000 % 60,
        milliseconds / 1000 % 60,
        milliseconds % 1000
    )
}

/// Builds WebVTT from timed text, skipping events OCR could not read.
pub(crate) fn build_vtt(cues: &[(u64, u64, String)]) -> String {
    let mut vtt = String::from("WEBVTT\n\n");
    for (start, end, text) in cues {
        let text = text.trim();
        if text.is_empty() || end <= start {
            continue;
        }
        vtt.push_str(&format!("{} --> {}\n{}\n\n", vtt_timestamp(*start), vtt_timestamp(*end), text));
    }
    vtt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: u32, codec: &str, title: &str, frames: u64) -> ProbedSubtitleStream {
        ProbedSubtitleStream {
            index,
            codec: codec.to_owned(),
            language: "eng".to_owned(),
            title: title.to_owned(),
            frames: Some(frames),
            ..Default::default()
        }
    }

    #[test]
    fn remux_tracks_get_meaningful_labels_without_commentary_or_duplicates() {
        let mut forced_text = stream(2, "subrip", "Group Forced", 40);
        forced_text.hearing_impaired = true;
        let full = stream(3, "hdmv_pgs_subtitle", "Group Full", 4000);
        let mut commentary = stream(4, "hdmv_pgs_subtitle", "Group", 5200);
        commentary.comment = true;
        let forced_image = stream(5, "hdmv_pgs_subtitle", "Group", 80);
        let mut foreign = stream(6, "hdmv_pgs_subtitle", "Group Full", 3300);
        foreign.language = "spa".to_owned();
        let tracks = classify_subtitle_streams(&[forced_text, full, commentary, forced_image, foreign]);
        let summary = tracks.iter().map(|track| (track.index, track.label.as_str(), track.image)).collect::<Vec<_>>();
        assert_eq!(summary, vec![(3, "English (Full)", true), (2, "English (Forced)", false)]);
        assert!(wants_ocr(&tracks[0]));
    }

    #[test]
    fn commentary_is_detected_by_title_and_by_unlabeled_length() {
        let tracks = classify_subtitle_streams(&[
            stream(3, "hdmv_pgs_subtitle", "Full", 2000),
            stream(4, "hdmv_pgs_subtitle", "Director's Commentary", 2600),
            stream(5, "hdmv_pgs_subtitle", "", 2600),
        ]);
        assert_eq!(tracks.iter().map(|track| track.index).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn tracks_order_full_then_sdh_then_forced_and_labels_stay_distinct() {
        let mut sdh = stream(2, "subrip", "", 1500);
        sdh.hearing_impaired = true;
        let mut forced = stream(3, "subrip", "", 1400);
        forced.forced = true;
        let tracks = classify_subtitle_streams(&[
            stream(1, "subrip", "Signs", 40),
            sdh,
            stream(4, "subrip", "English", 1400),
            stream(5, "ass", "English", 1390),
            forced,
        ]);
        let labels = tracks.iter().map(|track| track.label.as_str()).collect::<Vec<_>>();
        // A forced flag on a full-length track is wrong, so it is a full track.
        assert_eq!(labels, vec!["English (Full)", "English (Full 2)", "English (Full 3)", "English (SDH)", "English (Forced)"]);
    }

    #[test]
    fn default_disposition_and_sdh_title_are_respected() {
        let mut main = stream(7, "subrip", "", 900);
        main.default = true;
        let tracks = classify_subtitle_streams(&[stream(6, "subrip", "English SDH", 1000), stream(8, "subrip", "", 900), main]);
        assert_eq!(
            tracks.iter().map(|track| (track.index, track.label.as_str())).collect::<Vec<_>>(),
            vec![(7, "English (Full)"), (8, "English (Full 2)"), (6, "English (SDH)")]
        );
    }

    #[test]
    fn ocr_cleanup_fixes_capital_i_confusions() {
        assert_eq!(clean_ocr_text("l'm sure |t's fine.\nlt is what l said."), "I'm sure It's fine.\nIt is what I said.");
        assert_eq!(clean_ocr_text("- WHAT lS THlS?\n- Hello , all"), "- WHAT IS THIS?\n- Hello, all");
        assert_eq!(clean_ocr_text("~\n  \nlittle lamb"), "little lamb");
        assert_eq!(clean_ocr_text("/ thought /t was\n/'m 7here, -/ know"), "I thought It was\nI'm There, -I know");
        assert_eq!(clean_ocr_text("AII the lights blink. WiII you fiIl it?"), "All the lights blink. Will you fill it?");
    }

    #[test]
    fn ocr_cleanup_restores_music_notes() {
        assert_eq!(clean_ocr_text("> Bells ring in the valley >"), "♪ Bells ring in the valley ♪");
        assert_eq!(clean_ocr_text("2 Clouds over the field >\n[$ music playing]"), "♪ Clouds over the field ♪\n[♪ music playing]");
        assert_eq!(clean_ocr_text("It costs $ 5"), "It costs $ 5");
    }

    #[test]
    fn vtt_output_uses_exact_millisecond_timings() {
        let vtt = build_vtt(&[(1_234, 3_600_001, "Hello\nthere".to_owned()), (5, 5, "skip".to_owned()), (6, 9, " ".to_owned())]);
        assert_eq!(vtt, "WEBVTT\n\n00:00:01.234 --> 01:00:00.001\nHello\nthere\n\n");
    }

    fn segment(pts: u32, kind: u8, body: &[u8]) -> Vec<u8> {
        let mut bytes = b"PG".to_vec();
        bytes.extend_from_slice(&pts.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.push(kind);
        bytes.extend_from_slice(&(body.len() as u16).to_be_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    fn composition(objects: &[(u16, u16, u16)], state: u8) -> Vec<u8> {
        let mut body = vec![0x07, 0x80, 0x04, 0x38, 0x10, 0x00, 0x01, state, 0x00, 0x00, objects.len() as u8];
        for (id, x, y) in objects {
            body.extend_from_slice(&id.to_be_bytes());
            body.extend_from_slice(&[0, 0]);
            body.extend_from_slice(&x.to_be_bytes());
            body.extend_from_slice(&y.to_be_bytes());
        }
        body
    }

    #[test]
    fn pgs_events_use_presentation_timestamps_and_decode_rle() {
        // 4x2 object: row 0 = color 1 x2 then color 0 x2 (run), row 1 = 4x color 1 (run with color).
        let rle = [1, 1, 0, 0x02, 0, 0, 0, 0x84, 1, 0, 0];
        let mut object = vec![0, 0, 0, 0xC0];
        object.extend_from_slice(&((rle.len() + 4) as u32).to_be_bytes()[1..]);
        object.extend_from_slice(&[0, 4, 0, 2]);
        object.extend_from_slice(&rle);
        let palette = [0, 0, 1, 235, 128, 128, 255];
        let mut data = Vec::new();
        data.extend(segment(90 * 1000, 0x16, &composition(&[(0, 100, 900)], 0x80)));
        data.extend(segment(90 * 1000, 0x14, &palette));
        data.extend(segment(90 * 1000, 0x15, &object));
        data.extend(segment(90 * 1000, 0x80, &[]));
        // Repeated identical composition must not split the event.
        data.extend(segment(90 * 1500, 0x16, &composition(&[(0, 100, 900)], 0x00)));
        data.extend(segment(90 * 1500, 0x80, &[]));
        data.extend(segment(90 * 2500, 0x16, &composition(&[], 0x00)));
        data.extend(segment(90 * 2500, 0x80, &[]));
        let events = parse_pgs(&data);
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].start_ms, events[0].end_ms), (1000, 2500));
        let bitmap = &events[0].bitmaps[0];
        assert_eq!((bitmap.x, bitmap.y, bitmap.width, bitmap.height), (100, 900, 4, 2));
        assert_eq!(bitmap.pixels, vec![20, 20, 255, 255, 20, 20, 20, 20]);
    }
}
