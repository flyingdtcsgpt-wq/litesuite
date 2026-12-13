//! 메모 속 그림을 뒤에서 풀어 텍스처로 들고 있는 곳.
//!
//! 그림은 화면에 필요한 크기(긴 변 [`MAX_SIDE`])까지만 줄여 올린다. 사진 원본을 그대로 올리면 한 장에
//! 수십 MB가 든다. 푸는 일은 스레드 하나가 차례로 하고, 끝나면 창을 다시 그리게 한다.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use suite_ui::egui;

/// 텍스처의 긴 변 한도.
pub const MAX_SIDE: u32 = 1600;
/// 한 메모에서 동시에 들고 있는 그림 수 한도(넘으면 오래 안 쓴 것부터 버린다).
const MAX_KEPT: usize = 48;
/// 이만큼의 프레임마다 파일이 바뀌었는지 본다.
const RECHECK_FRAMES: u64 = 64;

pub enum Slot {
    Loading,
    Ready {
        texture: egui::TextureHandle,
        /// 원본 크기(화소)
        size: [u32; 2],
    },
    Failed(String),
}

struct Entry {
    slot: Slot,
    modified: Option<std::time::SystemTime>,
    last_used: u64,
}

type Done = (PathBuf, Result<(egui::TextureHandle, [u32; 2]), String>);

#[derive(Default)]
pub struct Images {
    entries: HashMap<PathBuf, Entry>,
    /// 파일 머리만 읽어 알아낸 크기(자리를 미리 잡아 두려고)
    dims: HashMap<PathBuf, Option<[u32; 2]>>,
    jobs: Option<Sender<(PathBuf, egui::Context)>>,
    done: Option<Receiver<Done>>,
    frame: u64,
}

impl Images {
    /// 프레임마다 한 번: 다 풀린 그림을 받아 넣는다.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let Some(done) = &self.done else { return };
        for (path, result) in done.try_iter() {
            if let Some(e) = self.entries.get_mut(&path) {
                e.slot = match result {
                    Ok((texture, size)) => Slot::Ready { texture, size },
                    Err(why) => Slot::Failed(why),
                };
            }
        }
        if self.entries.len() > MAX_KEPT {
            let mut used: Vec<u64> = self.entries.values().map(|e| e.last_used).collect();
            used.sort_unstable();
            let cut = used[used.len() - MAX_KEPT];
            self.entries.retain(|_, e| e.last_used >= cut);
        }
    }

    /// 그림의 상태. 처음 묻는 그림(또는 파일이 바뀐 그림)은 풀기 시작한다.
    pub fn get(&mut self, ctx: &egui::Context, path: &Path) -> &Slot {
        // 파일이 바뀌었는지는 가끔만 본다(프레임마다 디스크를 건드리지 않는다)
        let modified = match self.entries.get(path) {
            Some(e) if !self.frame.is_multiple_of(RECHECK_FRAMES) || matches!(e.slot, Slot::Loading) => e.modified,
            _ => std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        };
        let stale = self.entries.get(path).is_none_or(|e| e.modified != modified);
        if stale {
            self.dims.remove(path);
            let slot = if modified.is_none() {
                Slot::Failed("파일이 없습니다".to_string())
            } else {
                let jobs = self.jobs.get_or_insert_with(|| {
                    let (job_tx, job_rx) = std::sync::mpsc::channel::<(PathBuf, egui::Context)>();
                    let (done_tx, done_rx) = std::sync::mpsc::channel();
                    self.done = Some(done_rx);
                    std::thread::spawn(move || {
                        for (path, ctx) in job_rx {
                            let result = load(&ctx, &path).map_err(|e| format!("{e:#}"));
                            if done_tx.send((path, result)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    });
                    job_tx
                });
                let _ = jobs.send((path.to_path_buf(), ctx.clone()));
                Slot::Loading
            };
            self.entries.insert(path.to_path_buf(), Entry { slot, modified, last_used: self.frame });
        }
        let e = self.entries.get_mut(path).expect("방금 넣었다");
        e.last_used = self.frame;
        &e.slot
    }

    /// 다 풀린 그림의 원본 크기(아직이면 None). 풀기를 시작하지는 않는다.
    pub fn size_of(&self, path: &Path) -> Option<[u32; 2]> {
        match self.entries.get(path)?.slot {
            Slot::Ready { size, .. } => Some(size),
            _ => None,
        }
    }

    /// 그림 크기(화소). 아직 풀리지 않은 그림은 파일 머리만 읽어 알아낸다(그림마다 한 번).
    /// 글 사이에 그림 자리를 미리 잡아, 다 풀렸을 때 글이 밀리지 않게 하려는 것이다.
    pub fn dims(&mut self, path: &Path) -> Option<[u32; 2]> {
        if let Some(size) = self.size_of(path) {
            return Some(size);
        }
        *self.dims.entry(path.to_path_buf()).or_insert_with(|| image::image_dimensions(path).ok().map(|(w, h)| [w, h]))
    }

    /// 다른 메모로 넘어갈 때: 들고 있던 텍스처를 모두 놓는다.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dims.clear();
    }
}

