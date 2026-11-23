//! Decode mono or stereo Ogg Opus to offline PCM.

use std::{
    io::{Read, Seek},
    path::Path,
};

use deku::{DekuContainerRead, DekuRead};
use ogg::{Packet, reading::PacketReader};
use rusty_opus::OpusDecoder;

use crate::{Audio, Error};

pub(crate) const OPUS_HEAD: &[u8] = b"OpusHead";
const SAMPLE_RATE: u32 = 48_000;
const MAX_PACKET_FRAMES: usize = 5_760; // 120 ms at 48 kHz, per channel.

#[derive(DekuRead)]
#[deku(endian = "little", magic = b"OpusHead")]
struct OpusHeader {
    version: u8,
    channels: u8,
    pre_skip: u16,
    _input_sample_rate: u32,
    output_gain: i16,
    channel_mapping_family: u8,
}

pub(crate) fn read_packet(
    packets: &mut PacketReader<impl Read + Seek>,
    path: &Path,
) -> Result<Option<Packet>, Error> {
    packets.read_packet().map_err(|source| Error::ReadOggAudio {
        path: path.into(),
        source,
    })
}

pub(crate) fn decode(
    mut packets: PacketReader<impl Read + Seek>,
    header: Packet,
    path: &Path,
) -> Result<Audio, Error> {
    if !header.first_in_stream() || !header.last_in_page() || header.absgp_page() != 0 {
        return Err(Error::InvalidAudio("invalid Ogg Opus identification page"));
    }
    let serial = header.stream_serial();
    let (_, header) = OpusHeader::from_bytes((&header.data, 0))
        .map_err(|_| Error::InvalidAudio("invalid Opus identification header"))?;
    if header.version > 15 {
        return Err(Error::InvalidAudio(
            "unsupported Opus identification header version",
        ));
    }
    if !(1..=2).contains(&header.channels) || header.channel_mapping_family != 0 {
        return Err(Error::InvalidAudio(
            "expected mono or stereo Opus channel mapping family 0",
        ));
    }

    let tags =
        read_packet(&mut packets, path)?.ok_or(Error::InvalidAudio("missing OpusTags header"))?;
    // Read the comment packet as a whole, including when it spans several Ogg pages.
    if tags.stream_serial() != serial
        || !tags.last_in_page()
        || tags.absgp_page() != 0
        || tags.data.len() < 16
        || !tags.data.starts_with(b"OpusTags")
    {
        return Err(Error::InvalidAudio("invalid OpusTags header"));
    }

    let channels = usize::from(header.channels);
    let codec_error = |source| Error::DecodeOpus {
        path: path.into(),
        source,
    };
    let mut decoder = OpusDecoder::new(SAMPLE_RATE as i32, channels).map_err(codec_error)?;
    let mut buffer = [0.0; MAX_PACKET_FRAMES * 2];
    let mut samples = Vec::new();
    let mut skip = usize::from(header.pre_skip);
    let gain = 10.0_f32.powf(f32::from(header.output_gain) / (20.0 * 256.0));
    let mut decoded_frames = 0_u64;
    let mut page_start = 0;
    let mut initial_granule = None;

    loop {
        let packet = read_packet(&mut packets, path)?.ok_or(Error::InvalidAudio(
            "Ogg Opus stream ended before its final audio page",
        ))?;
        if packet.stream_serial() != serial {
            return Err(Error::InvalidAudio("expected one Ogg Opus logical stream"));
        }
        // An empty packet invokes packet-loss concealment in the codec API.
        if packet.data.is_empty() {
            return Err(Error::InvalidAudio("empty Opus audio packet"));
        }
        let frames = decoder
            .decode(&packet.data, MAX_PACKET_FRAMES, &mut buffer)
            .map_err(codec_error)?;
        decoded_frames += frames as u64;

        let skipped = skip.min(frames);
        skip -= skipped;
        let pcm = &buffer[skipped * channels..frames * channels];
        samples.try_reserve(pcm.len())?;
        samples.extend(pcm.iter().map(|sample| sample * gain));

        if !packet.last_in_page() {
            continue;
        }
        let granule = packet.absgp_page();
        let invalid_granule = Error::InvalidAudio("invalid Ogg Opus granule position");
        if granule > i64::MAX as u64 {
            return Err(invalid_granule);
        }

        // A cropped stream can start at a nonzero granule. The final page
        // may trim samples from any packet on it.
        // https://www.rfc-editor.org/rfc/rfc7845#section-4.4
        if packet.last_in_stream() {
            let end = match initial_granule {
                Some(start) => granule.checked_sub(start).ok_or(invalid_granule)?,
                None => granule.min(decoded_frames),
            };
            if !(page_start.max(u64::from(header.pre_skip))..=decoded_frames).contains(&end) {
                return Err(Error::InvalidAudio(
                    "invalid final Ogg Opus granule position",
                ));
            }
            let kept_frames = usize::try_from(end - u64::from(header.pre_skip))
                .map_err(|_| Error::AudioTooLarge)?;
            samples.truncate(kept_frames * channels);
            break;
        }

        let position = granule.checked_sub(decoded_frames).ok_or(invalid_granule)?;
        if *initial_granule.get_or_insert(position) != position {
            return Err(Error::InvalidAudio(
                "discontinuous Ogg Opus granule positions",
            ));
        }
        page_start = decoded_frames;
    }

    if read_packet(&mut packets, path)?.is_some() {
        return Err(Error::InvalidAudio("expected one Ogg Opus logical stream"));
    }
    Audio::new(samples, SAMPLE_RATE, u16::from(header.channels))
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use ogg::writing::{PacketWriteEndInfo, PacketWriter};
    use rusty_opus::{Application, OpusEncoder};

    use super::*;

    const FRAMES: usize = 960;
    const SERIAL: u32 = 17;

    fn header(channels: u8, pre_skip: u16, gain: i16) -> Vec<u8> {
        let mut bytes = b"OpusHead\x01".to_vec();
        bytes.push(channels);
        bytes.extend_from_slice(&pre_skip.to_le_bytes());
        bytes.extend_from_slice(&44_100_u32.to_le_bytes());
        bytes.extend_from_slice(&gain.to_le_bytes());
        bytes.push(0);
        bytes
    }

    fn write_opus(
        path: &Path,
        header: Vec<u8>,
        packets: impl IntoIterator<Item = (Vec<u8>, PacketWriteEndInfo, u64)>,
    ) {
        let mut writer = PacketWriter::new(std::fs::File::create(path).unwrap());
        writer
            .write_packet(header, SERIAL, PacketWriteEndInfo::EndPage, 0)
            .unwrap();
        writer
            .write_packet(
                &b"OpusTags\0\0\0\0\0\0\0\0"[..],
                SERIAL,
                PacketWriteEndInfo::EndPage,
                0,
            )
            .unwrap();
        for (packet, end, granule) in packets {
            writer.write_packet(packet, SERIAL, end, granule).unwrap();
        }
    }

    #[test]
    fn decodes_stereo_at_48_khz_with_pre_skip_gain_and_final_page_trim() {
        use PacketWriteEndInfo::{EndPage, EndStream, NormalPacket};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stereo.ogg");
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut reference = OpusDecoder::new(48_000, 2).unwrap();
        let mut decoded = Vec::new();
        let timeline = [(EndPage, 1_960), (NormalPacket, 2_920), (EndStream, 2_280)];
        let packets = timeline
            .into_iter()
            .enumerate()
            .map(|(index, (end, granule))| {
                let pcm: Vec<_> = (index * FRAMES..(index + 1) * FRAMES)
                    .flat_map(|frame| {
                        let time = frame as f32 / 48_000.0;
                        [
                            (TAU * 440.0 * time).sin() * 0.2,
                            (TAU * 880.0 * time).sin() * 0.1,
                        ]
                    })
                    .collect();
                let mut packet = vec![0; 4096];
                let length = encoder.encode(&pcm, FRAMES, &mut packet).unwrap();
                packet.truncate(length);
                let mut output = [0.0; FRAMES * 2];
                assert_eq!(
                    reference.decode(&packet, FRAMES, &mut output).unwrap(),
                    FRAMES
                );
                decoded.extend(output);
                (packet, end, granule)
            });
        write_opus(&path, header(2, 1_000, -256), packets);

        let audio = Audio::open(&path).unwrap();
        assert_eq!(audio.sample_rate(), 48_000);
        assert_eq!(audio.channels(), 2);
        assert_eq!(audio.frames(), 280);
        let expected = &decoded[2 * 1_000..2 * 1_280];
        assert!(expected.iter().any(|sample| sample.abs() > 0.01));
        for (sample, reference) in audio.samples().iter().zip(expected) {
            assert_eq!(*sample, reference * 10.0_f32.powf(-1.0 / 20.0));
        }
    }

    #[test]
    fn decodes_short_mono_opus_without_a_filename_extension() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mono");
        write_opus(
            &path,
            header(1, 312, 0),
            [(vec![0xf8, 0xff, 0xfe], PacketWriteEndInfo::EndStream, 500)],
        );
        let audio = Audio::open(&path).unwrap();
        assert_eq!(audio.channels(), 1);
        assert_eq!(audio.frames(), 188);
    }

    #[test]
    fn rejects_truncated_or_invalid_timing_and_unsupported_channel_mapping() {
        use PacketWriteEndInfo::{EndPage, EndStream};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("invalid.opus");
        for (end, granule) in [(EndPage, 960), (EndStream, 311)] {
            write_opus(
                &path,
                header(1, 312, 0),
                [(vec![0xf8, 0xff, 0xfe], end, granule)],
            );
            assert!(matches!(Audio::open(&path), Err(Error::InvalidAudio(_))));
        }

        let mut multi = header(2, 312, 0);
        multi[18] = 1;
        write_opus(&path, multi, []);
        assert!(matches!(Audio::open(&path), Err(Error::InvalidAudio(_))));
    }
}
