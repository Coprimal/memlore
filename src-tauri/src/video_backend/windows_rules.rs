//! The parts of the Windows video backend that need no Windows, so that their
//! tests run on every OS.

use std::io::{Read, Seek, SeekFrom};

/// One second in Media Foundation's time unit, 100 ns.
pub(super) const SECOND: i64 = 10_000_000;

/// The largest delay that frame reordering is taken to cause.
const MAX_REORDER_DELAY: i64 = SECOND / 4;

/// The longest silence that an AAC encoder puts in front of the sound, which the
/// file then says to skip.
const MAX_SOUND_LEAD_IN: i64 = SECOND / 10;

/// How much an edit list may leave out at the end of a track.
const MAX_CUT_END: i64 = SECOND / 4;

/// How far apart the tracks may start. The writer keeps a larger gap only as a
/// note in the file that Windows itself ignores (seen on Windows 11 26H2).
const MAX_START_GAP: i64 = SECOND / 25;

/// Larger frames are refused before they are decoded. The pixel count covers 8K
/// video in either orientation. The same limits as on Linux.
const MAX_FRAME_EDGE: u32 = 8192;
const MAX_FRAME_PIXELS: u64 = 8192 * 4320;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Container {
    /// MP4 or QuickTime.
    Mp4,
    /// Matroska or WebM.
    Matroska,
}

impl Container {
    /// `None` for anything else, by the first bytes of the file.
    pub(super) fn of(head: &[u8]) -> Option<Self> {
        if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            return Some(Self::Matroska);
        }
        match head.get(4..8)? {
            b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" => Some(Self::Mp4),
            _ => None,
        }
    }
}

pub(super) fn is_too_large(width: u32, height: u32) -> bool {
    width.max(height) > MAX_FRAME_EDGE || u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS
}

/// What to take off every time of a track whose first sample comes at `start`.
///
/// The video of an MP4 with reordered frames starts a little late and says to
/// skip that, which Windows ignores: the picture would lag behind the sound, for
/// good. Any other late start is meant.
pub(super) fn reorder_delay(start: i64, is_video: bool, container: Container) -> i64 {
    let can_be_reordering = is_video && container == Container::Mp4;
    if can_be_reordering && (0..=MAX_REORDER_DELAY).contains(&start) {
        start
    } else {
        0
    }
}

/// Whether tracks that start at these times stay in step in the new file.
pub(super) fn do_start_together(starts: &[i64]) -> bool {
    let (first, last) = (starts.iter().min(), starts.iter().max());
    first
        .zip(last)
        .is_none_or(|(first, last)| last.saturating_sub(*first) <= MAX_START_GAP)
}

/// Whether an MP4 plays the way its tracks are stored. Its edit lists can start a
/// track later, skip its beginning or cut out a part, and Windows passes on none
/// of that: sound and picture would be out of step, or a cut part be back.
/// `false` also when the file cannot be read this way.
pub(super) fn is_mp4_unedited(file: &mut (impl Read + Seek)) -> std::io::Result<bool> {
    let movie = read_movie_box(file)?;
    Ok(movie.is_some_and(|movie| has_no_real_edit(&movie).unwrap_or(false)))
}

/// The content of the `moov` box, which describes the tracks.
fn read_movie_box(file: &mut (impl Read + Seek)) -> std::io::Result<Option<Vec<u8>>> {
    const MAX_LENGTH: u64 = 64 << 20;
    let mut at = 0u64;
    // A real file has a handful of boxes at this level, or one per fragment.
    for _ in 0..10_000 {
        let mut head = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        file.by_ref().take(16).read_to_end(&mut head)?;
        let Some((kind, start, size)) = box_header(&head) else {
            return Ok(None);
        };
        if kind == *b"moov" {
            let length = size - start;
            if length > MAX_LENGTH {
                return Ok(None);
            }
            let mut movie = Vec::new();
            file.seek(SeekFrom::Start(at + start))?;
            file.by_ref().take(length).read_to_end(&mut movie)?;
            return Ok((movie.len() as u64 == length).then_some(movie));
        }
        match at.checked_add(size) {
            Some(next) => at = next,
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// The kind of a box, where its content starts, and its size with the header.
/// `None` for a damaged one, and for one without a size, which ends the file.
fn box_header(bytes: &[u8]) -> Option<([u8; 4], u64, u64)> {
    let kind = bytes.get(4..8)?.try_into().ok()?;
    let (start, size) = match number(bytes, 0)? {
        1 => (16, wide_number(bytes, 8)?),
        size => (8, u64::from(size)),
    };
    (size >= start).then_some((kind, start, size))
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn wide_number(bytes: &[u8], at: usize) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(bytes.try_into().ok()?))
}

/// The boxes of one kind in the content of another.
fn boxes<'a>(mut content: &'a [u8], wanted: &[u8; 4]) -> Option<Vec<&'a [u8]>> {
    let mut found = Vec::new();
    // QuickTime can end a list with four zero bytes.
    while content.len() >= 8 {
        let (kind, start, size) = box_header(content)?;
        let (start, size) = (start as usize, usize::try_from(size).ok()?);
        let inner = content.get(start..size)?;
        if kind == *wanted {
            found.push(inner);
        }
        content = &content[size..];
    }
    Some(found)
}

