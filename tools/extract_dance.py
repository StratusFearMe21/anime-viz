#!/usr/bin/env python3
"""Bake a dance video or GIF into vector keyframes, stroke meshes and beat targets.

Run with Python, NumPy, OpenCV and ffprobe installed. This is an offline authoring
tool: the engine only needs the resulting JSON, never the video or Python.
"""

import argparse
import hashlib
import json
import math
from pathlib import Path
import subprocess
import tempfile
import xml.etree.ElementTree as ET

import cv2
import numpy as np


def sample_flow(points, flow):
    return cv2.remap(flow, points[:, 0:1], points[:, 1:2], cv2.INTER_LINEAR,
                     borderMode=cv2.BORDER_REPLICATE).reshape(-1, 2)


def resample_contour(points, count=512):
    lengths = np.linalg.norm(np.diff(points, axis=0), axis=1)
    distances = np.concatenate(([0.0], np.cumsum(lengths)))
    positions = np.linspace(0, distances[-1], count, endpoint=False)
    return np.column_stack([np.interp(positions, distances, points[:, axis])
                            for axis in range(2)]).astype(np.float32)


def match_contours(source, target, flow):
    """Monotone contour correspondence, guided by the source video's optical flow.

    Dynamic time warping preserves contour order while allowing different limb
    lengths/occlusions. Matching list indexes directly would twist the silhouette.
    """
    source = resample_contour(source)
    target = resample_contour(target)
    predicted = source + sample_flow(source, flow)
    start = np.argmin(np.sum((target - predicted[0]) ** 2, axis=1))
    target = np.roll(target, -int(start), axis=0)
    source = np.vstack((source, source[:1]))
    target = np.vstack((target, target[:1]))
    predicted = np.vstack((predicted, predicted[:1]))
    count = len(source)
    indices = np.arange(count)
    cost = np.sum((predicted[:, None] - target[None, :]) ** 2, axis=2)
    cost += 0.015 * (indices[:, None] - indices[None, :]) ** 2
    score = np.full((count + 1, count + 1), np.inf)
    score[0, 0] = 0
    direction = np.zeros((count + 1, count + 1), np.uint8)
    for diagonal in range(2, 2 * count + 1):
        i = np.arange(max(1, diagonal - count), min(count, diagonal - 1) + 1)
        j = diagonal - i
        previous = np.stack((score[i - 1, j - 1], score[i - 1, j] + 0.5,
                             score[i, j - 1] + 0.5))
        direction[i, j] = np.argmin(previous, axis=0)
        score[i, j] = cost[i - 1, j - 1] + np.min(previous, axis=0)
    pairs = []
    i = j = count
    while i and j:
        pairs.append((i - 1, j - 1))
        move = direction[i, j]
        if move != 2:
            i -= 1
        if move != 1:
            j -= 1
    pairs.reverse()
    return source[[i for i, _ in pairs]], target[[j for _, j in pairs]]


def bake_motion(frames, images, retain_flow=False):
    estimator = cv2.DISOpticalFlow_create(cv2.DISOPTICAL_FLOW_PRESET_MEDIUM)
    motion = [dict() for _ in frames]
    for index, (outline, details) in enumerate(frames):
        following = (index + 1) % len(frames)
        forward = estimator.calc(images[index], images[following], None)
        backward = estimator.calc(images[following], images[index], None)
        start, end = match_contours(outline, frames[following][0], forward)
        motion[index]["outline_from"] = start
        motion[index]["outline_to"] = end
        if retain_flow:
            motion[index]["flow_forward"] = forward
        motion[index]["details_forward"] = [path + sample_flow(path, forward) for path in details]
        motion[following]["details_backward"] = [
            path + sample_flow(path, backward) for path in frames[following][1]]
        if index % 16 == 0:
            print(f"Matched transition {index + 1}/{len(frames)}", flush=True)
    return motion


def transition_paths(frames, index):
    """The shared point order used by the GPU: silhouette, outgoing, incoming."""
    frame = frames[index]
    following = frames[(index + 1) % len(frames)]
    yield frame["outline_from"], frame["outline_to"]
    yield from zip(frame["details"], frame["details_forward"], strict=True)
    yield from zip(following["details_backward"], following["details"], strict=True)


