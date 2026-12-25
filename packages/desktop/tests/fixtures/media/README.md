# Desktop media fixtures

The [media smoke test](../../e2e/media.spec.ts) uses a small VP9 video to
exercise seeking in a large file.

```text
seek.webm → add sparse EBML Void → test seeking in a large file
```

The original test pattern lasts four seconds. For reference, this is
the command used to generate it in an empty directory.

```sh
ffmpeg -f lavfi -i testsrc2=size=160x90:rate=5 -t 4 -c:v libvpx-vp9 -b:v 30k -an seek.webm
```

The test moves the index into ffmpeg’s reserved space and inserts a 240 MiB
Void before the video frames. Audio fixtures are sparse stereo PCM WAV files
generated at 48 kHz. See also the
[playback recovery test](../../e2e/media-state-recovery.spec.ts).
