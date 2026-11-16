"""Print MIDI events in track order."""

import argparse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("midi_file", help="Path to a MIDI file")
    args = parser.parse_args()

    from mido import MidiFile

    midi = MidiFile(args.midi_file)
    for track_index, track in enumerate(midi.tracks):
        print(f"Track {track_index}")
        tick = 0
        for event in track:
            tick += event.time
            print(f"  tick={tick:>8}  {event!r}")


if __name__ == "__main__":
    main()


