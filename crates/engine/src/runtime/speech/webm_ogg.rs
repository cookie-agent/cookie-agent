//! WebM with Opus, as browsers record it, moved into Ogg without decoding.
//!
//! A browser's `MediaRecorder` writes WebM as a live stream: no duration,
//! clusters of unknown size. Some transcription services must know a
//! recording's length before they take it and cannot read WebM's ("webm
//! duration parsing requires full EBML parser"). Ogg carries the length in
//! its last page's granule position, which every reader of Ogg Opus finds,
//! so the daemon sends a WebM recording as Ogg: the same Opus packets, in
//! another container (RFC 7845).

/// Opus always counts its samples at 48 kHz (RFC 7845 section 4).
const OPUS_RATE_MS: u64 = 48;

const EBML: u64 = 0x1A45_DFA3;
const SEGMENT: u64 = 0x1853_8067;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const CODEC_ID: u64 = 0x86;
const CODEC_PRIVATE: u64 = 0x63A2;
const CLUSTER: u64 = 0x1F43_B675;
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const SIMPLE_BLOCK: u64 = 0xA3;

/// The recording `webm` as Ogg Opus, or `None` when it is not WebM with
/// one Opus track whose blocks this reads (unlaced, as browsers write
/// them); the caller then sends it as it is.
pub(super) fn webm_to_ogg(webm: &[u8]) -> Option<Vec<u8>> {
    let (head, packets) = opus_packets(webm)?;
    if packets.is_empty() || !head.starts_with(b"OpusHead") {
        return None;
    }
    // A packet longer than one page holds is never written by a browser.
    if packets.iter().any(|packet| packet.len() / 255 + 1 > 255) {
        return None;
    }
    Some(ogg_opus(&head, &packets))
}

