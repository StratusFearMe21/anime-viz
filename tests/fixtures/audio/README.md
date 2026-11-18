These small synthetic files exercise Rodio FLAC, MP3 and Ogg/Vorbis
decoding without external programs or downloads during tests. Each contains
8329 stereo frames at 48000 Hz. The first 1000 frames are silent; the remaining
frames contain a 400 Hz sine on the left and a 700 Hz sine on the right, with
amplitude 0.3. Tests check channel order, gain, leading silence, gapless duration
and the partial final packet.

Generate the source WAV with Python's standard library:

```python
import math
import struct
import wave

with wave.open("tone.wav", "wb") as stream:
    stream.setparams((2, 2, 48000, 0, "NONE", "not compressed"))
    stream.writeframes(b"".join(
        struct.pack("<h", 0 if frame < 1000 else round(
            0.3 * 32767 * math.sin(math.tau * (400 + 300 * channel) * frame / 48000)
        ))
        for frame in range(8329)
        for channel in range(2)
    ))
```

Encode the fixtures using FFmpeg (only needed when regenerating them):

```sh
ffmpeg -i tone.wav -map_metadata -1 -c:a flac tone.flac
ffmpeg -i tone.wav -map_metadata -1 -c:a libmp3lame -b:a 192k tone.mp3
ffmpeg -i tone.wav -map_metadata -1 -c:a libvorbis -q:a 6 tone.ogg
```
