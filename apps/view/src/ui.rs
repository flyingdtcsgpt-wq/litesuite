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
        self.poll_opening();
        self.keys(&ctx);

        // 현재 + 이웃 미리 읽기, 나머지는 메모리에서 뺀다
        if let Some(cur) = self.current().cloned() {
            let n = self.list.len();
            // 이웃은 미리 읽어 둔다. 단, 압축 파일의 처음↔끝을 넘는 이웃은 미리 읽지 않는다:
            // 앞에서부터 풀어야 하는 압축(솔리드)이라면 열자마자 끝까지 다 풀게 되기 때문이다.
            let neighbor = |i: usize, wraps: bool| Some(&self.list[i]).filter(|s| !(wraps && s.pack().is_some())).cloned();
            let next = neighbor((self.index + 1) % n, self.index + 1 == n);
            let prev = neighbor((self.index + n - 1) % n, self.index == 0);
            let wanted: Vec<&Src> = std::iter::once(&cur).chain(&next).chain(&prev).collect();
            self.loader.want(&wanted, &ctx, preview_side, max_side);

            // 다른 사진으로 넘어가면 앞 사진의 텍스처(확대했다면 원본 크기)를 바로 돌려준다
            if self.texture.as_ref().is_some_and(|t| t.src != cur) {
                self.texture = None;
            }
            if self.texture.is_none() {
                if let Some(d) = self.loader.get(&cur) {
                    let tex = ctx.load_texture("image", d.image.clone(), egui::TextureOptions::LINEAR);
                    self.texture = Some(Shown { src: cur.clone(), tex, full: d.is_full() });
                    let inside = cur.pack().map(|p| format!(" — {}", p.file_name())).unwrap_or_default();
                    let title = format!("{} ({}/{}){inside} — LiteSuite 이미지 뷰어", cur.name(), self.index + 1, n);
                    suite_ui::set_title(&ctx, &title);
                }
            }
            // 내용만 잠긴 압축 파일: 그림을 읽으려 할 때 암호를 묻는다(그만둔 압축 파일은 다시 묻지 않는다)
            if let (State::NeedPassword { wrong }, Some(pack)) = (self.loader.state(&cur), cur.pack()) {
                if self.prompt.is_none() && !self.declined.contains(&pack.id) {
                    self.prompt = Some(Prompt { target: PromptFor::Pack(pack.clone()), text: String::new(), wrong, focus: true });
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

        self.prompt_ui(&ctx);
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
                if ui.button("열기").on_hover_text("그림이나 압축 파일 열기").clicked() {
                    let packs = suite_core::catalog::PACK_EXTS;
                    let all: Vec<&str> = VIEWABLE_EXTS.iter().chain(packs).copied().collect();
                    let files = dialog::pick_files(&[
                        ("그림·압축 파일", &all),
                        ("그림", IMAGE_EXTS),
                        ("카메라 RAW", suite_core::catalog::RAW_EXTS),
                        ("포토샵·일러스트레이터", suite_core::catalog::DESIGN_EXTS),
                        ("압축 파일", packs),
                    ]);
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
                let in_pack = self.current().and_then(|c| c.pack()).cloned();
                ui.add_enabled_ui(edited, |ui| {
                    ui.menu_button("💾 저장", |ui| {
                        if ui.button("다른 이름으로 저장… (Ctrl+S)").clicked() { self.save_edit(&ctx, false); ui.close(); }
                        // 압축 파일 속 그림은 제자리에 덮어쓸 수 없다
                        if ui.add_enabled(in_pack.is_none(), egui::Button::new("원본 덮어쓰기 (Ctrl+Shift+S)")).clicked() { self.save_edit(&ctx, true); ui.close(); }
                    });
                });
                ui.separator();
                if let Some(pack) = &in_pack {
                    ui.menu_button("📦 압축 파일", |ui| {
                        if ui.button("이 그림 꺼내기… (E)").clicked() { self.extract_current(&ctx); ui.close(); }
                        if ui.button("이전 압축 파일 ( [ )").clicked() { self.go_pack(-1); ui.close(); }
                        if ui.button("다음 압축 파일 ( ] )").clicked() { self.go_pack(1); ui.close(); }
                        ui.separator();
                        if ui.button("압축 도구로 열기(전부 풀기 등)").clicked() {
                            let r = suite_core::handoff::send_files("zip", "view", std::slice::from_ref(&pack.path));
                            self.toast.show(&ctx, r.map(|_| "압축 도구로 열었습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                            ui.close();
                        }
                        ui.separator();
                        ui.weak("다른 도구로 보내려면 먼저 꺼내 주세요");
                    });
                } else {
                    let files: Vec<PathBuf> = self.current().and_then(|c| c.file().cloned()).into_iter().collect();
                    // 목록에 압축 속 그림이 섞여 있으면(여러 개를 함께 연 경우) 파일인 것만 보낸다.
                    // RAW·PSD·AI는 다른 도구가 읽지 못하므로 보통 그림만 보낸다(압축에는 그대로 담을 수 있다)
                    let all: Vec<PathBuf> = self.list.iter().filter(|s| s.kind() == Kind::Image).filter_map(|s| s.file().cloned()).collect();
                    let plain = self.current().is_none_or(|c| c.kind() == Kind::Image);
                    let targets: &[&str] = if plain { &["imgopt", "capture", "pdf:img2pdf", "zip:compress-gui"] } else { &["zip:compress-gui"] };
                    ui.menu_button("📤 보내기", |ui| {
                        if let Some(msg) = suite_ui::send_to_menu(ui, "view", &files, targets) {
                            self.toast.show(&ctx, msg);
                        }
                        if !plain {
                            ui.weak("RAW·PSD·AI는 먼저 JPG·PNG로 저장하면\n다른 도구로 보낼 수 있습니다");
                        }
                        ui.separator();
                        if ui.button(format!("폴더의 이미지 전체({}장)를 PDF로", all.len())).clicked() {
                            let r = suite_core::handoff::send_files_with("pdf", "img2pdf", "view", &all);
                            self.toast.show(&ctx, r.map(|_| "보냈습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                            ui.close();
                        }
                        if ui.button(format!("폴더의 이미지 전체({}장)를 최적화로", all.len())).clicked() {
                            let r = suite_core::handoff::send_files("imgopt", "view", &all);
                            self.toast.show(&ctx, r.map(|_| "보냈습니다".to_string()).unwrap_or_else(|e| format!("{e:#}")));
                            ui.close();
                        }
                    });
                }
                if ui.selectable_label(self.settings.show_info, "ℹ 정보").on_hover_text("I").clicked() {
                    self.settings.show_info = !self.settings.show_info;
                }
                ui.menu_button("⚙", |ui| {
                    ui.checkbox(&mut self.settings.wheel_navigates, "휠로 이전/다음 (Ctrl+휠 = 확대)");
                    ui.checkbox(&mut self.settings.dark_background, "어두운 배경");
                    if ui
                        .checkbox(&mut self.settings.raw_develop, "RAW: 확대하면 원본을 현상")
                        .on_hover_text("카메라가 넣어 둔 미리보기가 원본보다 작은 RAW 파일을 크게 확대하면\n센서 자료를 직접 현상해서 보여 줍니다(몇 초 걸리고, 색이 카메라 미리보기와 조금 다를 수 있습니다).\n끄면 언제나 카메라 미리보기만 봅니다.")
                        .changed()
                    {
                        self.loader.set_options(loader::Options { raw_develop: self.settings.raw_develop });
                        self.texture = None;
                        let _ = settings::save("view", &self.settings);
                    }
                    if ui.button("현재 파일 위치 열기").clicked() {
                        if let Some(c) = self.current() { suite_ui::reveal(c.real_file()); }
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
                    ui.weak("그림이나 압축 파일을 끌어다 놓거나 [열기]를 누르세요");
                    return;
                };
                if cur.pack().is_some() {
                    ui.weak(format!("📦 {} ›", cur.place()));
                }
                ui.label(cur.name());
                ui.weak(format!("{}/{}", self.index + 1, self.list.len()));
                if let Some(d) = self.loader.get(cur) {
                    ui.separator();
                    ui.weak(format!("{} × {}", d.orig_w, d.orig_h));
                    ui.weak(fsutil::human_size(d.file_size));
                    ui.weak(&d.format);
                    if let Some(note) = &d.note {
                        ui.weak("ⓘ").on_hover_text(note);
                    }
                }
                if self.loader.full_pending(cur) {
                    ui.separator();
                    ui.spinner();
                    ui.weak(if cur.kind() == Kind::Raw { "RAW 현상 중…" } else { "원본 해상도 준비 중…" });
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
                ui.add(egui::Label::new(cur.name()).wrap());
                ui.end_row();
                ui.weak(if cur.pack().is_some() { "압축 파일" } else { "폴더" });
                ui.add(egui::Label::new(cur.place()).wrap());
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
            if let Some(note) = self.loader.get(&cur).and_then(|d| d.note.clone()) {
                ui.separator();
                ui.add(egui::Label::new(egui::RichText::new(note).weak()).wrap());
            }
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);

        if let Some(op) = &self.opening {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, format!("{} 여는 중…", op.name), egui::FontId::proportional(16.0), egui::Color32::GRAY);
            return;
        }
        let Some(cur) = self.current().cloned() else {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "그림이나 압축 파일을 끌어다 놓으세요", egui::FontId::proportional(20.0), egui::Color32::GRAY);
            return;
        };
        let decoded = match self.loader.state(&cur) {
            State::Ready(d) => d,
            State::Failed(e) => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, format!("열 수 없습니다\n{e}"), egui::FontId::proportional(16.0), egui::Color32::LIGHT_RED);
                self.wheel_nav(ui, &resp);
                return;
            }
            State::NeedPassword { wrong } => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "암호로 잠긴 압축 파일입니다\n여기를 누르면 암호를 입력합니다", egui::FontId::proportional(16.0), egui::Color32::GRAY);
                if resp.clicked() {
                    if let Some(pack) = cur.pack() {
                        self.declined.remove(&pack.id);
                        self.prompt = Some(Prompt { target: PromptFor::Pack(pack.clone()), text: String::new(), wrong, focus: true });
                    }
                }
                self.wheel_nav(ui, &resp);
                return;
            }
            State::Loading | State::None => {
                // 앞에서부터 풀어야 하는 압축(솔리드 7z·RAR, tar.gz)에서 멀리 건너뛰면 그 앞을 다 풀어야 한다
                let far = cur.pack().and_then(|p| p.reader.progress());
                let text = match far {
                    Some(f) => format!("압축을 앞에서부터 푸는 중… {:.0}%", f * 100.0),
                    None => "읽는 중…".to_string(),
                };
                // 미리보기가 없는 RAW는 현상하느라 몇 초 걸린다
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(16.0), egui::Color32::GRAY);
                if cur.pack().is_some() {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
                }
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
            if let Some((img, why)) = self.loader.take_full(&cur) {
                let tex = ui.ctx().load_texture("image-full", img, egui::TextureOptions::LINEAR);
                self.texture = Some(Shown { src: cur.clone(), tex, full: true });
                if let Some(why) = why {
                    self.toast.show(ui.ctx(), why);
                }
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

    /// 압축 파일 암호를 묻는 창.
    fn prompt_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.prompt else { return };
        let name = match &p.target {
            PromptFor::Open { path, .. } => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            PromptFor::Pack(pack) => pack.file_name(),
        };
        let (mut submit, mut cancel) = (false, false);
        egui::Window::new("압축 파일 암호").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(&name);
            if p.wrong {
                ui.colored_label(egui::Color32::LIGHT_RED, "암호가 올바르지 않습니다. 다시 입력하세요.");
            } else {
                ui.weak("암호로 잠겨 있습니다.");
            }
            let edit = ui.add(egui::TextEdit::singleline(&mut p.text).password(true).desired_width(260.0).hint_text("암호"));
            if std::mem::take(&mut p.focus) {
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            ui.horizontal(|ui| {
                submit |= ui.add_enabled(!p.text.is_empty(), egui::Button::new("확인")).clicked();
                cancel |= ui.button("취소").clicked();
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if !(submit && !p.text.is_empty()) && !cancel {
            return;
        }
        let Some(p) = self.prompt.take() else { return };
        match p.target {
            PromptFor::Open { opened, path } => {
                if cancel {
                    // 잠긴 것은 빼고 나머지만 연다
                    self.apply_opened(opened, None);
                } else {
                    self.passwords.insert(path, p.text);
                    self.open_in_background(opened.inputs, None);
                }
            }
            PromptFor::Pack(pack) => {
                if cancel {
                    self.declined.insert(pack.id);
                } else {
                    self.passwords.insert(pack.path.clone(), p.text.clone());
                    pack.reader.set_password(Some(p.text));
                    self.loader.retry_pack(pack.id);
                }
            }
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
