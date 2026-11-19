//! Progressive-download MP4 layout, preserving encoded samples and timing edits.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use mp4::{FtypBox, MoovBox, Mp4Box, Mp4Reader, WriteBox};

// Always use an extended mdat header and 64-bit chunk offsets. Their sizes stay
// fixed while planning the layout, even when moving moov pushes offsets past 4 GiB.
const MDAT_HEADER_SIZE: u64 = 16;

struct Chunk {
    track: usize,
    index: usize,
    offset: u64,
    size: u64,
    time: u64,
    timescale: u32,
}

/// Remux only our completed, nonfragmented export into a separate owned artifact.
/// Copy compressed chunks with bounded memory; never decode or re-encode media.
pub(super) fn make_progressive(source: &Path, destination: &Path) -> Result<(), String> {
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut input = BufReader::new(File::open(source)?);
        let size = input.get_ref().metadata()?.len();
        let reader = Mp4Reader::read_header(&mut input, size)?;
        let chunks = interleaved_chunks(&reader.moov, size)?;
        let mut moov = reader.moov;
        let mdat_size = plan_layout(&reader.ftyp, &mut moov, &chunks)?;
        let mut output = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)?,
        );
        reader.ftyp.write_box(&mut output)?;
        moov.write_box(&mut output)?;
        output.write_all(&1u32.to_be_bytes())?;
        output.write_all(b"mdat")?;
        output.write_all(&mdat_size.to_be_bytes())?;
        for chunk in chunks {
            input.seek(SeekFrom::Start(chunk.offset))?;
            let copied = io::copy(&mut input.by_ref().take(chunk.size), &mut output)?;
            if copied != chunk.size {
                return Err(invalid("Truncated MP4 chunk").into());
            }
        }
        output.flush()?;
        output.get_ref().sync_all()?;
        Ok(())
    })();
    result.map_err(|error| format!("Prepare MP4 for browser playback: {error}"))
}

fn interleaved_chunks(moov: &MoovBox, file_size: u64) -> io::Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    for (track, trak) in moov.traks.iter().enumerate() {
        let timescale = trak.mdia.mdhd.timescale;
        if timescale == 0 {
            return Err(invalid("Zero MP4 track timescale"));
        }
        let stbl = &trak.mdia.minf.stbl;
        let offsets: Vec<u64> = if let Some(stco) = &stbl.stco {
            stco.entries.iter().copied().map(u64::from).collect()
        } else {
            stbl.co64
                .as_ref()
                .ok_or_else(|| invalid("Missing MP4 chunk offsets"))?
                .entries
                .clone()
        };
        let mut durations =
            stbl.stts.entries.iter().flat_map(|entry| {
                std::iter::repeat_n(entry.sample_delta, entry.sample_count as usize)
            });
        let mut sample = 0u32;
        let mut time = 0;
        for (index, offset) in offsets.into_iter().enumerate() {
            let mapping = stbl
                .stsc
                .entries
                .partition_point(|entry| u64::from(entry.first_chunk) <= index as u64 + 1);
            let entry = mapping
                .checked_sub(1)
                .and_then(|mapping| stbl.stsc.entries.get(mapping))
                .ok_or_else(|| invalid("Missing MP4 sample-to-chunk entry"))?;
            let end = sample
                .checked_add(entry.samples_per_chunk)
                .filter(|&end| end <= stbl.stsz.sample_count)
                .ok_or_else(|| invalid("Invalid MP4 chunk sample count"))?;
            let start = time;
            let mut size = 0;
            for index in sample..end {
                let sample_size = if stbl.stsz.sample_size != 0 {
                    stbl.stsz.sample_size
                } else {
                    *stbl
                        .stsz
                        .sample_sizes
                        .get(index as usize)
                        .ok_or_else(|| invalid("Missing MP4 sample size"))?
                };
                size = add(size, u64::from(sample_size))?;
                time = add(
                    time,
                    u64::from(
                        durations
                            .next()
                            .ok_or_else(|| invalid("Missing MP4 sample duration"))?,
                    ),
                )?;
            }
            if add(offset, size)? > file_size {
                return Err(invalid("MP4 chunk extends past the file"));
            }
            chunks.push(Chunk {
                track,
                index,
                offset,
                size,
                time: start,
                timescale,
            });
            sample = end;
        }
        if sample != stbl.stsz.sample_count || durations.next().is_some() {
            return Err(invalid("Inconsistent MP4 sample tables"));
        }
    }
    // Compare rational decode times exactly across the video and audio clocks.
    // Preserve each track's order, including when several chunks share a time.
    chunks.sort_unstable_by(|a, b| {
        (u128::from(a.time) * u128::from(b.timescale))
            .cmp(&(u128::from(b.time) * u128::from(a.timescale)))
            .then_with(|| (a.track, a.index).cmp(&(b.track, b.index)))
    });
    Ok(chunks)
}

