# /// script
# requires-python = ">=3.11"
# dependencies = ["mido==1.3.3"]
# ///
"""Import the Metal lab's four transcriptions and an optional matching Ravewave export."""
import argparse
import hashlib
import json
import math
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

import mido

MODELS = {
    "MuScriptor Large · GAB baseline": "muscriptor",
    "Dettato · full mix": "dettato",
    "Tsumugi · full mix": "tsumugi-mix",
    "Tsumugi · GAB stems": "tsumugi-stems",
}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def packet_timeline(path):
    # Include packet times, durations, codec configuration and payload hashes.
    return subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-c:a", "copy",
        "-f", "framehash", "-hash", "sha256", "-",
    ])


def write_model(path, tracks, sections, duration):
    midi = mido.MidiFile(ticks_per_beat=1920)
    conductor = midi.add_track("Cassette SCALE sections")
    # For lab inputs seconds are authoritative. This constant supplies a MIDI timebase.
    conductor.append(mido.MetaMessage("set_tempo", tempo=500000))
    last = 0
    for section in sorted(sections, key=lambda s: s["start"]):
        tick = round(section["start"] * 3840)
        conductor.append(mido.MetaMessage("marker", text=section["label"], time=tick - last))
        last = tick
    for source in tracks:
        name = source["label"].lower().replace(" · ", "_").replace(" ", "_")
        track = midi.add_track("voice" if name == "vocal_stem_melody" else name)
        channel = 9 if source["drum"] else 0
        events = []
        for start, end, pitch in source["events"]:
            if not (math.isfinite(end) and 0 <= start <= duration + 0.5 and end >= start
                    and isinstance(pitch, int) and 0 <= pitch <= 127):
                raise ValueError(f"Invalid event in {name}: {(start, end, pitch)}")
            onset = round(start * 3840)
            events.append((onset, True, pitch))
            events.append((max(onset + 1, round(end * 3840)), False, pitch))
        last = 0
        for tick, on, pitch in sorted(events):
            track.append(mido.Message("note_on" if on else "note_off", note=pitch,
                                      velocity=103 if on else 0, channel=channel, time=tick-last))
            last = tick
    midi.save(path)


def import_study(args):
    library = args.lab / "LabResources/Library"
    resources = args.lab / "PhoneEffectResources"
    slug = args.song
    if Path(slug).name != slug:
        raise ValueError("Select a song ID from PhoneEffectResources")
    read = lambda path: json.loads(path.read_bytes())
    study = read(resources / f"{slug}.json")
    lab_track = read(library / "tracks" / f"{slug}.json")
    audio = library / lab_track["audio"]
    sha = digest(audio)
    if study["provenance"]["audio"] != sha or lab_track["audio_sha256"] != sha:
        raise ValueError("Recording checksum differs from the Metal study")
    if abs(study["duration"] - lab_track["duration"]) > 0.5:
        raise ValueError("Study and texture durations differ")
    drum_file = resources / "CapybaraDrums" / f"{slug}.json"
    drums = read(drum_file) if drum_file.exists() else None
    if drums is not None and (drums["audio"] != sha or not drums["events"]):
        raise ValueError("Capybara drum score is empty or belongs to another recording")
    if {m["name"] for m in study["models"]} != MODELS.keys() or len(study["models"]) != len(MODELS):
        raise ValueError("Expected one score for each of the four Phone Effects models")
    worker = args.worker_export
    if worker:
        receipt = (worker / ".source-sha256").read_text().strip()
        original = args.worker_recording or audio
        if receipt != digest(original) or packet_timeline(original) != packet_timeline(audio):
            raise ValueError("Ravewave export belongs to a different audio stream or timeline")
        midis = list(worker.glob("*.mid"))
        if len(midis) != 1:
            raise ValueError("Expected one merged MIDI in the worker export")
        mido.MidiFile(midis[0])
    elif args.worker_recording:
        raise ValueError("--worker-recording requires --worker-export")
    name = re.sub(r'[/\\:\x00]', '_', f"{study['artist']} - {study['song']} (Compare)")
    target = args.library / name
    args.library.mkdir(parents=True, exist_ok=True)
    if target.exists():
        raise ValueError(f"Study already exists at {target}")
    with tempfile.TemporaryDirectory(prefix=".import-", dir=args.library) as scratch:
        root = Path(scratch) / name
        scores = root / f"{name}.scores"
        scores.mkdir(parents=True)
        contour = resources / "VocalPitch" / f"{slug}.json"
        if contour.is_file():
            report = read(contour)
            if report["source_sha256"] != sha or abs(report["duration"] - study["duration"]) >= 0.2:
                raise ValueError("Vocal contour belongs to a different recording")
            shutil.copyfile(contour, scores / "vocal-pitch.json")
        for model in study["models"]:
            key = MODELS[model["name"]]
            tracks = model["tracks"]
            if key.startswith("tsumugi-") and drums is not None:
                tracks = [t for t in tracks if not t["drum"]] + [
                    {"label": "drums", "drum": True, "events": drums["events"]}]
            write_model(scores / f"{key}.mid", tracks, study["sections"], study["duration"])
        if worker:
            shutil.copyfile(midis[0], scores / "ravewave.mid")
        default = "ravewave" if worker else "tsumugi-stems"
        shutil.copyfile(scores / f"{default}.mid", root / f"{name}.mid")
        (scores / "provenance.json").write_text(json.dumps({
            "study": slug, "models": study["provenance"], "companion": default,
            "tsumugi_drums": "Capybara ADToF" if drums else "model",
            "ravewave_source_sha256": receipt if worker else None,
        }, indent=2))
        texture = {"duration": lab_track["duration"], "waveform": lab_track["waveform"],
                   "neural": {"mert2_instrument_l14": lab_track["neural"]["mert2_instrument_l14"]}}
        (root / f"{name}.mu.json").write_text(json.dumps(texture, separators=(",", ":")))
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-i", audio, "-map", "0:a:0",
                        "-c:a", "flac", root / f"{name}.flac"], check=True)
        root.rename(target)
    print(target)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", help="Metal lab song ID, for example achromatic-yoi")
    parser.add_argument("--lab", type=Path, required=True, help="visual-lab-native checkout")
    parser.add_argument("--library", type=Path, default=Path("songs"))
    parser.add_argument("--worker-export", type=Path, help="Completed Capybara Oscili export directory")
    parser.add_argument("--worker-recording", type=Path, help="Original worker input if its container tags differ")
    try:
        import_study(parser.parse_args())
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as err:
        parser.exit(1, f"Import failed: {err}\n")