fn load(ctx: &egui::Context, path: &Path) -> anyhow::Result<(egui::TextureHandle, [u32; 2])> {
    use anyhow::Context as _;
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    // 터무니없이 큰 그림에 메모리를 다 쓰지 않게 한다
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(768 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("그림을 읽지 못했습니다")?;
    let orientation = image::ImageDecoder::orientation(&mut decoder).unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).context("그림을 읽지 못했습니다")?;
    img.apply_orientation(orientation);
    let size = [img.width(), img.height()];
    if img.width().max(img.height()) > MAX_SIDE {
        img = img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    }
    let rgba = img.into_rgba8();
    let color = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
    let name = format!("note:{}", path.display());
    Ok((ctx.load_texture(name, color, egui::TextureOptions::LINEAR), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_decoded_in_the_background_and_shrunk() {
        let dir = std::env::temp_dir().join(format!("suite-note-images-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let big = dir.join("큰.png");
        image::RgbImage::from_pixel(4000, 1000, image::Rgb([10, 200, 10])).save(&big).unwrap();
        let broken = dir.join("깨짐.png");
        std::fs::write(&broken, b"not a png").unwrap();

        let ctx = egui::Context::default();
        let mut images = Images::default();
        let wait = |images: &mut Images, path: &Path| {
            for _ in 0..500 {
                images.begin_frame();
                if !matches!(images.get(&ctx, path), Slot::Loading) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("그림이 풀리지 않았다");
        };
        assert!(matches!(images.get(&ctx, &big), Slot::Loading));
        wait(&mut images, &big);
        match images.get(&ctx, &big) {
            Slot::Ready { texture, size } => {
                assert_eq!(*size, [4000, 1000]);
                assert_eq!(texture.resolution(), [1600, 400]);
            }
            _ => panic!("풀렸어야 한다"),
        }
        assert_eq!(images.size_of(&big), Some([4000, 1000]));
        wait(&mut images, &broken);
        assert!(matches!(images.get(&ctx, &broken), Slot::Failed(_)));
        assert!(matches!(images.get(&ctx, &dir.join("없음.png")), Slot::Failed(_)));

        // 파일이 바뀌면 다시 푼다
        std::thread::sleep(std::time::Duration::from_millis(20));
        image::RgbImage::from_pixel(30, 20, image::Rgb([0, 0, 0])).save(&big).unwrap();
        let _ = std::fs::File::options().write(true).open(&big).and_then(|f| f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)));
        assert_eq!(images.dims(&big), Some([4000, 1000]), "가끔만 확인하므로 아직은 예전 것");
        while !images.frame.is_multiple_of(RECHECK_FRAMES) {
            images.begin_frame();
        }
        assert!(matches!(images.get(&ctx, &big), Slot::Loading));
        assert_eq!(images.dims(&big), Some([30, 20]), "풀리기 전에도 파일 머리에서 크기를 안다");
        wait(&mut images, &big);
        assert_eq!(images.size_of(&big), Some([30, 20]));
        images.clear();
        assert_eq!(images.size_of(&big), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
