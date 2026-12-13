//! 플레이어 창.

use crate::mpv::{self, Event, Mpv};
use egui::{pos2, vec2, Color32, Rect, Sense};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use suite_core::{catalog::MEDIA_EXTS, fsutil, settings, SuitePaths};
use eframe::glow::{self, HasContext};
use suite_ui::{dialog, egui, Toast};

const ID: &str = "player";
const SUB_EXTS: &[&str] = &["srt", "smi", "sami", "ass", "ssa", "vtt", "sub"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Repeat {
    Off,
    One,
    All,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct PlayerSettings {
    volume: f64,
    muted: bool,
    show_playlist: bool,
    repeat: Repeat,
    /// 장면 저장 폴더(없으면 영상 옆)
    shot_dir: Option<PathBuf>,
    resume: bool,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        PlayerSettings { volume: 80.0, muted: false, show_playlist: false, repeat: Repeat::Off, shot_dir: None, resume: true }
    }
}

/// 매 프레임 mpv에서 읽어 오는 상태
#[derive(Default)]
struct State {
    pos: f64,
    dur: f64,
    paused: bool,
    eof: bool,
    speed: f64,
    sub_delay: f64,
    ab: (Option<f64>, Option<f64>),
    has_video: bool,
    title: String,
}

struct Video {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    id: egui::TextureId,
    size: [i32; 2],
}

struct Track {
    id: i64,
    kind: String,
    label: String,
    selected: bool,
}

pub struct App {
    settings: PlayerSettings,
    mpv: Option<Mpv>,
    engine_error: Option<String>,
    gl_ready: bool,
    video: Option<Video>,
    playlist: Vec<PathBuf>,
    current: Option<usize>,
    st: State,
    fullscreen: bool,
    last_activity: Instant,
    seek_drag: Option<f64>,
    load_error: Option<String>,
    toast: Toast,
}

unsafe extern "C" fn wake(ctx: *mut std::ffi::c_void) {
    let ctx = &*(ctx as *const egui::Context);
    ctx.request_repaint();
}

impl App {
    pub fn new(cc: &eframe::CreationContext, files: Vec<PathBuf>) -> App {
        let settings: PlayerSettings = settings::load(ID);
        let (mpv, engine_error) = match mpv::locate() {
            None => (None, Some("영상 재생 엔진(libmpv)이 설치되어 있지 않습니다".to_string())),
            Some(lib) => match Mpv::new(&lib, &mpv_options(&settings)) {
                Ok(m) => (Some(m), None),
                Err(e) => (None, Some(format!("{e:#}"))),
            },
        };
        if let Some(m) = &mpv {
            // 엔진 사건이 생기면 화면을 다시 그리도록(Context는 프로그램 끝까지 유지)
            let ctx: &'static egui::Context = Box::leak(Box::new(cc.egui_ctx.clone()));
            m.set_wakeup(wake, ctx as *const _ as *mut _);
        }
        // vo=libmpv는 파일을 열기 전에 출력(render context)이 있어야 한다 → GL이 준비된 지금 만든다
        let mut gl_ready = false;
        let mut engine_error = engine_error;
        let mut mpv = mpv;
        if let (Some(m), Some(_)) = (mpv.as_mut(), cc.gl.as_ref()) {
            match m.init_gl(cc.get_proc_address.as_deref(), render_wake, std::ptr::null_mut()) {
                Ok(()) => gl_ready = true,
                Err(e) => engine_error = Some(format!("영상 출력 준비 실패: {e:#}")),
            }
        }
        let mut app = App {
            settings,
            mpv,
            engine_error,
            gl_ready,
            video: None,
            playlist: vec![],
            current: None,
            st: State { speed: 1.0, ..Default::default() },
            fullscreen: false,
            last_activity: Instant::now(),
            seek_drag: None,
            load_error: None,
            toast: Toast::default(),
        };
        app.add(files, true);
        app
    }

    fn add(&mut self, files: Vec<PathBuf>, play_first: bool) {
        let mut first_new = None;
        for f in files {
            let f = std::path::absolute(&f).unwrap_or(f);
            if f.is_dir() {
                let mut inner = fsutil::list_files_with_ext(&f, MEDIA_EXTS);
                inner.sort_by(|a, b| fsutil::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
                for g in inner {
                    first_new.get_or_insert(self.playlist.len());
                    self.playlist.push(g);
                }
                continue;
            }
            let ext = fsutil::ext_lower(&f);
            if SUB_EXTS.contains(&ext.as_str()) {
                if let Some(m) = &self.mpv {
                    let r = m.command(&["sub-add", &f.to_string_lossy(), "select"]);
                    self.toast.show_text(match r {
                        Ok(()) => format!("자막: {}", file_name(&f)),
                        Err(e) => format!("자막을 불러오지 못했습니다: {e:#}"),
                    });
                }
                continue;
            }
            first_new.get_or_insert(self.playlist.len());
            self.playlist.push(f);
        }
        if let Some(i) = first_new {
            if play_first || self.current.is_none() {
                self.play(i);
            }
        }
    }

    fn play(&mut self, i: usize) {
        let Some(path) = self.playlist.get(i).cloned() else { return };
        self.current = Some(i);
        self.load_error = None;
        if let Some(m) = &self.mpv {
            if self.settings.resume {
                let _ = m.command(&["write-watch-later-config"]);
            }
            let _ = m.command(&["loadfile", &path.to_string_lossy(), "replace"]);
            let _ = m.set_flag("pause", false);
            let _ = m.set_str("loop-file", if self.settings.repeat == Repeat::One { "inf" } else { "no" });
        }
    }

    fn next(&mut self, step: isize) {
        let n = self.playlist.len();
        if n == 0 {
            return;
        }
        let cur = self.current.unwrap_or(0) as isize;
        let mut j = cur + step;
        if j < 0 || j >= n as isize {
            if self.settings.repeat == Repeat::All {
                j = j.rem_euclid(n as isize);
            } else {
                return;
            }
        }
        self.play(j as usize);
    }

    fn refresh_state(&mut self) {
        let Some(m) = &self.mpv else { return };
        let was_eof = self.st.eof;
        self.st.pos = m.get_f64("time-pos").unwrap_or(0.0);
        self.st.dur = m.get_f64("duration").unwrap_or(0.0);
        self.st.paused = m.get_flag("pause").unwrap_or(true);
        self.st.eof = m.get_flag("eof-reached").unwrap_or(false);
        self.st.speed = m.get_f64("speed").unwrap_or(1.0);
        self.st.sub_delay = m.get_f64("sub-delay").unwrap_or(0.0);
        self.st.ab = (m.get_f64("ab-loop-a"), m.get_f64("ab-loop-b"));
        self.st.has_video = m.get_i64("dwidth").unwrap_or(0) > 0;
        self.st.title = m.get_str("media-title").unwrap_or_default();
        let mut ended = false;
        let mut failed = None;
        for e in m.events() {
            match e {
                Event::EndFile { error: Some(err), .. } => failed = Some(err),
                Event::EndFile { eof: true, .. } => ended = true,
                Event::FileLoaded => self.load_error = None,
                _ => {}
            }
        }
        if let Some(err) = failed {
            let name = self.current.and_then(|i| self.playlist.get(i)).map(|p| file_name(p)).unwrap_or_default();
            self.load_error = Some(format!("{name}: 재생할 수 없습니다 ({err})"));
        }
        // keep-open이라 끝나면 마지막 장면에서 멈춘다 → 다음 곡으로
        let more = self.current.is_some_and(|c| c + 1 < self.playlist.len()) || self.settings.repeat == Repeat::All;
        if ((self.st.eof && !was_eof) || ended) && self.settings.repeat != Repeat::One && more {
            self.next(1);
        }
    }

    fn toggle_pause(&mut self) {
        if let Some(m) = &self.mpv {
            if self.st.eof {
                let _ = m.command(&["seek", "0", "absolute"]);
                let _ = m.set_flag("pause", false);
            } else {
                let _ = m.set_flag("pause", !self.st.paused);
            }
        }
    }

    fn seek(&self, t: f64, relative: bool) {
        if let Some(m) = &self.mpv {
            let _ = m.command(&["seek", &format!("{t:.3}"), if relative { "relative" } else { "absolute" }]);
        }
    }

    fn set_volume(&mut self, v: f64) {
        self.settings.volume = v.clamp(0.0, 130.0);
        if let Some(m) = &self.mpv {
            let _ = m.set_f64("volume", self.settings.volume);
        }
    }

    fn set_mute(&mut self, mute: bool) {
        self.settings.muted = mute;
        if let Some(m) = &self.mpv {
            let _ = m.set_flag("mute", mute);
        }
    }

    fn set_speed(&self, s: f64) {
        if let Some(m) = &self.mpv {
            let _ = m.set_f64("speed", (s * 100.0).round().clamp(10.0, 400.0) / 100.0);
        }
    }

    fn sub_delay(&mut self, d: f64) {
        if let Some(m) = &self.mpv {
            let v = if d == 0.0 { 0.0 } else { self.st.sub_delay + d };
            let _ = m.set_f64("sub-delay", v);
            self.toast.show_text(format!("자막 싱크 {:+.1}초", v));
        }
    }

    fn ab_loop(&mut self) {
        if let Some(m) = &self.mpv {
            let _ = m.command(&["ab-loop"]);
            let (a, b) = (m.get_f64("ab-loop-a"), m.get_f64("ab-loop-b"));
            self.toast.show_text(match (a, b) {
                (Some(a), None) => format!("구간 반복 시작점 {}", fmt_time(a)),
                (Some(a), Some(b)) => format!("구간 반복 {} – {}", fmt_time(a), fmt_time(b)),
                _ => "구간 반복 끔".into(),
            });
        }
    }

    fn screenshot(&mut self) {
        let (Some(m), Some(cur)) = (&self.mpv, self.current.and_then(|i| self.playlist.get(i))) else { return };
        if !self.st.has_video {
            return;
        }
        let dir = self.settings.shot_dir.clone().unwrap_or_else(|| cur.parent().map(Path::to_path_buf).unwrap_or_default());
        let stem = cur.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let t = fmt_time(m.get_f64("time-pos").unwrap_or(self.st.pos)).replace(':', ".");
        let out = fsutil::unique_path(&dir.join(format!("{stem} {t}.png")));
        let r = m.command(&["screenshot-to-file", &out.to_string_lossy(), "video"]);
        self.toast.show_text(match r {
            Ok(()) => format!("장면 저장: {}", file_name(&out)),
            Err(e) => format!("장면 저장 실패: {e:#}"),
        });
    }

    fn tracks(&self) -> Vec<Track> {
        let Some(m) = &self.mpv else { return vec![] };
        let n = m.get_i64("track-list/count").unwrap_or(0);
        (0..n)
            .filter_map(|i| {
                let p = |k: &str| m.get_str(&format!("track-list/{i}/{k}"));
                let kind = p("type")?;
                let id = m.get_i64(&format!("track-list/{i}/id"))?;
                let mut label = p("title").unwrap_or_default();
                if let Some(lang) = p("lang") {
                    label = if label.is_empty() { lang } else { format!("{label} ({lang})") };
                }
                if label.is_empty() {
                    label = format!("{} {id}", p("codec").unwrap_or_default());
                }
                if m.get_flag(&format!("track-list/{i}/external")).unwrap_or(false) {
                    label.push_str(" · 외부");
                }
                Some(Track { id, kind, label, selected: m.get_flag(&format!("track-list/{i}/selected")).unwrap_or(false) })
            })
            .collect()
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        ctx.request_repaint();
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        use egui::Key;
        let pressed: Vec<(Key, egui::Modifiers)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                    _ => None,
                })
                .collect()
        });
        for (k, m) in pressed {
            self.last_activity = Instant::now();
            let big = if m.shift { 60.0 } else { 5.0 };
            match k {
                Key::Space | Key::K => self.toggle_pause(),
                Key::ArrowLeft => self.seek(-big, true),
                Key::ArrowRight => self.seek(big, true),
                Key::ArrowUp => self.set_volume(self.settings.volume + 5.0),
                Key::ArrowDown => self.set_volume(self.settings.volume - 5.0),
                Key::M => self.set_mute(!self.settings.muted),
                Key::F | Key::Enter => self.set_fullscreen(ctx, !self.fullscreen),
                Key::Escape if self.fullscreen => self.set_fullscreen(ctx, false),
                Key::PageUp => self.next(-1),
                Key::PageDown => self.next(1),
                Key::OpenBracket => self.set_speed(self.st.speed - 0.1),
                Key::CloseBracket => self.set_speed(self.st.speed + 0.1),
                Key::Backspace => self.set_speed(1.0),
                Key::Z => self.sub_delay(-0.1),
                Key::X => self.sub_delay(0.1),
                Key::L => self.ab_loop(),
                Key::S => self.screenshot(),
                Key::Comma => {
                    if let Some(mp) = &self.mpv {
                        let _ = mp.command(&["frame-back-step"]);
                    }
                }
                Key::Period => {
                    if let Some(mp) = &self.mpv {
                        let _ = mp.command(&["frame-step"]);
                    }
                }
                Key::O if m.command => self.open_dialog(),
                Key::P => self.settings.show_playlist = !self.settings.show_playlist,
                _ => {}
            }
        }
    }

    fn open_dialog(&mut self) {
        let files = dialog::pick_files(&[("영상·음악", MEDIA_EXTS), ("자막", SUB_EXTS)]);
        if !files.is_empty() {
            self.add(files, true);
        }
    }

    /// 영상 영역 크기에 맞춘 FBO 텍스처를 준비하고, 새 장면이 있으면 mpv가 그 위에 그린다.
    fn render_video(&mut self, frame: &mut eframe::Frame, size_px: [i32; 2]) -> Option<egui::TextureId> {
        let gl = frame.gl()?.clone();
        let m = self.mpv.as_mut()?;
        if !self.gl_ready {
            if let Err(e) = m.init_gl(None, render_wake, std::ptr::null_mut()) {
                self.engine_error = Some(format!("영상 출력 준비 실패: {e:#}"));
                return None;
            }
            self.gl_ready = true;
        }
        let [w, h] = [size_px[0].max(16), size_px[1].max(16)];
        let mut resized = false;
        unsafe {
            if self.video.is_none() {
                let tex = gl.create_texture().ok()?;
                let fbo = gl.create_framebuffer().ok()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
                gl.bind_texture(glow::TEXTURE_2D, None);
                let id = frame.register_native_glow_texture(tex);
                self.video = Some(Video { fbo, tex, id, size: [0, 0] });
            }
            let v = self.video.as_mut()?;
            if v.size != [w, h] {
                gl.bind_texture(glow::TEXTURE_2D, Some(v.tex));
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(v.fbo));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(v.tex), 0);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                v.size = [w, h];
                resized = true;
            }
            if m.needs_render() || resized {
                // egui가 남긴 GL 상태(가위·혼합·셰이더 등)가 mpv 그리기를 방해하지 않게 되돌린다
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::BLEND);
                gl.disable(glow::CULL_FACE);
                gl.disable(glow::DEPTH_TEST);
                gl.disable(glow::FRAMEBUFFER_SRGB);
                gl.color_mask(true, true, true, true);
                gl.use_program(None);
                gl.bind_vertex_array(None);
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, None);
                m.render_to(v.fbo.0.get(), w, h);
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
            Some(v.id)
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // 탐색 막대
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::click_and_drag());
        let p = ui.painter_at(r);
        let track = Rect::from_min_max(pos2(r.left() + 6.0, r.center().y - 3.0), pos2(r.right() - 6.0, r.center().y + 3.0));
        p.rect_filled(track, 3.0, ui.visuals().widgets.inactive.bg_fill);
        let dur = self.st.dur.max(0.0);
        let x_of = |t: f64| track.left() + if dur > 0.0 { (t / dur).clamp(0.0, 1.0) as f32 * track.width() } else { 0.0 };
        let shown = self.seek_drag.unwrap_or(self.st.pos);
        p.rect_filled(Rect::from_min_max(track.min, pos2(x_of(shown), track.max.y)), 3.0, Color32::from_rgb(70, 150, 235));
        if let (Some(a), b) = self.st.ab {
            let xb = b.map(x_of).unwrap_or(x_of(shown));
            p.rect_filled(Rect::from_min_max(pos2(x_of(a), track.top() - 3.0), pos2(xb, track.bottom() + 3.0)), 2.0, Color32::from_rgba_unmultiplied(240, 180, 60, 110));
        }
        p.circle_filled(pos2(x_of(shown), track.center().y), 6.0, Color32::WHITE);
        let t_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
        if let Some(h) = resp.hover_pos() {
            if dur > 0.0 {
                resp.clone().on_hover_text_at_pointer(fmt_time(t_at(h.x)));
            }
        }
        if resp.dragged() {
            if let Some(pp) = resp.interact_pointer_pos() {
                let t = t_at(pp.x);
                self.seek_drag = Some(t);
                if let Some(m) = &self.mpv {
                    let _ = m.command(&["seek", &format!("{t:.3}"), "absolute+keyframes"]);
                }
            }
        }
        if resp.drag_stopped() || resp.clicked() {
            if let Some(pp) = resp.interact_pointer_pos() {
                self.seek(t_at(pp.x), false);
            }
            self.seek_drag = None;
        }

        ui.horizontal(|ui| {
            if ui.button("⏮").on_hover_text("이전 (PgUp)").clicked() {
                self.next(-1);
            }
            let icon = if self.st.paused || self.st.eof { "▶" } else { "⏸" };
            if ui.add(egui::Button::new(egui::RichText::new(icon).size(18.0)).min_size(vec2(36.0, 0.0))).on_hover_text("재생/일시정지 (Space)").clicked() {
                self.toggle_pause();
            }
            if ui.button("⏭").on_hover_text("다음 (PgDn)").clicked() {
                self.next(1);
            }
            ui.label(format!("{} / {}", fmt_time(shown), fmt_time(dur)));
            ui.separator();
            let vol_icon = if self.settings.muted || self.settings.volume == 0.0 { "🔇" } else { "🔊" };
            if ui.button(vol_icon).on_hover_text("소리 끄기 (M)").clicked() {
                self.set_mute(!self.settings.muted);
            }
            let mut v = self.settings.volume;
            if ui.add(egui::Slider::new(&mut v, 0.0..=130.0).show_value(false)).changed() {
                self.set_volume(v);
            }
            ui.separator();
            egui::ComboBox::from_id_salt("speed").width(64.0).selected_text(format!("{:.2}×", self.st.speed).replace(".00", ".0")).show_ui(ui, |ui| {
                for s in [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
                    if ui.selectable_label((self.st.speed - s).abs() < 0.01, format!("{s}×")).clicked() {
                        self.set_speed(s);
                    }
                }
            });
            let ab_label = match self.st.ab {
                (Some(_), Some(_)) => "A-B ✔",
                (Some(_), None) => "A-…",
                _ => "A-B",
            };
            if ui.selectable_label(self.st.ab.0.is_some(), ab_label).on_hover_text("구간 반복: 누를 때마다 시작점 → 끝점 → 끔 (L)").clicked() {
                self.ab_loop();
            }
            ui.menu_button("자막", |ui| {
                if ui.button("자막 파일 불러오기…").clicked() {
                    ui.close();
                    if let Some(f) = dialog::pick_file(&[("자막", SUB_EXTS)]) {
                        self.add(vec![f], false);
                    }
                }
                ui.separator();
                let tracks = self.tracks();
                let subs: Vec<&Track> = tracks.iter().filter(|t| t.kind == "sub").collect();
                if ui.selectable_label(!subs.iter().any(|t| t.selected), "끄기").clicked() {
                    if let Some(m) = &self.mpv {
                        let _ = m.set_str("sid", "no");
                    }
                }
                for t in subs {
                    if ui.selectable_label(t.selected, &t.label).clicked() {
                        if let Some(m) = &self.mpv {
                            let _ = m.set_str("sid", &t.id.to_string());
                        }
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(format!("싱크 {:+.1}초", self.st.sub_delay));
                    if ui.small_button("−0.1 (Z)").clicked() {
                        self.sub_delay(-0.1);
                    }
                    if ui.small_button("+0.1 (X)").clicked() {
                        self.sub_delay(0.1);
                    }
                    if ui.small_button("0").clicked() {
                        self.sub_delay(0.0);
                    }
                });
            });
            ui.menu_button("소리", |ui| {
                let tracks = self.tracks();
                let auds: Vec<&Track> = tracks.iter().filter(|t| t.kind == "audio").collect();
                if auds.is_empty() {
                    ui.weak("소리 트랙 없음");
                }
                for t in auds {
                    if ui.selectable_label(t.selected, &t.label).clicked() {
                        if let Some(m) = &self.mpv {
                            let _ = m.set_str("aid", &t.id.to_string());
                        }
                    }
                }
            });
            if ui.add_enabled(self.st.has_video, egui::Button::new("📷")).on_hover_text("지금 장면 저장 (S)").clicked() {
                self.screenshot();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if self.fullscreen { "🗗" } else { "⛶" }).on_hover_text("전체 화면 (F / 두 번 클릭)").clicked() {
                    self.set_fullscreen(&ctx, !self.fullscreen);
                }
                if ui.selectable_label(self.settings.show_playlist, "☰ 목록").on_hover_text("재생 목록 (P)").clicked() {
                    self.settings.show_playlist = !self.settings.show_playlist;
                }
                let rep = match self.settings.repeat {
                    Repeat::Off => "반복 끔",
                    Repeat::One => "한 곡 반복",
                    Repeat::All => "전체 반복",
                };
                if ui.button(rep).clicked() {
                    self.settings.repeat = match self.settings.repeat {
                        Repeat::Off => Repeat::All,
                        Repeat::All => Repeat::One,
                        Repeat::One => Repeat::Off,
                    };
                    if let Some(m) = &self.mpv {
                        let _ = m.set_str("loop-file", if self.settings.repeat == Repeat::One { "inf" } else { "no" });
                    }
                }
                if ui.button("📂").on_hover_text("열기 (Ctrl+O)").clicked() {
                    self.open_dialog();
                }
            });
        });
    }

    fn playlist_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong(format!("재생 목록 ({})", self.playlist.len()));
            if ui.small_button("➕").on_hover_text("추가").clicked() {
                let files = dialog::pick_files(&[("영상·음악", MEDIA_EXTS)]);
                self.add(files, false);
            }
            if ui.small_button("비우기").clicked() {
                self.playlist.clear();
                self.current = None;
                if let Some(m) = &self.mpv {
                    let _ = m.command(&["stop"]);
                }
            }
        });
        ui.separator();
        let mut play = None;
        let mut remove = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, f) in self.playlist.iter().enumerate() {
                ui.horizontal(|ui| {
                    let cur = self.current == Some(i);
                    let text = if cur { format!("▶ {}", file_name(f)) } else { file_name(f) };
                    if ui.selectable_label(cur, text).double_clicked() {
                        play = Some(i);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✖").clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
        });
        if let Some(i) = play {
            self.play(i);
        }
        if let Some(i) = remove {
            self.playlist.remove(i);
            match self.current {
                Some(c) if c == i => {
                    self.current = None;
                    if let Some(m) = &self.mpv {
                        let _ = m.command(&["stop"]);
                    }
                }
                Some(c) if c > i => self.current = Some(c - 1),
                _ => {}
            }
        }
        ui.weak("두 번 클릭하면 재생");
    }

    fn engine_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.colored_label(Color32::from_rgb(240, 190, 80), self.engine_error.clone().unwrap_or_default());
            ui.add_space(8.0);
            let def = suite_core::engines::MPV;
            if def.can_download() {
                if ui.button("허브에서 엔진 설치").clicked() {
                    let r = suite_core::handoff::launch("hub", &["engine".into(), "install".into(), "mpv".into(), "--gui".into()]);
                    self.toast.show(&ctx, r.map(|_| "허브를 열었습니다. 설치가 끝나면 플레이어를 다시 여세요.".into()).unwrap_or_else(|e| format!("{e:#}")));
                }
            } else {
                ui.label(def.credit);
            }
        });
    }
}

