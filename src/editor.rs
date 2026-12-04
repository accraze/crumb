//! Plain egui editor: a sample browser on the left; Load button, waveform with slice markers and a
//! slider per param on the right.

use crate::{hit_starts, hit_threshold, load_wav, CrumbParams, Mode, Shared, SliceBy};
use nih_plug::prelude::*;
use nih_plug_egui::egui::{self, Color32, Pos2, Sense, Stroke, Vec2};
use nih_plug_egui::{create_egui_editor, resizable_window::ResizableWindow, widgets::ParamSlider};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const WIDTH: u32 = 900;
pub const HEIGHT: u32 = 480;
const WAVE: Color32 = Color32::from_rgb(120, 220, 140);
const SLICE: Color32 = Color32::from_rgb(240, 190, 30);

pub fn create(params: Arc<CrumbParams>, shared: Arc<Shared>) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        params.editor_state.clone(),
        Browser::default(),
        |_, _| {},
        move |ctx, setter, browser| {
            let sample = shared.display.lock().unwrap().clone();
            let current = sample.as_ref().map(|s| Path::new(&s.path));
            // (file, play it once) chosen this frame
            let mut to_load: Option<(PathBuf, bool)> = None;

            if browser.dir.as_os_str().is_empty() {
                let saved = params.browse_dir.read().unwrap().clone();
                browser.dir = if !saved.is_empty() {
                    saved.into()
                } else if let Some(parent) = current.and_then(Path::parent) {
                    parent.into()
                } else {
                    std::env::var_os("HOME").unwrap_or_default().into()
                };
            }
            if browser.listed.as_ref() != Some(&browser.dir) {
                browser.list(&params);
            }

            ResizableWindow::new("resize")
                .min_size(Vec2::new(720.0, 360.0))
                .show(ctx, &params.editor_state, |ui| {
                    egui::SidePanel::left("browser")
                        .exact_width(260.0)
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui.button("Folder…").clicked() {
                                    if let Some(dir) = pick_dir() {
                                        browser.dir = dir;
                                    }
                                }
                                if ui.button("Up").clicked() {
                                    if let Some(parent) = browser.dir.parent() {
                                        browser.dir = parent.into();
                                    }
                                }
                                ui.checkbox(&mut browser.auto_play, "Auto-play");
                            });
                            ui.weak(browser.dir.to_string_lossy());
                            if !browser.list_error.is_empty() {
                                ui.colored_label(Color32::LIGHT_RED, browser.list_error.as_str());
                            }
                            ui.separator();

                            // Up/Down step through the files, if the host passes those keys on
                            let files: Vec<&PathBuf> = browser
                                .entries
                                .iter()
                                .filter(|e| !e.1)
                                .map(|e| &e.0)
                                .collect();
                            let at = files.iter().position(|f| Some(f.as_path()) == current);
                            let step = ctx.input(|i| {
                                i.key_pressed(egui::Key::ArrowDown) as i32
                                    - i.key_pressed(egui::Key::ArrowUp) as i32
                            });
                            if step != 0 && !files.is_empty() {
                                let next = match at {
                                    Some(at) => (at as i32 + step).clamp(0, files.len() as i32 - 1),
                                    None => 0,
                                };
                                to_load = Some((files[next as usize].clone(), browser.auto_play));
                            }

                            let mut open_dir = None;
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                                for (path, is_dir) in &browser.entries {
                                    let name =
                                        path.file_name().unwrap_or_default().to_string_lossy();
                                    if *is_dir {
                                        if ui.selectable_label(false, format!("{name}/")).clicked()
                                        {
                                            open_dir = Some(path.clone());
                                        }
                                    } else if ui
                                        .selectable_label(Some(path.as_path()) == current, name)
                                        .clicked()
                                    {
                                        to_load = Some((path.clone(), browser.auto_play));
                                    }
                                }
                            });
                            if let Some(dir) = open_dir {
                                browser.dir = dir;
                            }
                        });

                    egui::CentralPanel::default().show_inside(ui, |ui| {
                        // Scrolls if the window is made shorter than the controls
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui.button("Load WAV…").clicked() {
                                    // shortcut: blocks the GUI while the dialog is open
                                    if let Some(path) = pick_wav() {
                                        if let Some(parent) = path.parent() {
                                            browser.dir = parent.into();
                                        }
                                        to_load = Some((path, false));
                                    }
                                }
                                match &sample {
                                    Some(s) => ui.label(
                                        std::path::Path::new(&s.path)
                                            .file_name()
                                            .map_or(s.path.clone(), |n| {
                                                n.to_string_lossy().into_owned()
                                            }),
                                    ),
                                    None => ui.label(
                                        "No sample loaded: pick one on the left or click Load",
                                    ),
                                };
                            });
                            if let Some((path, play)) = to_load.take() {
                                // shortcut: decodes on the GUI thread, so a long file freezes the window briefly
                                match load_wav(&path) {
                                    Ok(s) => {
                                        *params.sample_path.write().unwrap() = s.path.clone();
                                        shared.offer(s, play);
                                        browser.load_error.clear();
                                    }
                                    Err(e) => {
                                        browser.load_error =
                                            format!("Couldn't load {}: {e}", path.display())
                                    }
                                }
                                ctx.request_repaint();
                            }
                            if !browser.load_error.is_empty() {
                                ui.colored_label(Color32::LIGHT_RED, browser.load_error.as_str());
                            }

                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 160.0),
                                Sense::hover(),
                            );
                            let painter = ui.painter_at(rect);
                            painter.rect_filled(rect, 4.0, Color32::from_gray(20));
                            if let Some(s) = &sample {
                                let mid = rect.center().y;
                                let half = rect.height() / 2.0 - 4.0;
                                let n = s.peaks.len() as f32;
                                for (i, &(lo, hi)) in s.peaks.iter().enumerate() {
                                    let x = rect.left() + rect.width() * i as f32 / n;
                                    painter.line_segment(
                                        [
                                            Pos2::new(x, mid - hi * half),
                                            Pos2::new(x, mid - lo * half),
                                        ],
                                        Stroke::new(1.0_f32, WAVE),
                                    );
                                }
                                if params.mode.value() == Mode::Slice {
                                    let len = s.data.len() as f32;
                                    let marker = |pos: f32| {
                                        let x = rect.left() + rect.width() * pos / len;
                                        painter.vline(
                                            x,
                                            rect.y_range(),
                                            Stroke::new(1.0_f32, SLICE),
                                        );
                                    };
                                    match params.slice_by.value() {
                                        SliceBy::Equal => {
                                            let count = params.slices.value();
                                            (1..count).for_each(|i| {
                                                marker(len * i as f32 / count as f32)
                                            });
                                        }
                                        SliceBy::Hits => {
                                            let threshold =
                                                hit_threshold(params.sensitivity.value());
                                            hit_starts(&s.hits, threshold)
                                                .skip(1)
                                                .for_each(|p| marker(p as f32));
                                        }
                                    }
                                }
                            }

                            ui.add_space(8.0);
                            egui::Grid::new("params")
                                .num_columns(2)
                                .spacing([16.0, 8.0])
                                .show(ui, |ui| {
                                    let row =
                                        |ui: &mut egui::Ui, name: &str, p: &dyn ParamWidget| {
                                            ui.label(name);
                                            p.show(ui, setter);
                                            ui.end_row();
                                        };
                                    row(ui, "Mode", &params.mode);
                                    row(ui, "Rate", &params.rate);
                                    row(ui, "Pitch", &params.pitch);
                                    row(ui, "Slice by", &params.slice_by);
                                    row(ui, "Slices", &params.slices);
                                    row(ui, "Sensitivity", &params.sensitivity);
                                    row(ui, "Attack", &params.attack);
                                    row(ui, "Release", &params.release);
                                    row(ui, "Volume", &params.volume);
                                });
                            ui.add_space(4.0);
                            ui.weak(match params.mode.value() {
                                Mode::Sample => {
                                    "Sample mode: middle C plays the sample at its own pitch."
                                }
                                Mode::Slice => {
                                    "Slice mode: middle C plays slice 1, C# slice 2, and so on."
                                }
                            });
                        });
                    });
                });
        },
    )
}