def bake_stroke_layout(frames, index):
    """Bake a ribbon's connectivity, leaving interpolation/width to the GPU.

    Each point has two vertices, one on either side of the centerline. Closed
    paths wrap their neighbors; open endpoints refer to themselves for butt
    caps. Keep points which coincide at only one endpoint of the transition:
    optical-flow contour matching intentionally creates these correspondences.
    The shader skips coincident neighbors when calculating stroke directions.
    No triangle or neighbor reference ever crosses between separate strokes.
    """
    neighbors, vertices, indices = [], [], []
    for source, target in transition_paths(frames, index):
        if len(source) != len(target) or len(source) < 2:
            raise ValueError("Stroke correspondence must preserve at least two points")
        closed = source[0] == source[-1] and target[0] == target[-1]
        count = len(source) - int(closed)
        if count < 2:
            raise ValueError("A stroke needs at least two distinct point slots")
        offset = len(neighbors)
        for point in range(count):
            previous = (point - 1) % count if closed else max(0, point - 1)
            following = (point + 1) % count if closed else min(count - 1, point + 1)
            neighbors.append([offset + previous, offset + following])
            vertices.extend(([offset + point, -1], [offset + point, 1]))
        for point in range(count if closed else count - 1):
            a = (offset + point) * 2
            b = (offset + (point + 1) % count) * 2
            indices.extend((a, a + 1, b, a + 1, b + 1, b))
    return {"neighbors": neighbors, "vertices": vertices, "indices": indices}


def read_beat_targets(directory, count, size):
    """Import reviewed SVG dots in the source image's pixel coordinate system."""
    paths = sorted(directory.glob("frame_*.svg"))
    expected = [directory / f"frame_{index + 1:03}.svg" for index in range(count)]
    if len(paths) != count or set(paths) != set(expected):
        raise ValueError(f"Expected exactly {count} sequential annotated SVG frames in {directory}")
    points = []
    for path in expected:
        root = ET.parse(path).getroot()
        if (float(root.attrib["width"]), float(root.attrib["height"])) != tuple(size):
            raise ValueError(f"SVG canvas must match the source dimensions: {path}")
        dots = [element for element in root.iter() if element.get("id") == "beat-target"
                and element.tag == "{http://www.w3.org/2000/svg}circle"]
        if len(dots) != 1:
            raise ValueError(f"Expected one beat-target circle in {path}")
        point = np.array([float(dots[0].attrib[axis]) for axis in ("cx", "cy")], np.float32)
        if not np.isfinite(point).all() or (point < 0).any() or (point >= size).any():
            raise ValueError(f"Beat target must be finite and inside the source canvas: {path}")
        points.append(point)
    return np.array(points)


def derive_beat_targets(frames, motion, timestamps, duration, source_bpm):
    """Estimate an accent from limb motion over the coming beat, then track it.

    This is a motion heuristic, not anatomical recognition. Reviewed SVG dots
    take precedence. Ignore the head region, remove shared body translation,
    and favor movement/deceleration over the coming beat.
    """
    period = 60.0 / source_bpm
    height, width = motion[0]["flow_forward"].shape[:2]
    yy, xx = np.mgrid[:height, :width]
    grid = (xx % 8 == 4) & (yy % 8 == 4)
    targets = []
    previous_beat = None
    active = None
    for index, ((outline, _), seconds) in enumerate(zip(frames, timestamps, strict=True)):
        mask = np.zeros((height, width), np.uint8)
        cv2.fillPoly(mask, [outline.astype(np.int32)], 255)
        mask = cv2.erode(mask, np.ones((5, 5), np.uint8))
        top, bottom = outline[:, 1].min(), outline[:, 1].max()
        mask[:int(top + (bottom - top) * 0.18)] = 0
        candidates = np.column_stack(np.where((mask != 0) & grid)[::-1]).astype(np.float32)
        if not len(candidates):
            raise ValueError(f"No body points available for frame {index + 1}")
        beat = math.floor((seconds - timestamps[0]) / period + 1e-8)
        if active is not None and beat == previous_beat:
            active += sample_flow(active[None], motion[index - 1]["flow_forward"])[0]
        else:
            predicted = candidates.copy()
            score = np.zeros(len(candidates))
            previous_velocity = None
            # Follow candidate trajectories instead of comparing unrelated pixels.
            for offset in range(len(frames)):
                following = (index + offset) % len(frames)
                elapsed = timestamps[following] - seconds
                if following < index:
                    elapsed += duration
                if elapsed >= period:
                    break
                flow = motion[following]["flow_forward"]
                velocity = sample_flow(predicted, flow)
                shared = np.median(sample_flow(frames[following][0], flow), axis=0)
                relative = velocity - shared
                score += np.linalg.norm(relative, axis=1)
                if previous_velocity is not None:
                    score += 0.5 * np.linalg.norm(relative - previous_velocity, axis=1)
                previous_velocity = relative
                predicted += velocity
            if score.max() > 1e-5:
                active = candidates[int(np.argmax(score))].copy()
            else:
                active = candidates[np.argmin(np.linalg.norm(
                    candidates - candidates.mean(axis=0), axis=1))].copy()
        # Occlusions must not leave an estimated point floating off the body.
        x, y = np.rint(active).astype(int)
        if not (0 <= x < width and 0 <= y < height and mask[y, x]):
            active = candidates[np.argmin(np.linalg.norm(candidates - active, axis=1))].copy()
        targets.append(active.copy())
        previous_beat = beat
    return np.array(targets)


