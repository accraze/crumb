# Crumb

8-bit tracker-style sampler plugin (CLAP/VST3) in Rust using nih-plug. Sibling of `../wailer` (same
layout, toolchain, CI and release process). DSP in `src/lib.rs`, GUI in `src/editor.rs`.
The user runs it in Bitwig Studio on Linux (CLAP).

## Commands

```sh
cargo xtask bundle crumb --release && cp -r target/bundled/Crumb.clap ~/.clap/   # build + install
cargo test --release --lib -- --nocapture
cargo clippy --release --lib
```

- Prefix commands with `PATH="$HOME/.cargo/bin:$PATH"` (old distro Rust in /usr/bin can't build nih-plug).
- Add user-facing changes to `CHANGELOG.md` under `[Unreleased]`.
- The "trailing semicolon in macro" warnings come from nih-plug's export macros.

## Structure

- The crunch: `Voice::next` steps through the sample at a ProTracker Paula rate (`PERIODS`, Rate param),
  rounds each step to 8 bits (`crunch`) and holds it. Note pitch scales the step rate, not the step size,
  so pitch and crunch move together. No interpolation or anti-alias filter on purpose.
- Sample loading never touches the audio thread: the GUI decodes (`load_wav`) and calls `Shared::offer`;
  `take_pending` swaps it in with `try_lock` and parks the old one in `trash` for the GUI to free.
  `assert_process_allocs` is on, so the audio thread must not allocate or free.
- The sample path is a `#[persist]` field; `initialize()` (which nih-plug reruns after state restore)
  loads it. Moving/deleting the file loses the sample (no embed yet).
- Hit slicing: `find_hits` runs once at load (dB rise per 256-sample chunk, peak-picked 50 ms apart) and
  stores candidates with their strength in `Sample::hits`. Sensitivity only filters them (`hit_threshold`,
  `hit_starts`), so it's allocation-free on the audio thread and updates live; the GUI draws the same starts.
- Drag and drop needs two patches (see `vendor/PATCHES.md`): baseview pinned to `b5f536e` via
  `[patch]` (the `www.github.com` URL is only there so Cargo sees a different source), and a vendored
  egui-baseview that copies `DragDropped` files into egui's `dropped_files`. The editor reads those.
  `vendor/` is excluded from the workspace so `cargo fmt --check` skips it.
- Browser (`Browser` in editor.rs): lists one folder (`list_dir`), saved in the `browse-dir` persist field.
  Loading with Auto-play calls `Shared::offer(s, true)`; `take_pending` then starts voice 0 on
  `AUDITION_NOTE` (255, which MIDI never sends, so note-offs can't cut it).
- File picker is `zenity` (rfd needs wayland/gtk dev libs that aren't installed). Linux-only.
- `CLAP_ID` and `VST3_CLASS_ID` must never change.
