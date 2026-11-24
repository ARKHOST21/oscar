//! Text longer than a speech backend takes in one request (4000 characters
//! for some): split on sentence boundaries, spoken part by part, and the
//! parts joined into one file where the format allows it (MP3 frames follow
//! one another; WAV data chunks of the same format merge). Ogg Opus parts
//! are not joined here: the caller sends them one after another (a chat's
//! consecutive voice notes) or converts the joined MP3/WAV instead.

use super::AudioFormat;

/// `text` in parts of at most `limit` characters, cut after a sentence
/// where one ends in reach (`.`, `!`, `?`, `…`, `。`, a line break), else
/// after a comma or a space, else anywhere. Parts are trimmed; none is
/// empty.
pub fn split_for_speech(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(16);
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if rest.chars().count() <= limit {
            parts.push(rest.to_string());
            break;
        }
        // The byte offset just past `limit` characters.
        let reach = rest
            .char_indices()
            .nth(limit)
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let window = &rest[..reach];
        let cut = sentence_end(window)
            .or_else(|| last_of(window, &[',', ';', ':']))
            .or_else(|| last_of(window, &[' ', '\t']))
            .filter(|&at| at > 0)
            .unwrap_or(reach);
        let (part, after) = rest.split_at(cut);
        let part = part.trim();
        if !part.is_empty() {
            parts.push(part.to_string());
        }
        rest = after.trim_start();
    }
    parts
}

