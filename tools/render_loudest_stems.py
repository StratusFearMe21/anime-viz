#!/usr/bin/env python3
"""Render a processed song's loudest melodic stems, selected by its MIDI markers."""

from __future__ import annotations

import argparse
from bisect import bisect_right
from collections import defaultdict
from math import gcd
import os
from pathlib import Path
import sys
import tempfile

import mido
import numpy as np
import soundfile as sf


# Names emitted by src/midi.rs, independent of MIDI channel or track order.
TRACK_STEMS = {
    "Piano": "piano",
    "Electric Guitar (clean)": "guitar",
    "Vocal Harmony": "vocals",
    "Lead 1 (square)": "other",
    "Synth Bass 1": "bass",
}
AUDIO_EXTENSIONS = {".wav", ".flac", ".mp3", ".ogg", ".oga"}


def ticks_to_seconds(midi):
    """Use the complete original tempo map, or the fixed SMPTE clock."""
    division = midi.ticks_per_beat
    if division < 0:
        raw = division & 0xFFFF
        code, ticks_per_frame = (raw >> 8) - 256, raw & 0xFF
        if code not in (-24, -25, -29, -30) or ticks_per_frame == 0:
            raise ValueError("Invalid SMPTE time division")
        fps = 30000 / 1001 if code == -29 else -code
        return lambda tick: tick / (fps * ticks_per_frame)
    if division == 0:
        raise ValueError("MIDI has zero ticks per beat")

    changes = []
    for track in midi.tracks:
        tick = 0
        for message in track:
            tick += message.time
            if message.type == "set_tempo":
                if message.tempo <= 0:
                    raise ValueError("MIDI contains a nonpositive tempo")
                changes.append((tick, message.tempo))
    # Stable sorting matches track/event order for simultaneous tempo events.
    changes.sort(key=lambda change: change[0])
    ticks, times, tempos = [0], [0.0], [500_000]
    for tick, tempo in changes:
        times.append(times[-1] + mido.tick2second(tick - ticks[-1], division, tempos[-1]))
        ticks.append(tick)
        tempos.append(tempo)

    def convert(tick):
        index = bisect_right(ticks, tick) - 1
        return times[index] + mido.tick2second(tick - ticks[index], division, tempos[index])

    return convert


def loudest_schedule(midi):
    """Each simultaneous pair replaces the previous pair; there are no exits."""
    if midi.type == 2:
        raise ValueError("Type 2 MIDI has independent timelines; use the processed type 1 MIDI")
    convert = ticks_to_seconds(midi)
    markers = defaultdict(list)
    for track in midi.tracks:
        tick = 0
        for message in track:
            tick += message.time
            if message.type != "marker" or message.text != "loudest":
                continue
            stem = TRACK_STEMS.get(track.name)
            if stem is None:
                raise ValueError(
                    f"loudest marker on unsupported track {track.name!r}; "
                    "reprocess the song to generate named melodic stem tracks"
                )
            markers[tick].append(stem)
    if not markers:
        raise ValueError("No loudest markers found; reprocess the song first")
    if min(markers) != 0:
        raise ValueError("The first loudest pair must be at tick zero")
    schedule = []
    for tick, stems in sorted(markers.items()):
        if len(stems) != 2 or len(set(stems)) != 2:
            raise ValueError(f"Expected two distinct loudest stems at tick {tick}, got {stems}")
        schedule.append((convert(tick), frozenset(stems)))
    return schedule


def find_companion(song):
    for extension in (".mid", ".midi", ".MID", ".MIDI"):
        candidate = song.with_suffix(extension)
        if candidate.is_file():
            return candidate
    raise ValueError("No companion MIDI beside the song; pass the processed MIDI path explicitly")


def find_stems(song, directory):
    """Discover Process's cached audio, without interpreting glob characters in names."""
    if not directory.is_dir():
        raise ValueError(f"Stem directory does not exist: {directory}")
    basenames = {
        f"{song.stem}_({stem})_BS-Roformer-SW": stem
        for stem in (*TRACK_STEMS.values(), "drums")
    }
    found = defaultdict(list)
    for path in directory.iterdir():
        stem = basenames.get(path.stem)
        if stem and path.suffix.lower() in AUDIO_EXTENSIONS and path.is_file():
            found[stem].append(path.resolve())
    return found


