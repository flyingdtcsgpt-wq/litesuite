//! 가벼운 마크다운 미리보기(pulldown-cmark → egui 위젯).

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use egui::{self, RichText};

#[derive(Default)]
struct Style {
    strong: bool,
    emph: bool,
    strike: bool,
    code: bool,
    heading: Option<HeadingLevel>,
    link: Option<String>,
    quote: usize,
}

pub fn show(ui: &mut egui::Ui, text: &str, base_size: f32) {
    let _ = show_links(ui, text, base_size);
}

/// `[[문서 이름]]` 위키 링크를 `wiki:` 링크로 바꾼다.
pub fn wiki_to_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("[[") {
        let Some(j) = rest[i + 2..].find("]]") else { break };
        let name = &rest[i + 2..i + 2 + j];
        out.push_str(&rest[..i]);
        if name.contains('\n') || name.is_empty() {
            out.push_str(&rest[i..i + 4 + j]);
        } else {
            out.push_str(&format!("[{name}](<wiki:{name}>)"));
        }
        rest = &rest[i + 4 + j..];
    }
    out.push_str(rest);
    out
}

/// 미리보기를 그리고, 웹 주소가 아닌 링크(`wiki:이름`, 상대 경로)를 누르면 그 주소를 돌려준다.
pub fn show_links(ui: &mut egui::Ui, text: &str, base_size: f32) -> Option<String> {
    show_with(ui, text, base_size, &mut |_, _, _| false)
}

/// [`show_links`]와 같되, 그림(`![설명](주소)`)을 만나면 `image(ui, 주소, 설명)`을 부른다.
/// 그렸으면 true를 돌려준다. false면 설명만 글로 보인다.
pub fn show_with(ui: &mut egui::Ui, text: &str, base_size: f32, image: &mut dyn FnMut(&mut egui::Ui, &str, &str) -> bool) -> Option<String> {
    let clicked: std::cell::RefCell<Option<String>> = Default::default();
    let text = wiki_to_links(text);
    let text = text.as_str();
    let parser = Parser::new_ext(text, Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES);
    let mut st = Style::default();
    let mut line: Vec<(String, Style)> = vec![];
    let mut list_stack: Vec<Option<u64>> = vec![];
    let mut in_code_block = false;
    let mut code_buf = String::new();
    let mut pending_prefix = String::new();
    // 그림 안에 있는 동안: (주소, 지금까지 모은 설명)
    let mut picture: Option<(String, String)> = None;

    let flush = |ui: &mut egui::Ui, line: &mut Vec<(String, Style)>, prefix: &mut String, quote: usize| {
        if line.is_empty() && prefix.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if quote > 0 {
                ui.label(RichText::new("▌ ".repeat(quote)).color(egui::Color32::GRAY));
            }
            if !prefix.is_empty() {
                ui.label(RichText::new(prefix.as_str()).size(base_size));
            }
            for (t, s) in line.drain(..) {
                let size = match s.heading {
                    Some(HeadingLevel::H1) => base_size * 1.8,
                    Some(HeadingLevel::H2) => base_size * 1.5,
                    Some(HeadingLevel::H3) => base_size * 1.25,
                    Some(_) => base_size * 1.1,
                    None => base_size,
                };
                let mut rt = RichText::new(&t).size(size);
                if s.strong || s.heading.is_some() { rt = rt.strong(); }
                if s.emph { rt = rt.italics(); }
                if s.strike { rt = rt.strikethrough(); }
                if s.code { rt = rt.code(); }
                match &s.link {
                    Some(url) if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") => { ui.hyperlink_to(rt, url); }
                    Some(url) => {
                        if ui.link(rt).on_hover_text(url.trim_start_matches("wiki:")).clicked() {
                            *clicked.borrow_mut() = Some(url.clone());
                        }
                    }
                    None => { ui.label(rt); }
                }
            }
        });
        prefix.clear();
    };

    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => st.heading = Some(level),
                Tag::Strong => st.strong = true,
                Tag::Emphasis => st.emph = true,
                Tag::Strikethrough => st.strike = true,
                Tag::Link { dest_url, .. } => st.link = Some(dest_url.to_string()),
                Tag::Image { dest_url, .. } => picture = Some((dest_url.to_string(), String::new())),
                Tag::BlockQuote(_) => st.quote += 1,
                Tag::CodeBlock(_) => { in_code_block = true; code_buf.clear(); }
                Tag::List(start) => list_stack.push(start),
                Tag::Item => {
                    flush(ui, &mut line, &mut pending_prefix, st.quote);
                    let depth = list_stack.len().saturating_sub(1);
                    let marker = match list_stack.last_mut() {
                        Some(Some(n)) => { let m = format!("{n}. "); *n += 1; m }
                        _ => "• ".to_string(),
                    };
                    pending_prefix = format!("{}{marker}", "    ".repeat(depth));
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Heading(_) => { flush(ui, &mut line, &mut pending_prefix, st.quote); st.heading = None; ui.add_space(4.0); }
                TagEnd::Paragraph => { flush(ui, &mut line, &mut pending_prefix, st.quote); ui.add_space(4.0); }
                TagEnd::Strong => st.strong = false,
                TagEnd::Emphasis => st.emph = false,
                TagEnd::Strikethrough => st.strike = false,
                TagEnd::Link => st.link = None,
                TagEnd::Image => {
                    if let Some((url, alt)) = picture.take() {
                        flush(ui, &mut line, &mut pending_prefix, st.quote);
                        if !image(ui, &url, &alt) {
                            line.push((format!("🖼 {alt}"), Style { link: st.link.clone(), ..Default::default() }));
                        }
                    }
                }
                TagEnd::BlockQuote(_) => { flush(ui, &mut line, &mut pending_prefix, st.quote); st.quote = st.quote.saturating_sub(1); }
                TagEnd::CodeBlock => {
                    in_code_block = false;
                    egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(6.0).corner_radius(4.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(code_buf.trim_end()).monospace().size(base_size * 0.95));
                    });
                }
                TagEnd::Item => flush(ui, &mut line, &mut pending_prefix, st.quote),
                TagEnd::List(_) => { list_stack.pop(); ui.add_space(2.0); }
                TagEnd::TableCell => line.push((" │ ".into(), Style::default())),
                TagEnd::TableRow | TagEnd::TableHead => flush(ui, &mut line, &mut pending_prefix, st.quote),
                _ => {}
            },
            Event::Text(t) => {
                if let Some((_, alt)) = &mut picture {
                    alt.push_str(&t);
                } else if in_code_block {
                    code_buf.push_str(&t);
                } else {
                    line.push((t.to_string(), Style { strong: st.strong, emph: st.emph, strike: st.strike, code: false, heading: st.heading, link: st.link.clone(), quote: st.quote }));
                }
            }
            Event::Code(t) => line.push((t.to_string(), Style { code: true, ..Default::default() })),
            Event::TaskListMarker(done) => pending_prefix.push_str(if done { "☑ " } else { "☐ " }),
            Event::SoftBreak => line.push((" ".into(), Style::default())),
            Event::HardBreak => flush(ui, &mut line, &mut pending_prefix, st.quote),
            Event::Rule => { flush(ui, &mut line, &mut pending_prefix, st.quote); ui.separator(); }
            _ => {}
        }
    }
    flush(ui, &mut line, &mut pending_prefix, st.quote);
    clicked.into_inner()
}
