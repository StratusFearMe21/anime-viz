#!/usr/bin/env python3
"""Run SongFormer locally; add MIDI Marker events or print audio sections as JSON."""

from __future__ import annotations

import argparse
from bisect import bisect_right
from contextlib import redirect_stdout
import json
import math
import os
from pathlib import Path
import stat
import sys
import tempfile

from inference_device import required_bytes, torch_device

MODEL_ID = "ASLP-lab/SongFormer"
TRACK_NAME = "Oscili SongFormer segments"


def select_device(requested, torch):
    """Apply SongFormer's strict >8 GiB CUDA rule before loading weights."""
    xpu = getattr(torch, "xpu", None)
    if requested == "auto":
        for backend in ("cuda", "xpu", "mps"):
            selected = torch_device(torch, "sections", backend)
            if selected is not None:
                return selected
        return "cpu"
    device = torch.device(requested)
    if device.type == "cuda":
        index = device.index if device.index is not None else 0
        if not torch.cuda.is_available() or index >= torch.cuda.device_count():
            raise ValueError(f"CUDA device {index} is unavailable")
        free, _ = torch.cuda.mem_get_info(index)
        if free < required_bytes("sections"):
            raise ValueError("SongFormer requires strictly more than 8 GiB of free CUDA VRAM (and its configured budget)")
        return f"cuda:{index}"
    if device.type == "xpu":
        if xpu is None or not xpu.is_available():
            raise ValueError(
                "XPU is unavailable. Install the Intel GPU driver and run "
                "`uv sync --project tools --extra xpu --locked`, then retry with "
                "`uv run --project tools --extra xpu python "
                "tools/mark_song_segments.py SONG MIDI --device xpu`."
            )
        index = device.index if device.index is not None else 0
        if index >= xpu.device_count():
            raise ValueError(f"XPU device index {index} is unavailable ({xpu.device_count()} devices)")
        return f"xpu:{index}"
    return str(device)


def predict_segments(song: Path, device: str, revision: str):
    # Keep heavyweight imports lazy so --help and MIDI tests need no ML stack.
    import torch
    from huggingface_hub import snapshot_download
    from transformers import AutoModel

    device = select_device(device, torch)
    print(f"Loading {MODEL_ID} ({revision}) on {device}...", file=sys.stderr)
    local_dir = snapshot_download(
        repo_id=MODEL_ID,
        revision=revision,
        ignore_patterns=["SongFormer.pt", "SongFormer.safetensors"],
    )
    # Upstream code uses absolute imports for its bundled helper modules.
    sys.path.insert(0, local_dir)
    os.environ["SONGFORMER_LOCAL_DIR"] = local_dir
    # Requires Transformers 4 (pinned in pyproject.toml): version 5 ignores this
    # flag and initializes MuQ's audio filters on meta, causing a device mismatch.
    model = AutoModel.from_pretrained(
        local_dir, trust_remote_code=True, low_cpu_mem_usage=False
    ).to(device).eval()
    print(f"Analyzing {song}...", file=sys.stderr)
    with torch.inference_mode():
        return model(str(song))


def validate_segments(result):
    """Fail before changing a MIDI if inference produced malformed boundaries."""
    if not isinstance(result, list) or not result:
        raise ValueError("SongFormer returned no segments")
    segments = []
    previous_end = 0.0
    for segment in result:
        if not isinstance(segment, dict):
            raise ValueError("SongFormer returned a non-object segment")
        start, end = float(segment["start"]), float(segment["end"])
        label = segment["label"]
        if (
            not math.isfinite(start)
            or not math.isfinite(end)
            or start < previous_end
            or end <= start
            or not isinstance(label, str)
            or not label.strip()
        ):
            raise ValueError(f"Invalid SongFormer segment: {segment!r}")
        # SMF text defaults to Latin-1; SongFormer's labels are ASCII.
        label.encode("latin1")
        segments.append((start, label))
        previous_end = end
    return segments