def load_stem(path, sample_rate, channels):
    samples, source_rate = sf.read(path, dtype="float32", always_2d=True)
    if len(samples) == 0 or not np.isfinite(samples).all():
        raise ValueError(f"Stem is empty or contains nonfinite samples: {path}")
    if source_rate != sample_rate:
        from scipy.signal import resample_poly

        divisor = gcd(sample_rate, source_rate)
        samples = resample_poly(samples, sample_rate // divisor, source_rate // divisor, axis=0)
    if samples.shape[1] != channels:
        if samples.shape[1] == 1 and channels == 2:
            samples = np.repeat(samples, 2, axis=1)
        elif samples.shape[1] == 2 and channels == 1:
            samples = samples.mean(axis=1, keepdims=True)
        else:
            raise ValueError(f"Cannot convert {samples.shape[1]} stem channels to {channels}: {path}")
    return samples


def save_atomic(destination, samples, sample_rate):
    """Float WAV keeps source gains and summed peaks without integer clipping."""
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=destination.parent, suffix=".wav", delete=False) as f:
            temporary = Path(f.name)
            sf.write(f, samples, sample_rate, format="WAV", subtype="FLOAT")
            f.flush()
            os.fsync(f.fileno())
        os.replace(temporary, destination)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def render(song, midi_path, destination, stems_dir=None):
    song, midi_path, destination = (Path(path).resolve() for path in (song, midi_path, destination))
    if destination.suffix.lower() != ".wav":
        raise ValueError("Output must have a .wav extension (32-bit floating-point WAV)")
    if not destination.parent.is_dir():
        raise ValueError(f"Output directory does not exist: {destination.parent}")
    schedule = loudest_schedule(mido.MidiFile(midi_path))
    found = find_stems(song, Path(stems_dir).resolve() if stems_dir else midi_path.parent)
    inputs = [song, midi_path, *(path for paths in found.values() for path in paths)]
    for source in inputs:
        if destination == source or (destination.exists() and os.path.samefile(destination, source)):
            raise ValueError(f"Output must not overwrite an input: {source}")
    selected = set().union(*(pair for _, pair in schedule))
    paths = {}
    for stem in sorted(selected):
        candidates = found.get(stem, [])
        if len(candidates) != 1:
            raise ValueError(
                f"Expected one {song.stem}_({stem})_BS-Roformer-SW audio file "
                f"in {stems_dir or midi_path.parent}, found {len(candidates)}"
            )
        paths[stem] = candidates[0]

    info = sf.info(song)
    if info.frames <= 0:
        raise ValueError(f"Song is empty: {song}")
    # Round each boundary once for every stem. Keep the song's leading silence
    # and full duration even when notes or marker-bearing MIDI tracks end early.
    boundaries = [min(info.frames, round(seconds * info.samplerate)) for seconds, _ in schedule]
    mix = np.zeros((info.frames, info.channels), dtype=np.float32)
    for stem, path in paths.items():
        print(f"Mixing {stem}: {path.name}", file=sys.stderr)
        samples = load_stem(path, info.samplerate, info.channels)
        for index, (_, pair) in enumerate(schedule):
            if stem not in pair:
                continue
            start = boundaries[index]
            end = min(boundaries[index + 1] if index + 1 < len(boundaries) else info.frames, len(samples))
            if end > start:
                mix[start:end] += samples[start:end]
        # Short stems are implicitly padded with silence; process one at a time.
        del samples
    if not np.isfinite(mix).all():
        raise ValueError("Rendered mix contains nonfinite samples")
    save_atomic(destination, mix, info.samplerate)
    return len(schedule)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", type=Path, help="Original or processed audio, aligned with the stems at time zero")
    parser.add_argument("midi", type=Path, nargs="?", help="Processed MIDI (default: same-basename companion beside song)")
    parser.add_argument("-o", "--output", type=Path, help="Output WAV (default: SONG.loudest.wav beside the MIDI)")
    parser.add_argument("--stems-dir", type=Path, help="Directory of cached BS-Roformer-SW stems (default: MIDI directory)")
    args = parser.parse_args(argv)
    try:
        song = args.song.resolve()
        if not song.is_file():
            raise ValueError(f"Song does not exist: {song}")
        midi = args.midi.resolve() if args.midi else find_companion(song)
        destination = args.output.resolve() if args.output else midi.parent / f"{song.stem}.loudest.wav"
        count = render(song, midi, destination, args.stems_dir)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Wrote {destination} ({count} loudest pair selections)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
