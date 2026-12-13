//! 뷰어 화면 그리기와 마우스 조작.

use super::*;
use loader::State;

impl suite_ui::eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut suite_ui::eframe::Frame) {
        let ctx = ui.ctx().clone();
        let max_side = ctx.input(|i| i.max_texture_side as u32).clamp(2048, 16384);
        // 미리보기는 모니터의 긴 변에 맞춘다: 전체 화면으로 봐도 1:1보다 흐려지지 않는 가장 작은 크기
        let ppp = ctx.pixels_per_point();
        let preview_side = ctx
            .input(|i| i.viewport().monitor_size)
            .map(|m| (m.x.max(m.y) * ppp).round() as u32)
            .unwrap_or(1920)
            .clamp(1280, 4096)
            .min(max_side);

        let dropped = suite_ui::dropped_files(&ctx);
        if !dropped.is_empty() {
            self.open(dropped);
        }
        self.keys(&ctx);

        // 현재 + 이웃 미리 읽기, 나머지는 메모리에서 뺀다
        if let Some(cur) = self.current().cloned() {
            let n = self.list.len();
            let next = self.list[(self.index + 1) % n].clone();
            let prev = self.list[(self.index + n - 1) % n].clone();
            self.loader.want(&[&cur, &next, &prev], &ctx, preview_side, max_side);

            // 다른 사진으로 넘어가면 앞 사진의 텍스처(확대했다면 원본 크기)를 바로 돌려준다
            if self.texture.as_ref().is_some_and(|t| t.path != cur) {
                self.texture = None;
            }
            if self.texture.is_none() {
                if let Some(d) = self.loader.get(&cur) {
                    let tex = ctx.load_texture("image", d.image.clone(), egui::TextureOptions::LINEAR);
                    self.texture = Some(Shown { path: cur.clone(), tex, full: d.is_full() });
                    let title = format!(
                        "{} ({}/{}) — LiteSuite 이미지 뷰어",
                        cur.file_name().unwrap_or_default().to_string_lossy(),
                        self.index + 1,
                        n
                    );
                    suite_ui::set_title(&ctx, &title);
                }
            }
        }

        if !self.fullscreen {
            self.toolbar(ui);
            self.status_bar(ui);
        }
        if self.settings.show_info {
            self.info_panel(ui);
        }

        let bg = if self.settings.dark_background { egui::Color32::from_gray(24) } else { ui.visuals().panel_fill };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| self.canvas(ui));

        suite_ui::drop_overlay(&ctx, "놓으면 열기");
        self.toast.ui(&ctx);
    }

    fn on_exit(&mut self) {
        let _ = settings::save("view", &self.settings);
    }
}