def seconds_to_tick(midi):
    """Build the inverse of the MIDI's original clock (never estimate BPM)."""
    import mido

    division = midi.ticks_per_beat
    if division < 0:
        raw = division & 0xFFFF
        frame_code = (raw >> 8) - 256
        ticks_per_frame = raw & 0xFF
        if frame_code not in (-24, -25, -29, -30) or ticks_per_frame == 0:
            raise ValueError("Invalid SMPTE time division")
        fps = 30000 / 1001 if frame_code == -29 else -frame_code
        return lambda seconds: round(seconds * fps * ticks_per_frame)
    if division == 0:
        raise ValueError("MIDI has zero ticks per beat")

    # Match stable track/event order when multiple tempo changes share a tick.
    changes = []
    for track in midi.tracks:
        tick = 0
        for message in track:
            tick += message.time
            if message.type == "set_tempo":
                if message.tempo <= 0:
                    raise ValueError("MIDI contains a nonpositive tempo")
                changes.append((tick, message.tempo))
    changes.sort(key=lambda change: change[0])
    times, ticks, tempos = [0.0], [0], [500_000]
    for tick, tempo in changes:
        seconds = times[-1] + mido.tick2second(
            tick - ticks[-1], division, tempos[-1]
        )
        times.append(seconds)
        ticks.append(tick)
        tempos.append(tempo)

    def convert(seconds):
        index = bisect_right(times, seconds) - 1
        return ticks[index] + round(
            mido.second2tick(seconds - times[index], division, tempos[index])
        )

    return convert


def add_markers(midi, segments):
    import mido

    if midi.type == 2:
        raise ValueError("Type 2 MIDI has independent sequences; export type 0 or 1 first")
    convert = seconds_to_tick(midi)
    # Only replace tracks with our name AND exclusively our metadata. Preserve
    # existing user markers, and even a same-named track containing musical data.
    midi.tracks = [
        track for track in midi.tracks
        if not (
            track.name == TRACK_NAME
            and all(msg.type in {"track_name", "marker", "end_of_track"} for msg in track)
        )
    ]
    marker_track = mido.MidiTrack([mido.MetaMessage("track_name", name=TRACK_NAME)])
    last_tick = 0
    for seconds, label in segments:
        tick = convert(seconds)
        marker_track.append(mido.MetaMessage("marker", text=label, time=tick - last_tick))
        last_tick = tick
    marker_track.append(mido.MetaMessage("end_of_track"))
    midi.tracks.append(marker_track)
    # A dedicated parallel metadata track requires type 1.
    midi.type = 1


def save_atomic(midi, destination: Path):
    """Serialize completely beside the target before replacing it."""
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=destination.parent, suffix=".mid", delete=False) as f:
            temporary = Path(f.name)
            midi.save(file=f)
            f.flush()
            os.fsync(f.fileno())
        if destination.exists():
            temporary.chmod(stat.S_IMODE(destination.stat().st_mode))
        os.replace(temporary, destination)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", type=Path, help="Audio file aligned with the MIDI at time zero")
    parser.add_argument("midi", type=Path, nargs="?", help="Existing MIDI; required unless --json is used")
    parser.add_argument("--json", action="store_true", help="Print segment start/end/label JSON to stdout without reading or writing MIDI")
    parser.add_argument("-o", "--output", type=Path, help="Write a separate MIDI instead")
    parser.add_argument("--device", default="auto", help="Torch device: auto, cpu, cuda[:N], xpu[:N], mps (auto: CUDA with >8 GiB free, then XPU, MPS, CPU)")
    parser.add_argument("--revision", default="main", help="Hugging Face model revision or commit")
    args = parser.parse_args(argv)
    if args.json and (args.midi is not None or args.output is not None):
        parser.error("--json takes only a song; do not pass MIDI or --output")
    if not args.json and args.midi is None:
        parser.error("MIDI is required unless --json is used")
    try:
        song = args.song.resolve()
        if not song.is_file():
            raise ValueError(f"Audio file does not exist: {song}")
        if args.json:
            # Model helpers may print to stdout. Reserve it for machine-readable JSON.
            with redirect_stdout(sys.stderr):
                result = predict_segments(song, args.device, args.revision)
            validate_segments(result)
            json.dump(
                [{"start": float(s["start"]), "end": float(s["end"]), "label": s["label"]}
                 for s in result],
                sys.stdout, allow_nan=False,
            )
            print()
            return 0

        import mido

        source = args.midi.resolve()
        destination = args.output.resolve() if args.output else source
        if destination == song or (destination.exists() and os.path.samefile(destination, song)):
            raise ValueError("MIDI output must not overwrite the audio file")
        midi = mido.MidiFile(source)
        if midi.type == 2:
            raise ValueError("Type 2 MIDI has independent sequences; export type 0 or 1 first")
        seconds_to_tick(midi)  # Validate the clock before loading the model.
        if not destination.parent.is_dir():
            raise ValueError(f"Output directory does not exist: {destination.parent}")
        segments = validate_segments(predict_segments(song, args.device, args.revision))
        add_markers(midi, segments)
        save_atomic(midi, destination)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Wrote {len(segments)} segment markers to {destination}")
    for seconds, label in segments:
        print(f"  {seconds:9.3f}s  {label}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