def trace_edges(edges, min_length=9.0):
    """Walk a one-pixel edge graph once, retaining open strokes and closed loops."""
    height, width = edges.shape
    pixels = set(map(int, np.flatnonzero(edges)))

    def neighbors(index):
        y, x = divmod(index, width)
        result = []
        for dy, dx in [(-1, 0), (0, -1), (0, 1), (1, 0),
                       (-1, -1), (-1, 1), (1, -1), (1, 1)]:
            if not (0 <= x + dx < width and 0 <= y + dy < height):
                continue
            other = index + dy * width + dx
            if other not in pixels:
                continue
            # Prefer orthogonal edges over diagonal shortcuts around the same pixel.
            if dx and dy and (index + dx in pixels or index + dy * width in pixels):
                continue
            result.append(other)
        return result

    graph = {index: neighbors(index) for index in sorted(pixels)}
    visited = set()
    paths = []

    def walk(start, next_index):
        path = [start]
        previous, current = start, next_index
        while True:
            visited.add(tuple(sorted((previous, current))))
            path.append(current)
            if current == start or len(graph[current]) != 2:
                break
            a, b = graph[current]
            following = b if a == previous else a
            if tuple(sorted((current, following))) in visited:
                break
            previous, current = current, following
        points = np.array([(index % width, index // width) for index in path], np.float32)
        if cv2.arcLength(points, False) >= min_length:
            simple = cv2.approxPolyDP(points, 0.65, False).reshape(-1, 2)
            if len(simple) >= 2:
                paths.append(simple)

    for index, adjacent in graph.items():
        if len(adjacent) != 2:
            for other in adjacent:
                if tuple(sorted((index, other))) not in visited:
                    walk(index, other)
    for index, adjacent in graph.items():
        for other in adjacent:
            if tuple(sorted((index, other))) not in visited:
                walk(index, other)
    return paths


def trace_frame(image):
    smooth = cv2.GaussianBlur(image, (3, 3), 0)
    # Estimate the cream background from a border strip, independently each frame.
    border = np.concatenate((smooth[:, :24].reshape(-1, 3), smooth[:, -24:].reshape(-1, 3)))
    background = np.median(border, axis=0)
    difference = np.max(np.abs(smooth.astype(np.float32) - background), axis=2)
    foreground = np.uint8(difference > 15) * 255
    foreground = cv2.morphologyEx(foreground, cv2.MORPH_CLOSE, np.ones((3, 3), np.uint8))
    contours, _ = cv2.findContours(foreground, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    if not contours:
        raise ValueError("No foreground contour found")
    outline = max(contours, key=cv2.contourArea)
    if cv2.contourArea(outline) < image.shape[0] * image.shape[1] * 0.05:
        raise ValueError("Foreground is too small to be the dancer")
    mask = np.zeros(foreground.shape, np.uint8)
    cv2.drawContours(mask, [outline], -1, 255, cv2.FILLED)
    simple = cv2.approxPolyDP(outline, 0.9, True).reshape(-1, 2)
    silhouette = np.concatenate((simple, simple[:1])).astype(np.float32)

    edges = cv2.Canny(smooth, 45, 110)
    # Remove the silhouette's edge from the detail layer to avoid drawing it twice.
    interior = cv2.erode(mask, np.ones((5, 5), np.uint8))
    edges = cv2.bitwise_and(edges, interior)
    return silhouette, trace_edges(edges)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("video", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--source-bpm", type=float, default=120.0)
    parser.add_argument("--preview-dir", type=Path)
    parser.add_argument("--beat-targets-dir", type=Path,
                        help="reviewed frame_NNN.svg dots; defaults to the output's sibling directory")
    args = parser.parse_args()
    if not math.isfinite(args.source_bpm) or args.source_bpm <= 0:
        parser.error("--source-bpm must be positive and finite")

    metadata = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_frames",
        "-show_entries", "frame=best_effort_timestamp_time:stream=width,height,duration",
        "-of", "json", str(args.video),
    ]))
    timestamps = [float(frame["best_effort_timestamp_time"]) for frame in metadata["frames"]]
    stream = metadata["streams"][0]
    duration = float(stream["duration"])
    capture = cv2.VideoCapture(str(args.video))
    frames = []
    images = []
    previews = []
    while True:
        ok, image = capture.read()
        if not ok:
            break
        outline, details = trace_frame(image)
        frames.append((outline, details))
        images.append(cv2.cvtColor(image, cv2.COLOR_BGR2GRAY))
        if args.preview_dir:
            preview = np.zeros_like(image)
            cv2.polylines(preview, [outline.astype(np.int32)], False, (245, 245, 245), 1, cv2.LINE_AA)
            cv2.polylines(preview, [path.astype(np.int32) for path in details], False,
                          (165, 165, 165), 1, cv2.LINE_AA)
            previews.append(preview)
    capture.release()
    if len(frames) != len(timestamps) or not frames:
        raise ValueError(f"Decoded {len(frames)} frames, expected {len(timestamps)} timestamps")
    if len(frames) < 2 or any(not math.isfinite(t) for t in timestamps) or any(
            b <= a for a, b in zip(timestamps, timestamps[1:])):
        raise ValueError("At least two frames with increasing finite timestamps are required")
    if not math.isfinite(duration) or duration <= timestamps[-1] - timestamps[0]:
        raise ValueError("Source duration must include the final frame")
    target_directory = args.beat_targets_dir or args.output.with_suffix("")
    annotated = args.beat_targets_dir is not None or any(target_directory.glob("frame_*.svg"))
    targets = read_beat_targets(target_directory, len(frames),
                                np.array([stream["width"], stream["height"]])) if annotated else None
    motion = bake_motion(frames, images, retain_flow=targets is None)
    if targets is None:
        targets = derive_beat_targets(frames, motion, timestamps, duration, args.source_bpm)
    target_source = "svg_annotations" if annotated else "motion_estimate"
    print(f"Beat targets: {target_source} ({len(targets)} frames)", flush=True)

    all_points = np.concatenate([outline for outline, _ in frames])
    minimum, maximum = all_points.min(axis=0), all_points.max(axis=0)
    center = (minimum + maximum) * 0.5
    height = float(maximum[1] - minimum[1])

    def normalized(path):
        points = (path - center) / height
        points[:, 1] *= -1  # Bevy's world Y points upwards.
        return [[round(float(x), 5), round(float(y), 5)] for x, y in points]

    data = {
        "version": 4,
        "source": args.video.name,
        "source_sha256": hashlib.sha256(args.video.read_bytes()).hexdigest(),
        "source_bpm": args.source_bpm,
        "duration_seconds": duration,
        "aspect_ratio": round(float((maximum[0] - minimum[0]) / height), 6),
        "interpolation": "motion_guided_linear",
        "beat_target_source": target_source,
        "frames": [
            {"seconds": round(seconds - timestamps[0], 6),
             "beat_target": normalized(target[None])[0],
             "outline": normalized(outline),
             "details": [normalized(path) for path in details],
             "outline_from": normalized(tween["outline_from"]),
             "outline_to": normalized(tween["outline_to"]),
             "details_forward": [normalized(path) for path in tween["details_forward"]],
             "details_backward": [normalized(path) for path in tween["details_backward"]]}
            for seconds, (outline, details), tween, target in zip(timestamps, frames, motion, targets)
        ],
    }
    for index, frame in enumerate(data["frames"]):
        frame["stroke_layout"] = bake_stroke_layout(data["frames"], index)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    # Keep a failed bake from replacing a usable embedded animation.
    with tempfile.NamedTemporaryFile(mode="w", dir=args.output.parent, delete=False) as temporary:
        temporary.write(json.dumps(data, separators=(",", ":")) + "\n")
        temporary_path = Path(temporary.name)
    temporary_path.replace(args.output)
    if args.preview_dir:
        args.preview_dir.mkdir(parents=True, exist_ok=True)
        for index, preview in enumerate(previews):
            cv2.circle(preview, tuple(np.rint(targets[index]).astype(int)),
                       8, (0, 0, 255), -1, cv2.LINE_AA)
            cv2.imwrite(str(args.preview_dir / f"{index:03}.png"), preview)
        indices = np.linspace(0, len(previews) - 1, 8, dtype=int)
        tiles = [np.hstack([image, previews[index]])
                 for index in indices
                 for ok, image in [read_frame(args.video, int(index))] if ok]
        contact = np.vstack([np.hstack(tiles[index:index+2]) for index in range(0, 8, 2)])
        cv2.imwrite(str(args.preview_dir / "contact.png"), contact)
    print(f"Baked {len(frames)} poses, {duration:g}s at {args.source_bpm:g} BPM to {args.output}")
    print(f"{sum(len(frame['outline']) + sum(map(len, frame['details'])) for frame in data['frames'])} vector points, "
          f"{sum(len(frame['stroke_layout']['indices']) // 3 for frame in data['frames']):,} baked stroke triangles, "
          f"{args.output.stat().st_size:,} bytes")


def read_frame(video, index):
    capture = cv2.VideoCapture(str(video))
    capture.set(cv2.CAP_PROP_POS_FRAMES, index)
    result = capture.read()
    capture.release()
    return result


if __name__ == "__main__":
    main()