impl Viewer {
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("열기").on_hover_text("이미지 열기 (O)").clicked() {
                    let files = dialog::pick_files(&[("이미지", IMAGE_EXTS)]);
                    self.open(files);
                }
                ui.separator();
                if ui.button("◀").on_hover_text("이전 (←)").clicked() { self.go(-1); }
                if ui.button("▶").on_hover_text("다음 (→)").clicked() { self.go(1); }
                ui.separator();
                if ui.selectable_label(self.zoom == Zoom::Fit, "맞춤").on_hover_text("0").clicked() { self.zoom = Zoom::Fit; self.pan = egui::Vec2::ZERO; }
                if ui.button("1:1").on_hover_text("1").clicked() { self.zoom = Zoom::Scale(1.0); self.pan = egui::Vec2::ZERO; }
                if ui.button("⟲").on_hover_text("왼쪽 회전 (Shift+R)").clicked() { self.quarter_turns = (self.quarter_turns + 3) % 4; self.crop = None; }
                if ui.button("⟳").on_hover_text("오른쪽 회전 (R)").clicked() { self.quarter_turns = (self.quarter_turns + 1) % 4; self.crop = None; }
                if ui.selectable_label(self.crop_mode, "✂ 자르기").on_hover_text("C — 드래그로 영역 지정").clicked() {
                    self.crop_mode = !self.crop_mode;
                    if !self.crop_mode { self.crop = None; }
                }
                let edited = self.quarter_turns != 0 || self.crop.is_some();
                ui.add_enabled_ui(edited, |ui| {
                    ui.menu_button("💾 저장", |ui| {
                        if ui.button("다른 이름으로 저장… (Ctrl+S)").clicked() { self.save_edit(&ctx, false); ui.close(); }
                        if ui.button("원본 덮어쓰기 (Ctrl+Shift+S)").clicked() { self.save_edit(&ctx, true); ui.close(); }
                    });
                });
                ui.separator();
                let files: Vec<PathBuf> = self.current().cloned().into_iter().collect();
                ui.menu_button("📤 보내기", |ui| {
                    if let Some(msg) = suite_ui::send_to_menu(ui, "view", &files, &["imgopt", "capture", "pdf:img2pdf", "zip:compress-gui"]) {
                        self.toast.show(&ctx, msg);
                    }
                    ui.separator();
                    if ui.button(format!("폴더의 이미지 전체({}장)를 PDF로", self.list.len())).clicked() {
                        let r = suite_core::handoff::send_files_with("pdf", "img2pdf", "view", &self.list);
                        self.toast.show(&ctx, r.map(|_| "보냈습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                        ui.close();
                    }
                    if ui.button(format!("폴더의 이미지 전체({}장)를 최적화로", self.list.len())).clicked() {
                        let r = suite_core::handoff::send_files("imgopt", "view", &self.list);
                        self.toast.show(&ctx, r.map(|_| "보냈습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                        ui.close();
                    }
                });
                if ui.selectable_label(self.settings.show_info, "ℹ 정보").on_hover_text("I").clicked() {
                    self.settings.show_info = !self.settings.show_info;
                }
                ui.menu_button("⚙", |ui| {
                    ui.checkbox(&mut self.settings.wheel_navigates, "휠로 이전/다음 (Ctrl+휠 = 확대)");
                    ui.checkbox(&mut self.settings.dark_background, "어두운 배경");
                    if ui.button("현재 파일 위치 열기").clicked() {
                        if let Some(c) = self.current() { suite_ui::reveal(c); }
                        ui.close();
                    }
                });
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let Some(cur) = self.current() else {
                    ui.weak("이미지를 끌어다 놓거나 [열기]를 누르세요");
                    return;
                };
                ui.label(cur.file_name().unwrap_or_default().to_string_lossy());
                ui.weak(format!("{}/{}", self.index + 1, self.list.len()));
                if let Some(d) = self.loader.get(cur) {
                    ui.separator();
                    ui.weak(format!("{} × {}", d.orig_w, d.orig_h));
                    ui.weak(fsutil::human_size(d.file_size));
                    ui.weak(&d.format);
                }
                ui.separator();
                let pct = match self.zoom { Zoom::Fit => self.last_fit_scale, Zoom::Scale(s) => s } * 100.0;
                ui.weak(format!("{pct:.0}%{}", if self.zoom == Zoom::Fit { " (맞춤)" } else { "" }));
                if self.crop_mode {
                    ui.separator();
                    ui.colored_label(egui::Color32::from_rgb(240, 190, 80), "자르기: 드래그로 영역 지정 → Ctrl+S");
                }
            });
        });
    }

    fn info_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("info").default_size(260.0).show(ui, |ui| {
            ui.heading("정보");
            let Some(cur) = self.current().cloned() else { return };
            egui::Grid::new("info_grid").num_columns(2).striped(true).show(ui, |ui| {
                ui.weak("파일");
                ui.add(egui::Label::new(cur.file_name().unwrap_or_default().to_string_lossy()).wrap());
                ui.end_row();
                ui.weak("폴더");
                ui.add(egui::Label::new(cur.parent().map(|p| p.display().to_string()).unwrap_or_default()).wrap());
                ui.end_row();
                if let Some(d) = self.loader.get(&cur) {
                    ui.weak("해상도");
                    ui.label(format!("{} × {}", d.orig_w, d.orig_h));
                    ui.end_row();
                    ui.weak("크기");
                    ui.label(fsutil::human_size(d.file_size));
                    ui.end_row();
                    ui.weak("형식");
                    ui.label(&d.format);
                    ui.end_row();
                    for (k, v) in &d.exif {
                        ui.weak(k);
                        ui.add(egui::Label::new(v).wrap());
                        ui.end_row();
                    }
                    if d.exif.is_empty() {
                        ui.weak("EXIF");
                        ui.weak("없음");
                        ui.end_row();
                    }
                }
            });
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);

        let Some(cur) = self.current().cloned() else {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "이미지를 끌어다 놓으세요", egui::FontId::proportional(20.0), egui::Color32::GRAY);
            return;
        };
        let decoded = match self.loader.state(&cur) {
            State::Ready(d) => d,
            State::Failed(e) => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, format!("열 수 없습니다\n{e}"), egui::FontId::proportional(16.0), egui::Color32::LIGHT_RED);
                self.wheel_nav(ui, &resp);
                return;
            }
            State::Loading | State::None => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "읽는 중…", egui::FontId::proportional(16.0), egui::Color32::GRAY);
                return;
            }
        };
        if self.texture.is_none() {
            return;
        }

        let rotated = self.quarter_turns % 2 == 1;
        let (ow, oh) = if rotated { (decoded.orig_h, decoded.orig_w) } else { (decoded.orig_w, decoded.orig_h) };
        let (ow, oh) = (ow as f32, oh as f32);
        let fit = (rect.width() / ow).min(rect.height() / oh).min(1.0);
        self.last_fit_scale = fit;
        let scale = match self.zoom { Zoom::Fit => fit, Zoom::Scale(s) => s };
        if self.zoom == Zoom::Fit {
            self.pan = egui::Vec2::ZERO;
        }

        // 휠/핀치 확대(커서 위치 고정)
        let zoom_delta = ui.input(|i| i.zoom_delta());
        if resp.hovered() && zoom_delta != 1.0 {
            self.zoom_at(scale * zoom_delta, scale, rect, resp.hover_pos());
        } else if resp.hovered() {
            if self.settings.wheel_navigates {
                self.wheel_nav(ui, &resp);
            } else {
                let dy = wheel_dy(ui);
                if dy != 0.0 {
                    let f = if dy > 0.0 { 1.15 } else { 1.0 / 1.15 };
                    self.zoom_at(scale * f, scale, rect, resp.hover_pos());
                }
            }
        }
        let scale = match self.zoom { Zoom::Fit => fit, Zoom::Scale(s) => s };

        if resp.double_clicked() {
            self.zoom = if self.zoom == Zoom::Fit { Zoom::Scale(1.0) } else { Zoom::Fit };
            self.pan = egui::Vec2::ZERO;
        }

        // 미리보기가 늘어나 보일 만큼 확대했을 때만 원본 해상도를 올린다. 풀리는 동안은 미리보기를 그대로 보여 준다.
        if self.texture.as_ref().is_some_and(|t| !t.full) && scale * ui.ctx().pixels_per_point() > decoded.ratio() * 1.01 {
            self.loader.request_full(&cur);
            if let Some(img) = self.loader.take_full(&cur) {
                let tex = ui.ctx().load_texture("image-full", img, egui::TextureOptions::LINEAR);
                self.texture = Some(Shown { path: cur.clone(), tex, full: true });
            }
        }
        let Some(tex_id) = self.texture.as_ref().map(|t| t.tex.id()) else { return };

        let size = egui::vec2(ow * scale, oh * scale);
        if !self.crop_mode && resp.dragged() {
            self.pan += resp.drag_delta();
        }
        let dest = egui::Rect::from_center_size(rect.center() + self.pan, size);

        // 회전은 UV를 돌려서 그린다(텍스처 재생성 없이)
        let base = [egui::pos2(0.0, 0.0), egui::pos2(1.0, 0.0), egui::pos2(1.0, 1.0), egui::pos2(0.0, 1.0)];
        let corners = [dest.left_top(), dest.right_top(), dest.right_bottom(), dest.left_bottom()];
        let k = self.quarter_turns as usize % 4;
        let mut mesh = egui::Mesh::with_texture(tex_id);
        for (i, c) in corners.iter().enumerate() {
            mesh.vertices.push(egui::epaint::Vertex { pos: *c, uv: base[(i + 4 - k) % 4], color: egui::Color32::WHITE });
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(mesh));

        if self.crop_mode {
            self.crop_ui(ui, &resp, &painter, dest, &decoded);
        }
    }

    fn wheel_nav(&mut self, ui: &egui::Ui, resp: &egui::Response) {
        if !resp.hovered() {
            return;
        }
        let dy = wheel_dy(ui);
        if dy > 0.0 {
            self.go(-1);
        } else if dy < 0.0 {
            self.go(1);
        }
    }

    fn zoom_at(&mut self, new_scale: f32, old_scale: f32, rect: egui::Rect, cursor: Option<egui::Pos2>) {
        let new_scale = new_scale.clamp(0.02, 40.0);
        let c = cursor.unwrap_or(rect.center());
        let m = rect.center() + self.pan;
        let p = c - m;
        let m2 = c - p * (new_scale / old_scale);
        self.pan = m2 - rect.center();
        self.zoom = Zoom::Scale(new_scale);
    }

    /// 자르기 영역 드래그. 영역은 "회전한 뒤의 원본 픽셀" 좌표로 저장한다.
    fn crop_ui(&mut self, ui: &egui::Ui, resp: &egui::Response, painter: &egui::Painter, dest: egui::Rect, d: &loader::Decoded) {
        let (dw, dh) = if self.quarter_turns % 2 == 1 { (d.orig_h, d.orig_w) } else { (d.orig_w, d.orig_h) };
        let to_img = |p: egui::Pos2| {
            let x = ((p.x - dest.min.x) / dest.width()).clamp(0.0, 1.0) * dw as f32;
            let y = ((p.y - dest.min.y) / dest.height()).clamp(0.0, 1.0) * dh as f32;
            egui::pos2(x, y)
        };
        let to_screen = |p: egui::Pos2| {
            egui::pos2(dest.min.x + p.x / dw as f32 * dest.width(), dest.min.y + p.y / dh as f32 * dest.height())
        };
        if resp.drag_started() {
            self.crop_drag_start = resp.interact_pointer_pos().map(to_img);
        }
        if resp.dragged() {
            if let (Some(a), Some(b)) = (self.crop_drag_start, resp.interact_pointer_pos().map(to_img)) {
                let r = egui::Rect::from_two_pos(a, b);
                if r.width() > 2.0 && r.height() > 2.0 {
                    self.crop = Some(r);
                }
            }
        }
        if let Some(r) = self.crop {
            let sr = egui::Rect::from_min_max(to_screen(r.min), to_screen(r.max));
            let shade = egui::Color32::from_black_alpha(150);
            painter.rect_filled(egui::Rect::from_min_max(dest.min, egui::pos2(dest.max.x, sr.min.y)), 0.0, shade);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(dest.min.x, sr.max.y), dest.max), 0.0, shade);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(dest.min.x, sr.min.y), egui::pos2(sr.min.x, sr.max.y)), 0.0, shade);
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(sr.max.x, sr.min.y), egui::pos2(dest.max.x, sr.max.y)), 0.0, shade);
            painter.rect_stroke(sr, 0.0, egui::Stroke::new(1.5, egui::Color32::from_rgb(240, 190, 80)), egui::StrokeKind::Middle);
            painter.text(
                sr.left_top() + egui::vec2(4.0, -4.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{:.0} × {:.0}", r.width(), r.height()),
                egui::FontId::proportional(13.0),
                egui::Color32::WHITE,
            );
        }
        let _ = ui;
    }
}

/// 이번 프레임의 마우스 휠 세로 이동량(Ctrl 누른 휠은 egui가 확대로 처리하므로 제외).
fn wheel_dy(ui: &egui::Ui) -> f32 {
    ui.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.command => Some(delta.y),
                _ => None,
            })
            .sum()
    })
}
