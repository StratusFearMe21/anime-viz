"""Exercise marker timing and real audio rendering without model downloads."""

import contextlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import mido
import numpy as np
import soundfile as sf

import render_loudest_stems as tool


def make_midi(selections, tempos=((0, 500_000),), division=480):
    midi = mido.MidiFile(type=1, ticks_per_beat=division)
    conductor = mido.MidiTrack()
    previous = 0
    for tick, tempo in tempos:
        conductor.append(mido.MetaMessage("set_tempo", tempo=tempo, time=tick - previous))
        previous = tick
    midi.tracks.append(conductor)
    for name, stem in tool.TRACK_STEMS.items():
        track = mido.MidiTrack([mido.MetaMessage("track_name", name=name)])
        previous = 0
        for tick, pair in selections:
            if stem in pair:
                track.append(mido.MetaMessage("marker", text="loudest", time=tick - previous))
                previous = tick
        # Note lengths do not define audio selection or output duration.
        track.extend([mido.Message("note_on", note=60), mido.Message("note_off", note=60, time=1)])
        midi.tracks.append(track)
    midi.tracks.append(mido.MidiTrack([
        mido.MetaMessage("track_name", name="Oscili SongFormer segments"),
        mido.MetaMessage("marker", text="intro"),
        mido.MetaMessage("marker", text="chorus", time=240),
    ]))
    return midi


class ScheduleTests(unittest.TestCase):
    def test_tempo_changes_and_reordered_tracks(self):
        midi = make_midi(
            [(0, ("piano", "guitar")), (480, ("guitar", "bass")), (960, ("other", "bass"))],
            tempos=((0, 500_000), (480, 1_000_000)),
        )
        midi.tracks.reverse()
        self.assertEqual(tool.loudest_schedule(midi), [
            (0, {"piano", "guitar"}), (.5, {"guitar", "bass"}), (1.5, {"other", "bass"}),
        ])

    def test_default_tempo_and_fractional_beats(self):
        midi = make_midi([(0, ("piano", "guitar")), (120, ("other", "bass"))], tempos=())
        self.assertEqual([time for time, _ in tool.loudest_schedule(midi)], [0, .125])

    def test_smpte_clocks_ignore_tempo(self):
        for code, fps in [(-24, 24), (-25, 25), (-29, 30000 / 1001), (-30, 30)]:
            with self.subTest(code=code):
                midi = make_midi(
                    [(0, ("piano", "guitar")), (2400, ("other", "bass"))],
                    tempos=((0, 123_456),), division=code * 256 + 80,
                )
                self.assertAlmostEqual(tool.loudest_schedule(midi)[1][0], 2400 / (fps * 80))

    def test_invalid_markers_are_rejected(self):
        cases = [
            ([], "No loudest"),
            ([(480, ("piano", "guitar"))], "tick zero"),
            ([(0, ("piano",))], "two distinct"),
            ([(0, ("piano", "guitar", "bass"))], "two distinct"),
        ]
        for selections, error in cases:
            with self.subTest(selections=selections), self.assertRaisesRegex(ValueError, error):
                tool.loudest_schedule(make_midi(selections))
        midi = make_midi([(0, ("piano", "guitar"))])
        midi.tracks.append(mido.MidiTrack([mido.MetaMessage("track_name", name="Piano"),
                                          mido.MetaMessage("marker", text="loudest")]))
        with self.assertRaisesRegex(ValueError, "two distinct"):
            tool.loudest_schedule(midi)

    def test_unknown_tracks_drums_type_two_and_invalid_clocks_rejected(self):
        for name in ("Unknown", "Drums"):
            midi = make_midi([(0, ("piano", "guitar"))])
            midi.tracks[1][0] = mido.MetaMessage("track_name", name=name)
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "unsupported track"):
                tool.loudest_schedule(midi)
        midi = make_midi([(0, ("piano", "guitar"))])
        midi.type = 2
        with self.assertRaisesRegex(ValueError, "Type 2"):
            tool.loudest_schedule(midi)
        midi.type = 1
        for division in (0, -26 * 256 + 80, -25 * 256):
            midi.ticks_per_beat = division
            with self.subTest(division=division), self.assertRaises(ValueError):
                tool.loudest_schedule(midi)
        midi.ticks_per_beat = 480
        midi.tracks[0][0] = mido.MetaMessage("set_tempo", tempo=0)
        with self.assertRaisesRegex(ValueError, "nonpositive tempo"):
            tool.loudest_schedule(midi)


class RenderTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # Literal brackets must work in stem discovery.
        self.song = self.root / "song [test].wav"
        self.midi = self.song.with_suffix(".mid")
        self.output = self.root / "render.wav"
        self.rate, self.frames = 8000, 16000
        sf.write(self.song, np.full((self.frames, 2), .99), self.rate, subtype="FLOAT")
        self.stems = {}
        for stem, value in [("piano", .1), ("guitar", .2), ("other", .3),
                            ("bass", .4), ("vocals", .5), ("drums", .9)]:
            self.stems[stem] = np.full((self.frames, 2), value, dtype=np.float32)
            self.write_stem(stem)
        make_midi(
            [(0, ("piano", "guitar")), (480, ("guitar", "bass")), (960, ("other", "bass"))],
            tempos=((0, 500_000), (480, 1_000_000)),
        ).save(self.midi)

    def stem_path(self, stem):
        return self.root / f"{self.song.stem}_({stem})_BS-Roformer-SW.wav"

    def write_stem(self, stem, rate=None):
        sf.write(self.stem_path(stem), self.stems[stem], rate or self.rate, subtype="FLOAT")

    def render(self, **kwargs):
        with contextlib.redirect_stderr(io.StringIO()):
            return tool.render(self.song, self.midi, self.output, **kwargs)

    def assert_audio(self, expected):
        audio, rate = sf.read(self.output, always_2d=True, dtype="float32")
        self.assertEqual(rate, self.rate)
        self.assertEqual(sf.info(self.output).subtype, "FLOAT")
        np.testing.assert_allclose(audio, expected, atol=1e-7)

    def test_full_mix_tracks_original_samples_and_replaces_pair(self):
        self.stems["guitar"] = np.column_stack([
            np.arange(self.frames) / self.frames, -np.arange(self.frames) / self.frames,
        ]).astype(np.float32)
        self.write_stem("guitar")
        self.assertEqual(self.render(), 3)
        expected = np.zeros((self.frames, 2), dtype=np.float32)
        for start, end, pair in [(0, 4000, ("piano", "guitar")),
                                 (4000, 12000, ("guitar", "bass")),
                                 (12000, self.frames, ("other", "bass"))]:
            expected[start:end] = sum(self.stems[stem][start:end] for stem in pair)
        self.assert_audio(expected)

    def test_short_stems_are_padded_long_stems_trimmed_and_gains_preserved(self):
        self.stems["piano"] = np.full((self.frames + 800, 2), .8, dtype=np.float32)
        self.stems["guitar"][:] = .9
        self.stems["bass"] = self.stems["bass"][:10000]
        for stem in ("piano", "guitar", "bass"):
            self.write_stem(stem)
        self.render()
        expected = np.empty((self.frames, 2), dtype=np.float32)
        expected[:4000] = np.float32(.8) + np.float32(.9)
        expected[4000:10000] = np.float32(.9) + np.float32(.4)
        expected[10000:12000] = .9
        expected[12000:] = .3
        self.assert_audio(expected)

    def test_sample_rate_and_mono_conversion(self):
        self.stems["piano"] = np.full((self.frames // 2, 1), .1, dtype=np.float32)
        self.write_stem("piano", rate=self.rate // 2)
        self.render()
        audio, rate = sf.read(self.output, always_2d=True)
        self.assertEqual((audio.shape, rate), ((self.frames, 2), self.rate))
        # Away from the resampling filter's boundary, DC and stereo layout survive.
        np.testing.assert_allclose(audio[100:3900], .3, atol=1e-4)
        np.testing.assert_allclose(audio[:, 0], audio[:, 1], atol=1e-7)

    def test_stereo_to_mono_preserves_song_layout(self):
        sf.write(self.song, np.zeros(self.frames), self.rate, subtype="FLOAT")
        self.stems["piano"][:, 0] = -.1
        self.write_stem("piano")
        self.render()
        expected = np.empty((self.frames, 1), dtype=np.float32)
        expected[:4000] = .2
        expected[4000:12000] = np.float32(.2) + np.float32(.4)
        expected[12000:] = np.float32(.3) + np.float32(.4)
        self.assert_audio(expected)

    def test_missing_unused_stems_and_markers_after_song_end(self):
        self.stem_path("vocals").unlink()
        self.stem_path("drums").unlink()
        # The selection at three seconds is outside this two-second song.
        make_midi([(0, ("piano", "guitar")), (2880, ("other", "bass"))]).save(self.midi)
        self.render()
        self.assert_audio(self.stems["piano"] + self.stems["guitar"])

    def test_cli_finds_uppercase_companion_and_default_output(self):
        self.midi.rename(self.midi.with_suffix(".MIDI"))
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(tool.main([str(self.song)]), 0)
        self.assertTrue((self.root / f"{self.song.stem}.loudest.wav").is_file())

    def test_cli_with_explicit_midi_output_and_stems_directory(self):
        directory = self.root / "stems"
        directory.mkdir()
        for stem in self.stems:
            self.stem_path(stem).rename(directory / self.stem_path(stem).name)
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        midi = self.midi.rename(elsewhere / "processed.mid")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(tool.main([str(self.song), str(midi), "-o", str(self.output),
                                        "--stems-dir", str(directory)]), 0)
        self.assertTrue(self.output.is_file())

    def test_missing_or_ambiguous_stem_preserves_existing_output(self):
        self.output.write_bytes(b"previous render")
        self.stem_path("guitar").unlink()
        with self.assertRaisesRegex(ValueError, "found 0"):
            self.render()
        self.assertEqual(self.output.read_bytes(), b"previous render")
        self.write_stem("guitar")
        sf.write(self.stem_path("guitar").with_suffix(".flac"), self.stems["guitar"], self.rate)
        with self.assertRaisesRegex(ValueError, "found 2"):
            self.render()
        self.assertEqual(self.output.read_bytes(), b"previous render")

    def test_rejects_overwriting_song_midi_or_any_stem_including_hardlinks(self):
        for source in [self.song, self.midi, self.stem_path("guitar"), self.stem_path("drums")]:
            before = source.read_bytes()
            alias = self.root / "alias.wav"
            alias.hardlink_to(source)
            try:
                with self.subTest(source=source), self.assertRaisesRegex(ValueError, "overwrite an input"):
                    tool.render(self.song, self.midi, alias)
                self.assertEqual(source.read_bytes(), before)
            finally:
                alias.unlink()

    def test_decode_failure_and_failed_write_leave_output_and_no_temporary_file(self):
        self.output.write_bytes(b"previous render")
        self.stem_path("other").write_bytes(b"invalid audio")
        with self.assertRaises(sf.LibsndfileError):
            self.render()
        self.assertEqual(self.output.read_bytes(), b"previous render")
        self.write_stem("other")
        before = set(self.root.iterdir())
        with patch.object(tool.sf, "write", side_effect=OSError("disk full")):
            with self.assertRaisesRegex(OSError, "disk full"):
                self.render()
        self.assertEqual(set(self.root.iterdir()), before)
        self.assertEqual(self.output.read_bytes(), b"previous render")

    def test_nonfinite_audio_is_rejected(self):
        self.stems["guitar"][100] = np.nan
        self.write_stem("guitar")
        with self.assertRaisesRegex(ValueError, "nonfinite"):
            self.render()
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