fn plan_layout(ftyp: &FtypBox, moov: &mut MoovBox, chunks: &[Chunk]) -> io::Result<u64> {
    for trak in &mut moov.traks {
        let stbl = &mut trak.mdia.minf.stbl;
        if let Some(stco) = stbl.stco.take() {
            stbl.co64.get_or_insert_with(Default::default).entries =
                stco.entries.into_iter().map(u64::from).collect();
        }
    }
    let header_size = add(ftyp.box_size(), moov.box_size())?;
    let mut offset = add(header_size, MDAT_HEADER_SIZE)?;
    for chunk in chunks {
        moov.traks[chunk.track]
            .mdia
            .minf
            .stbl
            .co64
            .as_mut()
            .ok_or_else(|| invalid("Missing MP4 chunk offsets"))?
            .entries[chunk.index] = offset;
        offset = add(offset, chunk.size)?;
    }
    Ok(offset - header_size)
}

fn add(left: u64, right: u64) -> io::Result<u64> {
    left.checked_add(right)
        .ok_or_else(|| invalid("MP4 size or timestamp overflow"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp4::{AacConfig, AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
    use std::{fs, io::Cursor};

    fn fixture() -> Vec<u8> {
        let mut writer = Mp4Writer::write_start(
            Cursor::new(Vec::new()),
            &Mp4Config {
                major_brand: "isom".parse().unwrap(),
                minor_version: 512,
                compatible_brands: vec!["isom".parse().unwrap(), "avc1".parse().unwrap()],
                timescale: 48000,
            },
        )
        .unwrap();
        let mut video = TrackConfig::from(AvcConfig {
            width: 16,
            height: 16,
            seq_param_set: vec![0x67, 0x64, 0, 0x1f],
            pic_param_set: vec![0x68, 23],
        });
        video.timescale = 24;
        writer.add_track(&video).unwrap();
        for frame in 0..77 {
            writer
                .write_sample(
                    1,
                    &Mp4Sample {
                        start_time: frame,
                        duration: 1,
                        rendering_offset: if frame % 3 == 0 { 2 } else { 0 },
                        is_sync: frame % 24 == 0,
                        bytes: vec![frame as u8; 1 + (frame % 7) as usize].into(),
                    },
                )
                .unwrap();
        }
        let mut audio = TrackConfig::from(AacConfig {
            freq_index: mp4::SampleFreqIndex::Freq48000,
            ..Default::default()
        });
        audio.timescale = 48000;
        writer.add_track(&audio).unwrap();
        for frame in 0..154 {
            writer
                .write_sample(
                    2,
                    &Mp4Sample {
                        start_time: frame * 1024,
                        duration: if frame == 153 { 317 } else { 1024 },
                        rendering_offset: 0,
                        is_sync: true,
                        bytes: vec![frame as u8; 3].into(),
                    },
                )
                .unwrap();
        }
        writer.write_end().unwrap();
        writer.into_writer().into_inner()
    }

    #[test]
    fn progressive_mp4_interleaves_tracks_and_preserves_samples_and_timing_edits() {
        let temporary = super::super::TemporaryExport::new(&std::env::temp_dir()).unwrap();
        let source = temporary.0.join("source.mp4");
        let output = temporary.0.join("progressive.mp4");
        fs::write(&source, fixture()).unwrap();
        super::super::audio::trim_encoder_delay(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&source)
                .unwrap(),
            153 * 1024 + 317 - 2048,
            2048,
        )
        .unwrap();
        let original = fs::read(&source).unwrap();
        make_progressive(&source, &output).unwrap();
        assert_eq!(fs::read(&source).unwrap(), original);
        let data = fs::read(&output).unwrap();
        let mut before =
            Mp4Reader::read_header(Cursor::new(&original), original.len() as u64).unwrap();
        let mut after = Mp4Reader::read_header(Cursor::new(&data), data.len() as u64).unwrap();
        assert_eq!(before.ftyp, after.ftyp);
        // Metadata is readable before any media bytes arrive.
        let moov_start = after.ftyp.box_size() as usize;
        assert_eq!(&data[moov_start + 4..moov_start + 8], b"moov");
        let mdat_start = moov_start + after.moov.box_size() as usize;
        assert_eq!(&data[mdat_start + 4..mdat_start + 8], b"mdat");
        assert_eq!(
            u32::from_be_bytes(data[mdat_start..mdat_start + 4].try_into().unwrap()),
            1
        );
        assert_eq!(
            u64::from_be_bytes(data[mdat_start + 8..mdat_start + 16].try_into().unwrap()),
            (data.len() - mdat_start) as u64
        );
        let video = after.moov.traks[0]
            .mdia
            .minf
            .stbl
            .co64
            .as_ref()
            .unwrap()
            .entries
            .clone();
        let audio = after.moov.traks[1]
            .mdia
            .minf
            .stbl
            .co64
            .as_ref()
            .unwrap()
            .entries
            .clone();
        assert_eq!(video.len(), 4);
        assert_eq!(audio.len(), 4);
        assert_eq!(video[0], mdat_start as u64 + MDAT_HEADER_SIZE);
        for index in 0..4 {
            assert!(video[index] < audio[index]);
            if index < 3 {
                assert!(audio[index] < video[index + 1]);
            }
        }
        // A sequential download containing just the first two chunks already
        // supplies opening video and audio, with the complete playback index.
        let prefix = &data[..video[1] as usize];
        for track in 1..=2 {
            let opening = after.read_sample(track, 1).unwrap().unwrap();
            let offset = if track == 1 { video[0] } else { audio[0] } as usize;
            assert_eq!(
                &prefix[offset..offset + opening.bytes.len()],
                opening.bytes.as_ref()
            );
            assert_eq!(
                before.sample_count(track).unwrap(),
                after.sample_count(track).unwrap()
            );
            for index in 1..=before.sample_count(track).unwrap() {
                let a = before.read_sample(track, index).unwrap().unwrap();
                let b = after.read_sample(track, index).unwrap().unwrap();
                assert_eq!(a, b, "track {track}, sample {index}");
            }
        }
        let mut expected = before.moov;
        let mut actual = after.moov;
        for moov in [&mut expected, &mut actual] {
            for track in &mut moov.traks {
                track.mdia.minf.stbl.stco = None;
                track.mdia.minf.stbl.co64 = None;
            }
        }
        assert_eq!(actual, expected, "only chunk offsets may change");
        let repeated = temporary.0.join("repeated.mp4");
        make_progressive(&output, &repeated).unwrap();
        assert_eq!(fs::read(repeated).unwrap(), data);
        let existing = fs::read(&output).unwrap();
        assert!(make_progressive(&source, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), existing);
    }

    #[test]
    fn layout_handles_64_bit_offsets_and_rejects_truncated_media() {
        let data = fixture();
        let reader = Mp4Reader::read_header(Cursor::new(&data), data.len() as u64).unwrap();
        let mut moov = reader.moov;
        let mut chunks = interleaved_chunks(&moov, data.len() as u64).unwrap();
        chunks[0].size = u64::from(u32::MAX) + 1;
        let mdat_size = plan_layout(&reader.ftyp, &mut moov, &chunks).unwrap();
        assert!(mdat_size > u64::from(u32::MAX));
        let offsets = &moov.traks[1].mdia.minf.stbl.co64.as_ref().unwrap().entries;
        assert!(offsets[0] > u64::from(u32::MAX));
        // The same planner accepts existing co64 tables on subsequent passes.
        plan_layout(&reader.ftyp, &mut moov, &chunks).unwrap();
        assert!(interleaved_chunks(&moov, data.len() as u64).is_err());
    }
}