fn first_box<'a>(content: &'a [u8], wanted: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(content, wanted)?.first().copied()
}

/// The times of an `mvhd` or `mdhd` box.
struct Clock {
    units_per_second: i128,
    /// `None` when the file does not say.
    length: Option<i128>,
}

impl Clock {
    fn of(header: &[u8]) -> Option<Self> {
        let (units, length) = if *header.first()? == 1 {
            let length = wide_number(header, 24)?;
            (number(header, 20)?, Some(length).filter(|n| *n != u64::MAX))
        } else {
            let length = number(header, 16)?;
            let is_known = length != u32::MAX;
            (number(header, 12)?, is_known.then_some(u64::from(length)))
        };
        (units > 0).then(|| Self {
            units_per_second: units.into(),
            length: length.filter(|n| *n > 0).map(i128::from),
        })
    }
}

/// `None` when the boxes are damaged.
fn has_no_real_edit(movie: &[u8]) -> Option<bool> {
    let movie_clock = Clock::of(first_box(movie, b"mvhd")?)?;
    for track in boxes(movie, b"trak")? {
        let media = first_box(track, b"mdia")?;
        let handler = first_box(media, b"hdlr")?.get(8..12)?;
        let max_skip = match handler {
            b"vide" => MAX_REORDER_DELAY,
            b"soun" => MAX_SOUND_LEAD_IN,
            _ => continue,
        };
        let clock = Clock::of(first_box(media, b"mdhd")?)?;
        for edits in boxes(track, b"edts")? {
            for list in boxes(edits, b"elst")? {
                if !is_harmless(list, max_skip, &movie_clock, &clock)? {
                    return Some(false);
                }
            }
        }
    }
    Some(true)
}

/// Whether an edit list only says what every encoder writes: the whole track at
/// its normal speed, from `max_skip` after its start at most, and hardly later
/// than the file starts. An edit has its length in the time of the movie and its
/// start in the time of the track.
fn is_harmless(list: &[u8], max_skip: i64, movie: &Clock, track: &Clock) -> Option<bool> {
    const WAIT: i64 = -1;
    const NORMAL_SPEED: u32 = 0x0001_0000;
    let is_wide = *list.first()? == 1;
    let second = i128::from(SECOND);
    let (mut wait, mut parts) = (0, 0);
    for index in 0..number(list, 4)? as usize {
        let (length, from, speed) = if is_wide {
            let at = index.checked_mul(20)?.checked_add(8)?;
            let edit = list.get(at..)?;
            let from = wide_number(edit, 8)? as i64;
            (wide_number(edit, 0)?, from, number(edit, 16)?)
        } else {
            let at = index.checked_mul(12)?.checked_add(8)?;
            let edit = list.get(at..)?;
            let from = i64::from(number(edit, 4)? as i32);
            (number(edit, 0)?.into(), from, number(edit, 8)?)
        };
        let length = i128::from(length);
        if speed != NORMAL_SPEED || from < WAIT {
            return Some(false);
        }
        if from == WAIT {
            wait += length;
            continue;
        }
        parts += 1;
        let from = i128::from(from);
        if from * second > i128::from(max_skip) * track.units_per_second {
            return Some(false);
        }
        // Zero stands for the whole track, in a file made of fragments.
        if let Some(whole) = track.length.filter(|_| length > 0) {
            // Both in units of the movie times units of the track per second.
            let units = movie.units_per_second * track.units_per_second;
            let end = from * movie.units_per_second + length * track.units_per_second;
            let left_out = whole * movie.units_per_second - end;
            if left_out * second > i128::from(MAX_CUT_END) * units {
                return Some(false);
            }
        }
    }
    let is_on_time = wait * second <= i128::from(MAX_START_GAP) * movie.units_per_second;
    Some(is_on_time && parts <= 1)
}