/// Just past the last sentence end in `window` (a closing quote or
/// bracket after it included).
fn sentence_end(window: &str) -> Option<usize> {
    let mut best = None;
    let mut chars = window.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let ends = match c {
            '\n' | '。' | '！' | '？' => true,
            '.' | '!' | '?' | '…' => chars.peek().is_none_or(|(_, n)| {
                n.is_whitespace() || matches!(n, '"' | '\'' | ')' | ']' | '»' | '”')
            }),
            _ => false,
        };
        if ends {
            let mut end = i + c.len_utf8();
            while let Some(&(j, n)) = chars.peek() {
                if matches!(n, '"' | '\'' | ')' | ']' | '»' | '”') {
                    end = j + n.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            best = Some(end);
        }
    }
    best
}

/// Just past the last of `marks` in `window`.
fn last_of(window: &str, marks: &[char]) -> Option<usize> {
    window
        .char_indices()
        .filter(|(_, c)| marks.contains(c))
        .map(|(i, c)| i + c.len_utf8())
        .next_back()
}

/// The parts as one file, when `format` allows it: MP3 one after another
/// (ID3 tags of the later parts dropped), WAV merged into one data chunk
/// when every part has the same format. `None`: they stay separate (Ogg
/// Opus, or WAV parts that differ).
pub fn join_audio(parts: &[Vec<u8>], format: AudioFormat) -> Option<Vec<u8>> {
    match parts {
        [] => None,
        [one] => Some(one.clone()),
        _ => match format {
            AudioFormat::Mp3 => {
                let mut out = parts[0].clone();
                for part in &parts[1..] {
                    out.extend_from_slice(strip_id3(part));
                }
                Some(out)
            }
            AudioFormat::Wav => join_wav(parts),
            AudioFormat::Opus => None,
        },
    }
}

/// An MP3 part without its leading ID3v2 tag.
fn strip_id3(mp3: &[u8]) -> &[u8] {
    if mp3.len() >= 10 && &mp3[..3] == b"ID3" {
        // Synchsafe size: 7 bits per byte.
        let size = mp3[6..10]
            .iter()
            .fold(0usize, |n, b| (n << 7) | usize::from(b & 0x7f));
        let footer = if mp3[5] & 0x10 != 0 { 10 } else { 0 };
        let end = 10 + size + footer;
        if end <= mp3.len() {
            return &mp3[end..];
        }
    }
    mp3
}

/// A WAV file's `fmt ` chunk and its `data`, if it is one.
fn wav_parts(wav: &[u8]) -> Option<(&[u8], &[u8])> {
    if wav.len() < 12 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let mut at = 12;
    let (mut fmt, mut data) = (None, None);
    while at + 8 <= wav.len() {
        let id = &wav[at..at + 4];
        let size =
            u32::from_le_bytes([wav[at + 4], wav[at + 5], wav[at + 6], wav[at + 7]]) as usize;
        let body_end = (at + 8 + size).min(wav.len());
        let body = &wav[at + 8..body_end];
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at = at + 8 + size + (size & 1);
    }
    Some((fmt?, data?))
}

fn join_wav(parts: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut fmt: Option<&[u8]> = None;
    let mut data = Vec::new();
    for part in parts {
        let (f, d) = wav_parts(part)?;
        match fmt {
            None => fmt = Some(f),
            Some(seen) if seen != f => return None,
            Some(_) => {}
        }
        data.extend_from_slice(d);
    }
    let fmt = fmt?;
    let riff = 4 + (8 + fmt.len()) + (8 + data.len());
    let mut out = Vec::with_capacity(riff + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(u32::try_from(riff).ok()?).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    out.extend_from_slice(fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(u32::try_from(data.len()).ok()?).to_le_bytes());
    out.extend_from_slice(&data);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_splits_after_sentences_within_the_limit() {
        let sentence = "This is a sentence of moderate length. ";
        let text = sentence.repeat(300);
        let parts = split_for_speech(&text, 4000);
        assert!(parts.len() >= 3, "{}", parts.len());
        for part in &parts {
            assert!(part.chars().count() <= 4000, "{}", part.chars().count());
            assert!(
                part.ends_with('.'),
                "cut after a sentence: …{}",
                &part[part.len() - 20..]
            );
        }
        assert_eq!(parts.join(" "), text.trim());
    }

    #[test]
    fn a_long_sentence_is_cut_at_a_comma_or_a_space_and_short_text_stays_whole() {
        let clause = "and then another clause follows, ";
        let text = format!("{}end.", clause.repeat(200));
        let parts = split_for_speech(&text, 500);
        assert!(parts.iter().all(|p| p.chars().count() <= 500));
        assert!(parts[0].ends_with(','), "{}", parts[0]);
        assert_eq!(split_for_speech("Short. Text!", 4000), vec!["Short. Text!"]);
        assert!(split_for_speech("   ", 4000).is_empty());
        // No spaces at all: cut anywhere, still within the limit.
        let parts = split_for_speech(&"x".repeat(1000), 300);
        assert_eq!(parts.len(), 4);
        // Multi-byte text is cut on character boundaries.
        let parts = split_for_speech(&"Hé là. ".repeat(500), 100);
        assert!(parts.iter().all(|p| p.chars().count() <= 100));
    }

    fn wav(samples: &[u8]) -> Vec<u8> {
        let fmt: [u8; 16] = [1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0];
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((4 + 24 + 8 + samples.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&fmt);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        out.extend_from_slice(samples);
        out
    }

    #[test]
    fn parts_join_where_the_format_allows() {
        let joined = join_audio(&[wav(&[1, 2]), wav(&[3, 4, 5, 6])], AudioFormat::Wav).unwrap();
        let (_, data) = wav_parts(&joined).unwrap();
        assert_eq!(data, [1, 2, 3, 4, 5, 6]);
        assert_eq!(
            u32::from_le_bytes([joined[4], joined[5], joined[6], joined[7]]) as usize,
            joined.len() - 8
        );

        let tagged = [
            b"ID3".as_slice(),
            &[4, 0, 0, 0, 0, 0, 2],
            &[9, 9],
            &[0xff, 0xfb, 7],
        ]
        .concat();
        let joined = join_audio(&[vec![0xff, 0xfb, 1], tagged], AudioFormat::Mp3).unwrap();
        assert_eq!(joined, [0xff, 0xfb, 1, 0xff, 0xfb, 7]);

        assert!(join_audio(&[vec![1], vec![2]], AudioFormat::Opus).is_none());
        assert_eq!(join_audio(&[vec![1]], AudioFormat::Opus), Some(vec![1]));
    }
}