unsafe extern "C" fn render_wake(_ctx: *mut std::ffi::c_void) {
    // 렌더 갱신 알림은 wakeup 콜백과 같은 Context를 깨운다
    if let Some(ctx) = WAKE_CTX.get() {
        ctx.request_repaint();
    }
}

static WAKE_CTX: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

fn mpv_options(s: &PlayerSettings) -> Vec<(&'static str, String)> {
    let local = SuitePaths::get().local_dir().join("player");
    let _ = std::fs::create_dir_all(local.join("watch_later"));
    let mut v = vec![
        ("vo", "libmpv".to_string()),
        ("hwdec", "auto-safe".into()),
        // 렌더 API(고급 제어 없음)에서 직접 렌더링은 화면이 검게 나오는 경우가 있다
        ("vd-lavc-dr", "no".into()),
        // 소리 장치가 없어도 실패하지 않고 무음으로 재생
        ("audio-fallback-to-null", "yes".into()),
        ("keep-open", "yes".into()),
        ("idle", "yes".into()),
        ("osc", "no".into()),
        ("input-default-bindings", "no".into()),
        ("input-vo-keyboard", "no".into()),
        ("terminal", "no".into()),
        ("config", "no".into()),
        ("ytdl", "no".into()),
        ("volume", format!("{}", s.volume)),
        ("mute", if s.muted { "yes".into() } else { "no".into() }),
        ("volume-max", "130".into()),
        ("sub-auto", "fuzzy".into()),
        ("sub-codepage", "auto".into()),
        ("osd-level", "1".into()),
        ("screenshot-format", "png".into()),
        ("watch-later-directory", local.join("watch_later").to_string_lossy().into_owned()),
        ("save-position-on-quit", if s.resume { "yes".into() } else { "no".into() }),
        ("resume-playback", if s.resume { "yes".into() } else { "no".into() }),
    ];
    // 문제 확인용: LITESUITE_MPV_LOG=1 이면 엔진 기록을 터미널에 낸다
    if std::env::var_os("LITESUITE_MPV_LOG").is_some() {
        v.retain(|(k, _)| *k != "terminal");
        v.push(("terminal", "yes".into()));
        v.push(("msg-level", "all=v".into()));
        v.push(("gpu-debug", "yes".into()));
    }
    // 엔진 설정 직접 넣기(문제 우회용): LITESUITE_MPV_OPTS="scale=bilinear,hwdec=no" — 위 설정보다 뒤에 적용된다
    if let Ok(extra) = std::env::var("LITESUITE_MPV_OPTS") {
        for kv in extra.split(',') {
            if let Some((k, val)) = kv.split_once('=') {
                v.push((Box::leak(k.trim().to_string().into_boxed_str()), val.trim().to_string()));
            }
        }
    }
    if cfg!(windows) {
        v.push(("sub-font", "Malgun Gothic".into()));
        v.push(("osd-font", "Malgun Gothic".into()));
    }
    v
}

