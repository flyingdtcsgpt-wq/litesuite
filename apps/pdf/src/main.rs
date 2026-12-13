#![cfg_attr(windows, windows_subsystem = "windows")]
//! lite-pdf — LiteSuite PDF 뷰어·툴킷.
//!
//! 사용법은 [`USAGE`] 하나로 관리한다(`lite-pdf --help`로 같은 글이 나온다).

mod annot;
mod annot_ui;
mod gui;
mod ops;
mod render;
mod shrink;
mod sign;

use anyhow::{bail, Context, Result};
use ops::Pick;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use suite_core::handoff::{self, LaunchArgs};

const USAGE: &str = "\
lite-pdf — LiteSuite PDF 뷰어·도구

  lite-pdf [a.pdf ...]                보기·편집 창(여러 개면 이어 붙여 연다)

창 없이(명령줄):
  lite-pdf merge   a.pdf b.pdf ... -o 합본.pdf
  lite-pdf img2pdf 그림... -o 앨범.pdf [--page a4|image] [--margin 10]
  lite-pdf split   a.pdf (--every N | --ranges \"1-3,5,8-\") [-o 폴더]
  lite-pdf extract a.pdf --pages \"1-3\" [-o 결과.pdf]
  lite-pdf delete  a.pdf --pages \"2,5\" [-o 결과.pdf]
  lite-pdf rotate  a.pdf --angle 90 [--pages \"1-2\"] [-o 결과.pdf]
  lite-pdf reorder a.pdf --order \"3,1,2\" [-o 결과.pdf]
  lite-pdf shrink  a.pdf [-o 결과.pdf] [--preset screen|normal|print|lossless] [--dpi 150] [--quality 75]
                   용량 줄이기: 사진·스캔 그림을 필요한 해상도로 줄여 다시 압축하고, 겹치는 내용을 합친다.
                   screen 110DPI · normal 150DPI(기본) · print 300DPI · lossless 화질 그대로(그림은 건드리지 않음)
  lite-pdf images  a.pdf [-o 폴더]                       들어 있는 그림 꺼내기
  lite-pdf render  a.pdf [-o 폴더] [--dpi 150] [--pages ..]   쪽을 PNG로(PDFium 엔진 필요)
  lite-pdf info    a.pdf

  --password 암호   열기 암호가 걸린 PDF. 결과는 암호 없이 저장된다
  -o 가 없으면 원본 옆에 이름을 붙여 저장한다(원본은 바뀌지 않는다)
";

fn main() {
    suite_core::help_if_asked("lite-pdf", USAGE);
    let args = LaunchArgs::from_env();
    if let Some(verb) = args.collect_verb.clone() {
        let Some(first) = args.positional.first() else { return };
        if let Ok(Some(files)) = handoff::collect(&verb, &PathBuf::from(first)) {
            gui::run(gui::Start::from_verb(&verb, files));
        }
        return;
    }
    let sub = args.positional.first().and_then(|s| s.to_str()).map(str::to_string);
    let rest: Vec<OsString> = args.positional.iter().skip(1).cloned().collect();
    let has_out = rest.iter().any(|a| a == "-o");
    match sub.as_deref() {
        Some("merge" | "img2pdf") if !has_out => {
            let mut files = LaunchArgs::parse(rest.clone()).files();
            if args.use_basket {
                files.extend(suite_core::basket::Basket::load().paths());
            }
            gui::run(gui::Start::from_verb(sub.as_deref().unwrap(), files));
        }
        Some(s @ ("merge" | "img2pdf" | "split" | "extract" | "delete" | "rotate" | "reorder" | "shrink" | "images" | "render" | "info")) => {
            suite_core::attach_console();
            if let Err(e) = cli(s, &rest) {
                eprintln!("오류: {e:#}");
                std::process::exit(1);
            }
        }
        _ => gui::run(gui::Start::Open(args.files())),
    }
}

struct Cli {
    files: Vec<PathBuf>,
    out: Option<PathBuf>,
    opts: std::collections::HashMap<String, String>,
}

fn parse(args: &[OsString]) -> Cli {
    let mut c = Cli { files: vec![], out: None, opts: Default::default() };
    let mut it = args.iter().map(|a| a.to_string_lossy().into_owned());
    while let Some(a) = it.next() {
        if a == "-o" {
            c.out = it.next().map(PathBuf::from);
        } else if let Some(k) = a.strip_prefix("--") {
            c.opts.insert(k.to_string(), it.next().unwrap_or_default());
        } else {
            c.files.push(PathBuf::from(a));
        }
    }
    c
}

fn sibling(input: &Path, suffix: &str) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    suite_core::fsutil::unique_path(&input.with_file_name(format!("{stem}{suffix}.pdf")))
}

fn cli(sub: &str, args: &[OsString]) -> Result<()> {
    let c = parse(args);
    let first = c.files.first().cloned();
    let need_first = || first.clone().context("입력 파일을 지정하세요");
    // 열기 암호(모든 명령에서 같게 쓴다. 암호가 걸린 문서를 암호 없이 열면 "암호로 보호된 PDF"라고 알린다)
    let pw = c.opts.get("password").map(String::as_str);
    match sub {
        "info" => {
            let f = need_first()?;
            let d = ops::load(&f, pw)?;
            println!("{}: {}쪽, PDF {}", f.display(), ops::page_count(&d), d.version);
        }
        "merge" => {
            let docs: Vec<lopdf::Document> = c.files.iter().map(|f| ops::load(f, pw)).collect::<Result<_>>()?;
            let picks: Vec<Pick> = docs.iter().enumerate().flat_map(|(i, d)| ops::all_picks(i, ops::page_count(d))).collect();
            let mut out = ops::compose(&docs.iter().collect::<Vec<_>>(), &picks)?;
            let path = c.out.context("-o 출력 파일을 지정하세요")?;
            ops::save(&mut out, &path)?;
            println!("{} ({}쪽)", path.display(), picks.len());
        }
        "img2pdf" => {
            let mut o = ops::ImgOptions::default();
            if c.opts.get("page").map(String::as_str) == Some("image") {
                o.page = ops::PageSize::Image;
            }
            if let Some(m) = c.opts.get("margin").and_then(|m| m.parse().ok()) {
                o.margin_mm = m;
            }
            let mut doc = ops::images_to_pdf(&c.files, &o)?;
            let path = c.out.context("-o 출력 파일을 지정하세요")?;
            ops::save(&mut doc, &path)?;
            println!("{} ({}쪽)", path.display(), c.files.len());
        }
        "split" => {
            let f = need_first()?;
            let d = ops::load(&f, pw)?;
            let total = ops::page_count(&d);
            let groups: Vec<Vec<u32>> = if let Some(n) = c.opts.get("every") {
                let n: u32 = n.parse().context("--every 숫자")?;
                (1..=total).collect::<Vec<_>>().chunks(n.max(1) as usize).map(|c| c.to_vec()).collect()
            } else if let Some(r) = c.opts.get("ranges") {
                r.split(',').map(|part| ops::parse_ranges(part, total)).collect::<Result<_>>()?
            } else {
                bail!("--every N 또는 --ranges 를 지정하세요");
            };
            let dir = c.out.unwrap_or_else(|| f.parent().unwrap_or(Path::new(".")).to_path_buf());
            std::fs::create_dir_all(&dir)?;
            let stem = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            for (i, g) in groups.iter().enumerate() {
                let picks: Vec<Pick> = g.iter().map(|&page| Pick::new(0, page, 0)).collect();
                let mut out = ops::compose(&[&d], &picks)?;
                let p = suite_core::fsutil::unique_path(&dir.join(format!("{stem}_{:02}.pdf", i + 1)));
                ops::save(&mut out, &p)?;
                println!("{}", p.display());
            }
        }
        "extract" | "delete" | "rotate" | "reorder" => {
            let f = need_first()?;
            let d = ops::load(&f, pw)?;
            let total = ops::page_count(&d);
            let picks: Vec<Pick> = match sub {
                "extract" => ops::parse_ranges(c.opts.get("pages").context("--pages")?, total)?
                    .into_iter().map(|page| Pick::new(0, page, 0)).collect(),
                "delete" => {
                    let del = ops::parse_ranges(c.opts.get("pages").context("--pages")?, total)?;
                    (1..=total).filter(|p| !del.contains(p)).map(|page| Pick::new(0, page, 0)).collect()
                }
                "rotate" => {
                    let angle: i64 = c.opts.get("angle").and_then(|a| a.parse().ok()).unwrap_or(90);
                    let sel = match c.opts.get("pages") {
                        Some(r) => ops::parse_ranges(r, total)?,
                        None => (1..=total).collect(),
                    };
                    (1..=total).map(|page| Pick::new(0, page, if sel.contains(&page) { angle } else { 0 })).collect()
                }
                _ => ops::parse_ranges(c.opts.get("order").context("--order")?, total)?
                    .into_iter().map(|page| Pick::new(0, page, 0)).collect(),
            };
            let mut out = ops::compose(&[&d], &picks)?;
            let path = c.out.unwrap_or_else(|| sibling(&f, &format!("_{sub}")));
            ops::save(&mut out, &path)?;
            println!("{} ({}쪽)", path.display(), picks.len());
        }
        "shrink" => {
            let f = need_first()?;
            let bytes = std::fs::read(&f).with_context(|| format!("읽기 실패: {}", f.display()))?;
            let doc = ops::load_bytes(&bytes, pw)?;
            let mut o = match c.opts.get("preset").map(String::as_str) {
                None | Some("normal") => shrink::Options::NORMAL,
                Some("screen") => shrink::Options::SCREEN,
                Some("print") => shrink::Options::PRINT,
                Some("lossless") => shrink::Options::LOSSLESS,
                Some(other) => bail!("알 수 없는 --preset: {other} (screen, normal, print, lossless 중 하나)"),
            };
            if let Some(d) = c.opts.get("dpi") {
                o.max_dpi = d.parse().context("--dpi 숫자")?;
            }
            if let Some(q) = c.opts.get("quality") {
                o.quality = q.parse::<u8>().context("--quality 0~100")?.min(100);
            }
            let (out, rep) = shrink::shrink(doc, bytes.len() as u64, &o, &shrink::Progress::default())?;
            match out {
                Some(b) => {
                    let path = c.out.unwrap_or_else(|| sibling(&f, "_작게"));
                    suite_core::fsutil::atomic_write(&path, &b)?;
                    println!("{}: {}", path.display(), rep.summary());
                }
                None => println!("{}: 더 줄일 수 없습니다(이미 충분히 작음). 저장하지 않았습니다.", f.display()),
            }
        }
        "images" => {
            let f = need_first()?;
            let d = ops::load(&f, pw)?;
            let dir = c.out.unwrap_or_else(|| f.with_extension(""));
            let stem = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let (saved, skipped) = ops::extract_images(&d, &dir, &stem)?;
            println!("{saved}개 저장, {skipped}개 건너뜀 → {}", dir.display());
        }
        "render" => {
            let f = need_first()?;
            let doc = render::open_bytes(std::fs::read(&f)?, pw)?;
            let total = doc.pages().len() as u32;
            let dpi: f32 = c.opts.get("dpi").and_then(|d| d.parse().ok()).unwrap_or(150.0);
            let pages = match c.opts.get("pages") {
                Some(r) => ops::parse_ranges(r, total)?,
                None => (1..=total).collect(),
            };
            let dir = c.out.unwrap_or_else(|| f.with_extension(""));
            std::fs::create_dir_all(&dir)?;
            let stem = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            for p in pages {
                let (w, _) = render::page_size(&doc, p - 1, 0).unwrap_or((595.0, 842.0));
                let img = render::render_page(&doc, p - 1, (w / 72.0 * dpi) as u32, 0)?;
                let out = dir.join(format!("{stem}_p{p:03}.png"));
                img.save(&out)?;
                println!("{}", out.display());
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}
