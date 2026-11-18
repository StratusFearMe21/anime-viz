"""Offline stroke-layout and beat-target checks; no models or downloads required."""

from pathlib import Path
import tempfile
import unittest

import numpy as np

import extract_dance as tool


class StrokeLayoutTests(unittest.TestCase):
    def frame(self, outline, details=()):
        return {"outline_from": outline, "outline_to": outline,
                "details": list(details), "details_forward": list(details),
                "details_backward": list(details)}

    def test_closed_outline_wraps_and_open_strokes_have_independent_butt_caps(self):
        outline = [[0, 0], [1, 0], [1, 1], [0, 0]]
        detail = [[.2, .2], [.7, .8]]
        frame = self.frame(outline, [detail])
        layout = tool.bake_stroke_layout([frame], 0)
        self.assertEqual(layout["neighbors"],
                         [[2, 1], [0, 2], [1, 0], [3, 4], [3, 4], [5, 6], [5, 6]])
        self.assertEqual(layout["vertices"],
                         [[point, side] for point in range(7) for side in (-1, 1)])
        self.assertEqual(layout["indices"][:18],
                         [0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4, 4, 5, 0, 5, 1, 0])
        self.assertEqual(layout["indices"][18:], [6, 7, 8, 7, 9, 8, 10, 11, 12, 11, 13, 12])

    def test_loop_transition_includes_the_next_poses_incoming_details(self):
        first = self.frame([[0, 0], [1, 0], [0, 0]], [[[0, 0], [1, 1]]])
        last = self.frame([[0, 0], [0, 1], [0, 0]])
        paths = list(tool.transition_paths([first, last], 1))
        self.assertEqual(paths[-1], (first["details_backward"][0], first["details"][0]))
        layout = tool.bake_stroke_layout([first, last], 1)
        self.assertEqual(len(layout["neighbors"]), 4)

    def test_endpoint_collapses_keep_the_correspondence_and_fixed_connectivity(self):
        frame = self.frame([[0, 0], [0, 0], [1, 0], [0, 0]])
        frame["outline_to"] = [[0, 0], [0, 1], [1, 0], [0, 0]]
        layout = tool.bake_stroke_layout([frame], 0)
        self.assertEqual(len(layout["neighbors"]), 3)
        self.assertEqual(len(layout["indices"]), 18)
        frame["outline_to"].pop()
        with self.assertRaisesRegex(ValueError, "correspondence"):
            tool.bake_stroke_layout([frame], 0)


class BeatTargetTests(unittest.TestCase):
    def write_svg(self, directory, index=1, x="36", width="96", circle=True):
        dot = f'<circle id="beat-target" cx="{x}" cy="64" r="8"/>' if circle else ""
        path = directory / f"frame_{index:03}.svg"
        path.write_text(f'<svg xmlns="http://www.w3.org/2000/svg" '
                        f'width="{width}" height="96">{dot}</svg>')

    def test_reviewed_points_keep_frame_order_and_source_coordinates(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            self.write_svg(directory, 2, "48")
            self.write_svg(directory, 1, "36")
            np.testing.assert_array_equal(tool.read_beat_targets(
                directory, 2, np.array([96, 96])), [[36, 64], [48, 64]])

    def test_incomplete_malformed_and_mismatched_annotations_are_rejected(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            self.write_svg(directory)
            with self.assertRaisesRegex(ValueError, "sequential"):
                tool.read_beat_targets(directory, 2, np.array([96, 96]))
            for kwargs in ({"width": "120"}, {"circle": False},
                           {"x": "nan"}, {"x": "-1"}, {"x": "96"}):
                with self.subTest(kwargs=kwargs):
                    self.write_svg(directory, **kwargs)
                    with self.assertRaises(ValueError):
                        tool.read_beat_targets(directory, 1, np.array([96, 96]))

    def test_motion_estimate_follows_the_active_lower_limb_and_ignores_the_head(self):
        outline = np.array([[8, 4], [88, 4], [88, 88], [8, 88], [8, 4]], np.float32)
        flow = np.zeros((96, 96, 2), np.float32)
        flow[4:16, 20:76, 0] = 10  # Faster hair/head motion must not win.
        flow[60:80, 52:80, 0] = 2
        frames = [(outline, []) for _ in range(4)]
        motion = [{"flow_forward": flow} for _ in frames]
        targets = tool.derive_beat_targets(frames, motion, [0, .09, .18, .27], .36, 120)
        self.assertTrue(np.isfinite(targets).all())
        self.assertTrue((targets[:, 1] >= 60).all())
        self.assertTrue((targets[:, 0] >= 52).all())
        np.testing.assert_allclose(np.diff(targets, axis=0), [[2, 0]] * 3)

    def test_still_frames_and_variable_timestamps_produce_stable_finite_points(self):
        outline = np.array([[8, 4], [88, 4], [88, 88], [8, 88], [8, 4]], np.float32)
        frames = [(outline, []) for _ in range(4)]
        motion = [{"flow_forward": np.zeros((96, 96, 2), np.float32)} for _ in frames]
        targets = tool.derive_beat_targets(frames, motion, [0, .2, .51, .6], .8, 120)
        self.assertTrue(np.isfinite(targets).all())
        np.testing.assert_array_equal(targets, np.tile(targets[0], (4, 1)))
        self.assertTrue((targets > 8).all())
        self.assertTrue((targets < 88).all())


if __name__ == "__main__":
    unittest.main()