/// The rows of a BGRX frame as RGB, without the padding behind each row. `top` is
/// where the top row starts in `bytes`, `pitch` the way from one row to the
/// next: negative when the bottom row comes first. `None` when a row is missing.
pub(super) fn bgrx_to_rgb(
    bytes: &[u8],
    top: usize,
    pitch: isize,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in 0..height as isize {
        let start = top.checked_add_signed(pitch.checked_mul(row)?)?;
        let pixels = bytes.get(start..start.checked_add(width as usize * 4)?)?;
        rgb.extend(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0]]),
        );
    }
    Some(rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rows_are_copied_without_padding_and_top_first() {
        // Two rows of two pixels, each row followed by four bytes of padding.
        let bytes = [
            1, 2, 3, 0, 4, 5, 6, 0, 99, 99, 99, 99, //
            7, 8, 9, 0, 10, 11, 12, 0, 99, 99, 99, 99,
        ];
        let (first, second) = ([3, 2, 1, 6, 5, 4], [9, 8, 7, 12, 11, 10]);
        let top_down = bgrx_to_rgb(&bytes, 0, 12, 2, 2).unwrap();
        assert_eq!(top_down, [first, second].concat());
        let bottom_up = bgrx_to_rgb(&bytes, 12, -12, 2, 2).unwrap();
        assert_eq!(bottom_up, [second, first].concat());

        // The padding behind the last row can be missing, a pixel cannot.
        assert!(bgrx_to_rgb(&bytes[..20], 0, 12, 2, 2).is_some());
        assert_eq!(bgrx_to_rgb(&bytes[..19], 0, 12, 2, 2), None);
        // A third row before or behind the buffer, and a start outside it.
        assert_eq!(bgrx_to_rgb(&bytes, 0, 12, 2, 3), None);
        assert_eq!(bgrx_to_rgb(&bytes, 12, -12, 2, 3), None);
        assert_eq!(bgrx_to_rgb(&bytes, usize::MAX, 12, 2, 2), None);
        for (width, height) in [(0, 0), (0, 2), (2, 0)] {
            assert_eq!(bgrx_to_rgb(&bytes, 0, 12, width, height), Some(vec![]));
        }
    }

    #[test]
    fn only_mp4_and_matroska_files_are_opened() {
        for (head, expected) in [
            (&b"\0\0\0\x20ftypisom"[..], Some(Container::Mp4)),
            (b"\0\0\0\x08wide", Some(Container::Mp4)),
            (b"\x1A\x45\xDF\xA3\x01\0\0\0", Some(Container::Matroska)),
            (b"\x1A\x45\xDF", None),
            (b"\0\0\0\x20fty", None),
            (b"", None),
            (b"#EXTM3U\nhttp://", None),
            (b"RIFF\0\0\0\0AVI ", None),
            (b"text and then ftyp", None),
        ] {
            assert_eq!(Container::of(head), expected, "{head:?}");
        }
    }

    #[test]
    fn only_the_reorder_delay_of_an_mp4_video_is_taken_off() {
        let late = SECOND / 5;
        assert_eq!(reorder_delay(late, true, Container::Mp4), late);
        assert_eq!(
            reorder_delay(MAX_REORDER_DELAY, true, Container::Mp4),
            MAX_REORDER_DELAY
        );
        for (start, is_video, container) in [
            (MAX_REORDER_DELAY + 1, true, Container::Mp4),
            (-2 * SECOND, true, Container::Mp4),
            (late, false, Container::Mp4),
            (late, true, Container::Matroska),
            (late, false, Container::Matroska),
        ] {
            assert_eq!(
                reorder_delay(start, is_video, container),
                0,
                "{start} {is_video} {container:?}"
            );
        }
    }

    #[test]
    fn tracks_that_start_apart_are_noticed() {
        let late = SECOND / 5;
        for (starts, expected) in [
            (&[][..], true),
            (&[late], true),
            (&[late, late + MAX_START_GAP], true),
            (&[0, MAX_START_GAP + 1], false),
            (&[late, 0], false),
            (&[0, -2 * SECOND], false),
            (&[i64::MIN, i64::MAX], false),
        ] {
            assert_eq!(do_start_together(starts), expected, "{starts:?}");
        }
    }

    fn mp4_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u32 + 8).to_be_bytes();
        [&size[..], kind, content].concat()
    }

    /// The same with a 64-bit size.
    fn wide_mp4_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u64 + 16).to_be_bytes();
        [&[0, 0, 0, 1][..], kind, &size, content].concat()
    }

    /// The length of each track in the tests, in 1/1000 s.
    const LENGTH: u32 = 2000;
    const NORMAL_SPEED: u32 = 0x0001_0000;

    /// `mvhd` or `mdhd`, version 0.
    fn header(kind: &[u8; 4], units: u32) -> Vec<u8> {
        let content = [&[0; 12][..], &units.to_be_bytes(), &LENGTH.to_be_bytes()];
        mp4_box(kind, &[content.concat(), vec![0; 4]].concat())
    }

    /// The same in version 1, with 64-bit times.
    fn wide_header(kind: &[u8; 4]) -> Vec<u8> {
        let length = u64::from(LENGTH).to_be_bytes();
        let content = [&[1][..], &[0; 19], &1000u32.to_be_bytes(), &length, &[0; 4]];
        wide_mp4_box(kind, &content.concat())
    }

    fn handler(kind: &[u8; 4]) -> Vec<u8> {
        mp4_box(b"hdlr", &[&[0; 8][..], kind, &[0; 13]].concat())
    }

    /// `count` is what the list claims. Each edit is a length and where it starts
    /// in the track, in 1/1000 s.
    fn edit_list(count: usize, edits: &[(u32, i32)], speed: u32) -> Vec<u8> {
        let mut list = [[0; 4], (count as u32).to_be_bytes()].concat();
        for (length, from) in edits {
            list.extend(length.to_be_bytes());
            list.extend(from.to_be_bytes());
            list.extend(speed.to_be_bytes());
        }
        mp4_box(b"edts", &mp4_box(b"elst", &list))
    }

    fn track(kind: &[u8; 4], edits: &[(u32, i32)]) -> Vec<u8> {
        let media = mp4_box(b"mdia", &[header(b"mdhd", 1000), handler(kind)].concat());
        let edits = edit_list(edits.len(), edits, NORMAL_SPEED);
        mp4_box(b"trak", &[edits, media].concat())
    }

    fn is_unedited(file: &[u8]) -> bool {
        is_mp4_unedited(&mut std::io::Cursor::new(file)).unwrap()
    }

    #[test]
    fn edits_that_windows_would_drop_are_noticed() {
        let file = |tracks: &[Vec<u8>]| {
            let movie = mp4_box(b"moov", &[header(b"mvhd", 1000), tracks.concat()].concat());
            [mp4_box(b"ftyp", b"isom"), mp4_box(b"mdat", &[7; 99]), movie].concat()
        };
        for (what, video, sound, expected) in [
            ("none", &[][..], &[][..], true),
            // What encoders write: frame reordering, and the AAC start-up.
            ("usual", &[(2000, 67)], &[(2000, 48)], true),
            (
                "late by a frame",
                &[(33, -1), (2000, 0)],
                &[(2000, 0)],
                true,
            ),
            ("late sound", &[(2000, 0)], &[(200, -1), (1800, 0)], false),
            (
                "late picture",
                &[(200, -1), (1800, 67)],
                &[(2000, 0)],
                false,
            ),
            ("trimmed", &[(1000, 900)], &[(1000, 0)], false),
            ("trimmed sound", &[(1800, 0)], &[(1800, 200)], false),
            ("cut end", &[(1000, 0)], &[(2000, 0)], false),
            ("cut end of the sound", &[(2000, 0)], &[(1000, 0)], false),
            ("hardly cut end", &[(1800, 0)], &[(2000, 0)], true),
            ("whole track", &[(0, 67)], &[(0, 0)], true),
            ("no such start", &[(2000, -5000)], &[(2000, 0)], false),
            ("cut", &[(500, 0), (500, 1500)], &[(1000, 0)], false),
        ] {
            let tracks = [track(b"vide", video), track(b"soun", sound)];
            assert_eq!(is_unedited(&file(&tracks)), expected, "{what}");
        }
        // Phones add tracks with notes, which are left out anyway.
        let notes = [track(b"vide", &[]), track(b"meta", &[(900, -1)])];
        assert!(is_unedited(&file(&notes)));
    }

    #[test]
    fn edits_that_change_the_speed_are_noticed() {
        for (speed, expected) in [(NORMAL_SPEED, true), (0, false), (0x8000, false)] {
            let edits = edit_list(1, &[(LENGTH, 0)], speed);
            let media = [header(b"mdhd", 1000), handler(b"vide")].concat();
            let track = [edits, mp4_box(b"mdia", &media)].concat();
            let movie = [header(b"mvhd", 1000), mp4_box(b"trak", &track)].concat();
            assert_eq!(is_unedited(&mp4_box(b"moov", &movie)), expected, "{speed}");
        }
    }

    /// Version 1 boxes with 64-bit times, and boxes with 64-bit sizes.
    #[test]
    fn edits_in_wide_boxes_are_read_too() {
        let file = |length: u64, from: i64, speed: u32| {
            let edit = [
                &[1, 0, 0, 0, 0, 0, 0, 1][..],
                &length.to_be_bytes(),
                &from.to_be_bytes(),
                &speed.to_be_bytes(),
            ];
            let edits = wide_mp4_box(b"edts", &wide_mp4_box(b"elst", &edit.concat()));
            let media = [wide_header(b"mdhd"), handler(b"vide")].concat();
            let track = [edits, wide_mp4_box(b"mdia", &media)].concat();
            let movie = [wide_header(b"mvhd"), wide_mp4_box(b"trak", &track)].concat();
            let data = wide_mp4_box(b"mdat", &[7; 99]);
            [data, wide_mp4_box(b"moov", &movie)].concat()
        };
        for (length, from, speed, expected) in [
            (2000, 67, NORMAL_SPEED, true),
            (2000, 900, NORMAL_SPEED, false),
            (1000, 0, NORMAL_SPEED, false),
            (200, -1, NORMAL_SPEED, false),
            (2000, -5000, NORMAL_SPEED, false),
            (2000, 0, 0x8000, false),
            (u64::MAX, i64::MAX, NORMAL_SPEED, false),
        ] {
            let what = format!("{length} {from} {speed}");
            assert_eq!(is_unedited(&file(length, from, speed)), expected, "{what}");
        }
    }

    #[test]
    fn a_damaged_mp4_is_not_called_unedited() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/video_1280x720_2s.mp4"
        );
        let whole = std::fs::read(path).unwrap();
        assert!(is_unedited(&whole));

        let movie = whole.windows(4).position(|w| w == b"moov").unwrap();
        for end in [0, 7, movie, movie + 4, movie + 200] {
            assert!(!is_unedited(&whole[..end]), "cut at {end}");
        }
        // A box that claims to be shorter than its own header, or endless.
        for size in [2, 7, u32::MAX] {
            let mut broken = whole.clone();
            broken[movie + 4..][..4].copy_from_slice(&size.to_be_bytes());
            assert!(!is_unedited(&broken), "size {size}");
        }
        // Times without a unit, and a list that claims more edits than it has.
        for (movie_units, media_units, count) in [(0, 1000, 1), (1000, 0, 1), (1000, 1000, 2)] {
            let edits = edit_list(count, &[(LENGTH, 0)], NORMAL_SPEED);
            let media = [header(b"mdhd", media_units), handler(b"vide")].concat();
            let track = [edits, mp4_box(b"mdia", &media)].concat();
            let movie = [header(b"mvhd", movie_units), mp4_box(b"trak", &track)].concat();
            let what = format!("{movie_units} {media_units} {count}");
            assert!(!is_unedited(&mp4_box(b"moov", &movie)), "{what}");
        }
        let looping = [&[0, 0, 0, 1][..], b"free", &[0; 8]].concat();
        assert!(!is_unedited(&looping));
    }

    #[test]
    fn frames_beyond_8k_are_refused() {
        for (size, expected) in [
            ((8192, 4320), false),
            ((4320, 8192), false),
            ((8193, 16), true),
            ((16, 8193), true),
            ((8192, 4321), true),
            ((u32::MAX, u32::MAX), true),
        ] {
            assert_eq!(is_too_large(size.0, size.1), expected, "{size:?}");
        }
    }
}