/// Editor-side state for the sample browser.
struct Browser {
    dir: PathBuf,
    /// Folder `entries` was read from
    listed: Option<PathBuf>,
    /// (path, is a folder), folders first, then by name
    entries: Vec<(PathBuf, bool)>,
    auto_play: bool,
    list_error: String,
    load_error: String,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            listed: None,
            entries: Vec::new(),
            auto_play: true,
            list_error: String::new(),
            load_error: String::new(),
        }
    }
}

impl Browser {
    /// Reads `dir` (non-hidden folders and WAV files) and saves it as the project's browse folder.
    fn list(&mut self, params: &CrumbParams) {
        self.listed = Some(self.dir.clone());
        *params.browse_dir.write().unwrap() = self.dir.to_string_lossy().into_owned();
        self.list_error.clear();
        self.entries = match list_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) => {
                self.list_error = format!("Couldn't read folder: {e}");
                Vec::new()
            }
        };
    }
}

pub(crate) fn list_dir(dir: &Path) -> std::io::Result<Vec<(PathBuf, bool)>> {
    let mut entries: Vec<(PathBuf, bool)> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            let path = e.path();
            let is_dir = path.is_dir();
            let is_wav = path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("wav"));
            (is_dir || is_wav).then_some((path, is_dir))
        })
        .collect();
    entries.sort_by_key(|(path, is_dir)| {
        (
            !is_dir,
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        )
    });
    Ok(entries)
}

/// Asks zenity for a folder. None if cancelled or zenity is missing.
fn pick_dir() -> Option<PathBuf> {
    zenity(&["--file-selection", "--directory", "--title=Sample folder"])
}

/// Asks zenity for a file. None if cancelled or zenity is missing.
// shortcut: Linux-only (zenity), swap for rfd if this ever builds for macOS/Windows
fn pick_wav() -> Option<PathBuf> {
    zenity(&[
        "--file-selection",
        "--title=Load sample",
        "--file-filter=WAV | *.wav *.WAV",
    ])
}

fn zenity(args: &[&str]) -> Option<PathBuf> {
    let out = std::process::Command::new("zenity")
        .args(args)
        .output()
        .ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim_end_matches('\n');
    (out.status.success() && !path.is_empty()).then(|| path.into())
}

/// Lets the grid hold sliders for params of different types.
trait ParamWidget {
    fn show(&self, ui: &mut egui::Ui, setter: &ParamSetter);
}

impl<P: Param> ParamWidget for P {
    fn show(&self, ui: &mut egui::Ui, setter: &ParamSetter) {
        // Fill the row, leaving room for the value text, so a narrow window doesn't cut sliders off
        let width = (ui.available_width() - 110.0).clamp(80.0, 480.0);
        ui.add(ParamSlider::for_param(self, setter).with_width(width));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_then_wavs() {
        let dir = std::env::temp_dir().join(format!("crumb-list-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for f in ["b.WAV", "a.wav", "notes.txt", ".hidden.wav"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let names: Vec<String> = list_dir(&dir)
            .unwrap()
            .iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["sub", "a.wav", "b.WAV"]);
    }
}