fn fmt_time(t: f64) -> String {
    let t = t.max(0.0) as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

trait ToastText {
    fn show_text(&mut self, text: impl Into<String>);
}

impl ToastText for Toast {
    fn show_text(&mut self, text: impl Into<String>) {
        PENDING.with(|p| p.borrow_mut().push(text.into()));
    }
}

thread_local! {
    static PENDING: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let _ = WAKE_CTX.set(ctx.clone());
        if let Some(msg) = PENDING.with(|p| p.borrow_mut().pop()) {
            self.toast.show(&ctx, msg);
        }
        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() {
            let only_subs = dropped.iter().all(|f| SUB_EXTS.contains(&fsutil::ext_lower(f).as_str()));
            self.add(dropped, !only_subs);
        }
        if ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.last_activity = Instant::now();
        }
        self.refresh_state();
        self.keys(&ctx);

        let title = if self.current.is_some() && !self.st.title.is_empty() { format!("{} — LiteSuite 플레이어", self.st.title) } else { "LiteSuite 플레이어".into() };
        suite_ui::set_title(&ctx, &title);

        if self.mpv.is_none() {
            egui::CentralPanel::default().show(ui, |ui| self.engine_screen(ui));
            self.toast.ui(&ctx);
            return;
        }

        // 전체 화면에서는 마우스를 움직일 때만 조작 막대를 보인다
        let show_controls = !self.fullscreen || self.last_activity.elapsed() < Duration::from_millis(2500);
        if self.fullscreen && show_controls {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if show_controls {
            egui::Panel::bottom("controls").show(ui, |ui| {
                ui.add_space(2.0);
                self.controls(ui);
                ui.add_space(2.0);
            });
        }
        if self.settings.show_playlist && !self.fullscreen {
            egui::Panel::right("playlist").resizable(true).default_size(260.0).show(ui, |ui| self.playlist_panel(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| {
            let rect = ui.max_rect();
            let resp = ui.allocate_rect(rect, Sense::click());
            let ppp = ctx.pixels_per_point();
            let playing = self.current.is_some();
            if playing && self.st.has_video {
                let px = [(rect.width() * ppp).round() as i32, (rect.height() * ppp).round() as i32];
                if let Some(id) = self.render_video(frame, px) {
                    ui.painter().image(id, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
            } else if playing {
                // 소리만 있는 파일
                ui.painter().text(rect.center() - vec2(0.0, 20.0), egui::Align2::CENTER_CENTER, "♪", egui::FontId::proportional(64.0), Color32::from_gray(120));
                ui.painter().text(rect.center() + vec2(0.0, 40.0), egui::Align2::CENTER_CENTER, &self.st.title, egui::FontId::proportional(18.0), Color32::from_gray(200));
                // 영상이 생기면 바로 그리도록 렌더 준비는 해 둔다
                let _ = self.render_video(frame, [16, 16]);
            } else {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "영상·음악 파일이나 폴더를 끌어다 놓으세요\n(Ctrl+O로 열기)", egui::FontId::proportional(18.0), Color32::from_gray(150));
            }
            if let Some(err) = &self.load_error {
                ui.painter().text(rect.center_top() + vec2(0.0, 30.0), egui::Align2::CENTER_CENTER, err, egui::FontId::proportional(15.0), Color32::from_rgb(240, 130, 110));
            }
            if self.st.paused && !self.st.eof && playing && self.st.has_video {
                ui.painter().text(rect.left_top() + vec2(16.0, 16.0), egui::Align2::LEFT_TOP, "⏸", egui::FontId::proportional(26.0), Color32::from_white_alpha(180));
            }
            if resp.double_clicked() {
                self.set_fullscreen(&ctx, !self.fullscreen);
            } else if resp.clicked() && playing {
                self.toggle_pause();
            }
            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
            if resp.hovered() && scroll != 0.0 {
                self.set_volume(self.settings.volume + (scroll / 50.0) as f64 * 5.0);
            }
        });
        suite_ui::drop_overlay(&ctx, "놓으면 재생 (자막 파일은 지금 영상에 붙임)");
        self.toast.ui(&ctx);
        // 재생 중에는 시간 표시를 갱신
        if self.current.is_some() && !self.st.paused {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        if let Some(m) = &self.mpv {
            if self.settings.resume && self.current.is_some() {
                let _ = m.command(&["write-watch-later-config"]);
            }
        }
        if let Some(m) = &mut self.mpv {
            m.free_gl();
        }
        let _ = settings::save(ID, &self.settings);
    }
}