/// The Opus track's `OpusHead` and its packets, in order.
fn opus_packets(webm: &[u8]) -> Option<(Vec<u8>, Vec<&[u8]>)> {
    let mut reader = Reader { bytes: webm, at: 0 };
    let mut head = None;
    let mut opus_track = None;
    // The current track entry's number, codec, and private data.
    let mut entry: (Option<u64>, Option<&[u8]>, Option<&[u8]>) = (None, None, None);
    let mut entry_end = None;
    let mut packets = Vec::new();
    let mut first = true;
    while reader.at < webm.len() {
        if entry_end.is_some_and(|end| reader.at >= end) {
            finish_entry(&mut entry, &mut head, &mut opus_track);
            entry_end = None;
        }
        // A recording cut short keeps the packets before the cut.
        let Some(id) = reader.id() else { break };
        if first && id != EBML {
            return None;
        }
        first = false;
        let Some(size) = reader.size() else { break };
        match id {
            // Containers: their children follow, read in turn, so a live
            // stream's unknown sizes need no end.
            SEGMENT | TRACKS | CLUSTER | BLOCK_GROUP => {}
            TRACK_ENTRY => {
                finish_entry(&mut entry, &mut head, &mut opus_track);
                entry_end = Some(reader.at.checked_add(usize::try_from(size?).ok()?)?);
            }
            _ => {
                let Some(payload) = size
                    .and_then(|size| usize::try_from(size).ok())
                    .and_then(|size| reader.take(size))
                else {
                    break;
                };
                match id {
                    TRACK_NUMBER => entry.0 = Some(unsigned(payload)?),
                    CODEC_ID => entry.1 = Some(payload),
                    CODEC_PRIVATE => entry.2 = Some(payload),
                    SIMPLE_BLOCK | BLOCK => {
                        finish_entry(&mut entry, &mut head, &mut opus_track);
                        let (track, frame) = block_frame(payload)?;
                        if Some(track) == opus_track {
                            packets.push(frame);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    finish_entry(&mut entry, &mut head, &mut opus_track);
    Some((head?, packets))
}

/// Takes the track entry read so far: the first Opus track is the one kept.
fn finish_entry(
    entry: &mut (Option<u64>, Option<&[u8]>, Option<&[u8]>),
    head: &mut Option<Vec<u8>>,
    opus_track: &mut Option<u64>,
) {
    if let (Some(number), Some(b"A_OPUS"), Some(private)) = *entry
        && opus_track.is_none()
    {
        *opus_track = Some(number);
        *head = Some(private.to_vec());
    }
    *entry = (None, None, None);
}

/// A block's track and its one frame; `None` for a laced block.
fn block_frame(block: &[u8]) -> Option<(u64, &[u8])> {
    let mut reader = Reader {
        bytes: block,
        at: 0,
    };
    let track = reader.size()??;
    // A 16-bit relative timecode, then the flags.
    reader.take(2)?;
    let flags = *reader.take(1)?.first()?;
    if flags & 0x06 != 0 {
        return None;
    }
    Some((track, &block[reader.at..]))
}

fn unsigned(bytes: &[u8]) -> Option<u64> {
    (bytes.len() <= 8).then(|| {
        bytes
            .iter()
            .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
    })
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(length)?;
        let taken = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    /// The width of the variable-length integer starting with `first`.
    fn width(first: u8, most: u32) -> Option<usize> {
        let width = first.leading_zeros() + 1;
        (width <= most).then_some(width as usize)
    }

    /// An element ID, its length marker kept.
    fn id(&mut self) -> Option<u64> {
        let width = Self::width(*self.bytes.get(self.at)?, 4)?;
        unsigned(self.take(width)?)
    }

    /// An element size, `Some(None)` for an unknown one.
    fn size(&mut self) -> Option<Option<u64>> {
        let width = Self::width(*self.bytes.get(self.at)?, 8)?;
        let bytes = self.take(width)?;
        let marker_free = bits_after_marker(width);
        let value = unsigned(bytes)? & marker_free;
        Some((value != marker_free).then_some(value))
    }
}

/// The value bits of a variable-length integer `width` bytes long.
fn bits_after_marker(width: usize) -> u64 {
    (1u64 << (7 * width)) - 1
}

/// How many 48 kHz samples an Opus packet holds (RFC 6716 section 3.1).
fn packet_samples(packet: &[u8]) -> u64 {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let config = toc >> 3;
    // A frame's length in tenths of a millisecond.
    let tenths: u64 = match config {
        0..=11 => [100, 200, 400, 600][usize::from(config & 3)],
        12..=15 => [100, 200][usize::from(config & 1)],
        _ => [25, 50, 100, 200][usize::from(config & 3)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |count| u64::from(count & 0x3F)),
    };
    frames * tenths * OPUS_RATE_MS / 10
}

/// `head` and `packets` as an Ogg Opus stream.
fn ogg_opus(head: &[u8], packets: &[&[u8]]) -> Vec<u8> {
    const SERIAL: u32 = 0x636F_6F6B;
    let mut out =
        Vec::with_capacity(packets.iter().map(|packet| packet.len() + 2).sum::<usize>() + 1024);
    let mut sequence = 0;
    let mut page = |out: &mut Vec<u8>, kind: u8, granule: u64, packets: &[&[u8]]| {
        write_page(out, kind, granule, SERIAL, sequence, packets);
        sequence += 1;
    };
    page(&mut out, 0x02, 0, &[head]);
    let vendor = b"cookie-agent";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    page(&mut out, 0x00, 0, &[&tags]);
    let mut granule = 0;
    let mut start = 0;
    while start < packets.len() {
        // As many packets as 255 lacing values hold, at most about a
        // second of audio a page.
        let mut end = start;
        let mut segments = 0;
        while end < packets.len() && end - start < 50 {
            let needed = packets[end].len() / 255 + 1;
            if segments + needed > 255 {
                break;
            }
            segments += needed;
            granule += packet_samples(packets[end]);
            end += 1;
        }
        let kind = if end == packets.len() { 0x04 } else { 0x00 };
        page(&mut out, kind, granule, &packets[start..end]);
        start = end;
    }
    out
}

/// One page holding whole `packets`.
fn write_page(
    out: &mut Vec<u8>,
    kind: u8,
    granule: u64,
    serial: u32,
    sequence: u32,
    packets: &[&[u8]],
) {
    let mut lacing = Vec::new();
    for packet in packets {
        lacing.extend(std::iter::repeat_n(255u8, packet.len() / 255));
        lacing.push((packet.len() % 255) as u8);
    }
    let start = out.len();
    page_header(out, kind, granule, serial, sequence, &lacing);
    for packet in packets {
        out.extend_from_slice(packet);
    }
    seal(out, start);
}

fn page_header(
    out: &mut Vec<u8>,
    kind: u8,
    granule: u64,
    serial: u32,
    sequence: u32,
    lacing: &[u8],
) {
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(kind);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(lacing);
}

/// Writes the checksum of the page starting at `start`.
fn seal(out: &mut [u8], start: usize) {
    let crc = ogg_crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

/// Ogg's CRC-32: polynomial 0x04C11DB7, no reflection, zero start.
pub(super) fn ogg_crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |crc, byte| {
        let mut crc = crc ^ (u32::from(*byte) << 24);
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
        crc
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second and a bit of a 440 Hz tone, recorded by Chrome's
    /// `MediaRecorder` as `audio/webm;codecs=opus`.
    const TONE: &[u8] = include_bytes!("fixtures/tone.webm");

    /// The pages of an Ogg stream: their header type, granule, and data,
    /// each checksum checked.
    fn pages(ogg: &[u8]) -> Vec<(u8, u64, Vec<u8>)> {
        let mut pages = Vec::new();
        let mut at = 0;
        while at < ogg.len() {
            assert_eq!(&ogg[at..at + 4], b"OggS");
            let segments = usize::from(ogg[at + 26]);
            let lacing = &ogg[at + 27..at + 27 + segments];
            let length = lacing
                .iter()
                .map(|value| usize::from(*value))
                .sum::<usize>();
            let end = at + 27 + segments + length;
            let mut page = ogg[at..end].to_vec();
            let crc = u32::from_le_bytes(page[22..26].try_into().unwrap());
            page[22..26].fill(0);
            assert_eq!(ogg_crc(&page), crc, "page at {at}");
            let granule = u64::from_le_bytes(ogg[at + 6..at + 14].try_into().unwrap());
            pages.push((ogg[at + 5], granule, ogg[at + 27 + segments..end].to_vec()));
            at = end;
        }
        pages
    }

    #[test]
    fn a_browser_recording_moves_into_ogg_with_its_length() {
        let ogg = webm_to_ogg(TONE).expect("a WebM Opus recording");
        let pages = pages(&ogg);
        assert_eq!(pages[0].0, 0x02, "the first page begins the stream");
        assert!(pages[0].2.starts_with(b"OpusHead"));
        assert!(pages[1].2.starts_with(b"OpusTags"));
        let last = pages.last().unwrap();
        assert_eq!(last.0 & 0x04, 0x04, "the last page ends the stream");
        let pre_skip = u64::from(u16::from_le_bytes(pages[0].2[10..12].try_into().unwrap()));
        // The recording is 1.2 s long; MediaRecorder starts and stops
        // within a frame or two of that.
        let seconds = (last.1 - pre_skip) as f64 / 48_000.0;
        assert!((0.9..1.6).contains(&seconds), "{seconds} s");
        // Every packet came across: the audio bytes add up.
        let (_, packets) = opus_packets(TONE).unwrap();
        let audio = pages[2..].iter().map(|page| page.2.len()).sum::<usize>();
        assert_eq!(
            audio,
            packets.iter().map(|packet| packet.len()).sum::<usize>()
        );
    }

    #[test]
    fn what_is_not_webm_opus_is_left_alone() {
        assert_eq!(webm_to_ogg(b"\x1a\x45\xdf\xa3 opus frames"), None);
        assert_eq!(webm_to_ogg(b"OggS"), None);
    }

    #[test]
    fn a_recording_cut_short_keeps_what_came_before_the_cut() {
        let whole = opus_packets(TONE).unwrap().1.len();
        let cut = opus_packets(&TONE[..TONE.len() / 2]).unwrap().1.len();
        assert!(cut > 0 && cut < whole, "{cut} of {whole}");
        assert!(webm_to_ogg(&TONE[..TONE.len() / 2]).is_some());
    }

    #[test]
    fn packet_lengths_follow_the_table_of_contents() {
        // Config 31 (CELT, 20 ms), one frame.
        assert_eq!(packet_samples(&[31 << 3]), 960);
        // Config 0 (SILK, 10 ms), two frames.
        assert_eq!(packet_samples(&[1]), 960);
        // Config 16 (CELT, 2.5 ms), a count of three frames.
        assert_eq!(packet_samples(&[(16 << 3) | 3, 3]), 360);
    }
}
