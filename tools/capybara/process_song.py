"""Process one saved Capybara song and publish its Oscili audio/MIDI pair."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


APP = Path("/opt/oscili")
MUSIC = Path("/music")
CATALOG = Path("/prepared-catalog.json")
STATE = Path("/state")
EXPORT = Path("/export")
BEAT_CHECKPOINT = "beat_this-final0.ckpt"
BEAT_SHA256 = "8c328b45f59d8dd3dff219253ff6a8d6482be57d0133a29140e2febbf8eb8331"


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def source_file(selection):
    relative = Path(selection)
    if relative.is_absolute() or ".." in relative.parts:
        raise ValueError("Use a saved title, a song ID, or a path relative to Capybara's music folder.")
    root = MUSIC.resolve()
    candidates = [root / relative]
    if len(relative.parts) == 1:
        candidates.append(root / "saved" / (relative.name + ".m4a"))
    for candidate in candidates:
        source = candidate.resolve()
        if source.is_relative_to(root) and source.is_file():
            return source

    if CATALOG.is_file():
        entries = json.loads(CATALOG.read_text())["tracks"]
        matches = {}
        query = selection.strip().casefold()
        for entry in entries:
            slug, title = entry["id"], entry["title"]
            if title.casefold() != query or not re.fullmatch(r"[a-z0-9-]+", slug):
                continue
            audio = (root / "saved" / (slug + ".m4a")).resolve()
            if audio.is_relative_to(root) and audio.is_file():
                matches[audio] = f"{entry['artist']} ({slug})"
        if len(matches) == 1:
            return next(iter(matches))
        if matches:
            raise ValueError(f"Multiple saved songs match {selection!r}. Use an ID from: {', '.join(matches.values())}")
    raise ValueError(f"Song not found in Capybara's music folder: {selection}")


def prepare_environment():
    home = STATE / "home"
    torch_home = STATE / "torch"
    os.environ.update(
        HOME=str(home),
        HF_HOME=str(STATE / "huggingface"),
        OSCILI_ANALYSIS_PYTHON=str(STATE / "analysis-venv/bin/python"),
        OSCILI_UVX_CUDA_BACKEND="cu130",
        TORCH_HOME=str(torch_home),
        UV_CACHE_DIR=str(STATE / "uv-cache"),
        UV_PYTHON_INSTALL_DIR=str(STATE / "python"),
        XDG_CACHE_HOME=str(STATE / "cache"),
    )
    for directory in (home, STATE / "separator", STATE / "tsumugi-checkpoints"):
        directory.mkdir(parents=True, exist_ok=True)

    # Cassette and Oscili use this exact checkpoint. Keep the source volume read-only.
    cache = torch_home / "hub/checkpoints" / BEAT_CHECKPOINT
    shared = Path("/gab-models/hub/checkpoints") / BEAT_CHECKPOINT
    if not cache.exists() and shared.is_file() and sha256(shared) == BEAT_SHA256:
        cache.parent.mkdir(parents=True, exist_ok=True)
        temporary = cache.with_suffix(".pending")
        shutil.copyfile(shared, temporary)
        temporary.replace(cache)
        print("Reused Capybara’s Beat This! checkpoint.")

    for name in ("analysis-venv", "tsumugi-venv"):
        environment = STATE / name
        if not (environment / "bin/python").is_file():
            subprocess.run(["uv", "venv", "--python", "3.12", environment], check=True)

    requirements = APP / "tools/capybara/analysis-requirements.txt"
    environment = STATE / "analysis-venv"
    receipt = environment / ".requirements-sha256"
    digest = sha256(requirements)
    if not receipt.is_file() or receipt.read_text() != digest:
        subprocess.run(
            ["uv", "pip", "install", "--python", environment / "bin/python",
             "--index", "https://download.pytorch.org/whl/cu130", "-r", requirements],
            check=True,
        )
        receipt.write_text(digest)


def process(source):
    digest = sha256(source)
    name = re.sub(r'[^\w .()-]', "_", source.stem)[:100].strip(" .") or "song"
    destination = EXPORT / f"{name}-{digest[:12]}"
    receipt = destination / ".source-sha256"
    if destination.exists():
        if (
            receipt.is_file() and receipt.read_text() == digest
            and (destination / f"{name}.flac").is_file()
            and (destination / f"{name}.mid").is_file()
        ):
            return destination
        raise ValueError(f"Output folder already exists with different or incomplete contents: {destination.name}")

    prepare_environment()
    work = STATE / "jobs" / digest / name
    work.mkdir(parents=True, exist_ok=True)
    audio = work / f"{name}.flac"
    if not audio.is_file():
        temporary = work / "source.pending.flac"
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-y", "-i", source, "-map", "0:a:0",
             "-c:a", "flac", "-sample_fmt", "s32", temporary],
            check=True,
        )
        if sha256(source) != digest:
            raise ValueError("The input changed during decoding. Run the job again.")
        temporary.replace(audio)

    subprocess.run([APP / "oscili-bevy", "process", audio], cwd=work, check=True)
    processed = work / "songs" / name
    # Rename the directory on the export filesystem after both files are ready.
    with tempfile.TemporaryDirectory(prefix=".oscili-", dir=EXPORT) as staging:
        staged = Path(staging)
        for extension in ("flac", "mid"):
            file = f"{name}.{extension}"
            shutil.copyfile(processed / file, staged / file)
        (staged / receipt.name).write_text(digest)
        staged.rename(destination)
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", help="Saved title, song ID, or relative music path")
    args = parser.parse_args()
    try:
        destination = process(source_file(args.song))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Oscili: {error}\n")
    print(f"Ready: C:\\Gab\\runtime\\oscili\\library\\{destination.name}")
    print(f"OSCILI_EXPORT={destination.name}")


if __name__ == "__main__":
    main()
