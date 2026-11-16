#!/usr/bin/env python3
"""Bake a dance video into vector keyframes with motion-guided interpolation.

Run with Python, NumPy, OpenCV and ffprobe installed. This is an offline authoring
tool: the engine only needs the resulting JSON, never the video or Python.
"""

import argparse
import hashlib
import json
import math
from pathlib import Path
import subprocess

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


def bake_motion(frames, images):
    estimator = cv2.DISOpticalFlow_create(cv2.DISOPTICAL_FLOW_PRESET_MEDIUM)
    motion = [dict() for _ in frames]
    for index, (outline, details) in enumerate(frames):
        following = (index + 1) % len(frames)
        forward = estimator.calc(images[index], images[following], None)
        backward = estimator.calc(images[following], images[index], None)
        start, end = match_contours(outline, frames[following][0], forward)
        motion[index]["outline_from"] = start
        motion[index]["outline_to"] = end
        motion[index]["details_forward"] = [path + sample_flow(path, forward) for path in details]
        motion[following]["details_backward"] = [
            path + sample_flow(path, backward) for path in frames[following][1]]
        if index % 16 == 0:
            print(f"Matched transition {index + 1}/{len(frames)}", flush=True)
    return motion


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
    motion = bake_motion(frames, images)

    all_points = np.concatenate([outline for outline, _ in frames])
    minimum, maximum = all_points.min(axis=0), all_points.max(axis=0)
    center = (minimum + maximum) * 0.5
    height = float(maximum[1] - minimum[1])

    def normalized(path):
        points = (path - center) / height
        points[:, 1] *= -1  # Bevy's world Y points upwards.
        return [[round(float(x), 5), round(float(y), 5)] for x, y in points]

    data = {
        "version": 2,
        "source": args.video.name,
        "source_sha256": hashlib.sha256(args.video.read_bytes()).hexdigest(),
        "source_bpm": args.source_bpm,
        "duration_seconds": duration,
        "aspect_ratio": round(float((maximum[0] - minimum[0]) / height), 6),
        "interpolation": "motion_guided_linear",
        "frames": [
            {"seconds": round(seconds - timestamps[0], 6),
             "outline": normalized(outline),
             "details": [normalized(path) for path in details],
             "outline_from": normalized(tween["outline_from"]),
             "outline_to": normalized(tween["outline_to"]),
             "details_forward": [normalized(path) for path in tween["details_forward"]],
             "details_backward": [normalized(path) for path in tween["details_backward"]]}
            for seconds, (outline, details), tween in zip(timestamps, frames, motion)
        ],
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(data, separators=(",", ":")) + "\n")
    if args.preview_dir:
        args.preview_dir.mkdir(parents=True, exist_ok=True)
        for index, preview in enumerate(previews):
            cv2.imwrite(str(args.preview_dir / f"{index:03}.png"), preview)
        indices = np.linspace(0, len(previews) - 1, 8, dtype=int)
        tiles = [np.hstack([image, previews[index]])
                 for index in indices
                 for ok, image in [read_frame(args.video, int(index))] if ok]
        contact = np.vstack([np.hstack(tiles[index:index+2]) for index in range(0, 8, 2)])
        cv2.imwrite(str(args.preview_dir / "contact.png"), contact)
    print(f"Baked {len(frames)} poses, {duration:g}s at {args.source_bpm:g} BPM to {args.output}")
    print(f"{sum(len(frame['outline']) + sum(map(len, frame['details'])) for frame in data['frames'])} vector points, {args.output.stat().st_size:,} bytes")


def read_frame(video, index):
    capture = cv2.VideoCapture(str(video))
    capture.set(cv2.CAP_PROP_POS_FRAMES, index)
    result = capture.read()
    capture.release()
    return result


if __name__ == "__main__":
    main()
