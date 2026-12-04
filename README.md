# Crumb

An 8-bit sampler (CLAP / VST3) built with [nih-plug](https://github.com/robbert-vdh/nih-plug). It plays
samples the way an Amiga tracker did: stepped at one of the 36 ProTracker playback rates, rounded to 8 bits,
no smoothing.

- **Sample mode:** the sample plays across the keyboard, middle C at its own pitch, 16 voices.
- **Slice mode:** the sample is cut into 1–64 equal slices, or at its detected hits (Sensitivity sets how
  many), from middle C upward. Mono.
- Controls: Rate (crunch), Pitch, Slice by, Slices, Sensitivity, Attack, Release, Volume.

Loads WAV files from the built-in browser (click a file; Auto-play auditions it) or the Load button. Linux only for now (the file picker uses `zenity`).

```sh
cargo xtask bundle crumb --release
cp -r target/bundled/Crumb.clap ~/.clap/
```
