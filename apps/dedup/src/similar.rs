//! 비슷한 이미지 찾기: 차이 해시(dHash, 가로·세로 64비트씩)로 크기 변경·재압축·약한 보정에도 같은 사진을 묶는다.
//! 해시는 `local/dedup/imghash.json`에 (크기, 수정 시각)과 함께 저장해 두고 다시 찾을 때 쓴다.

use crate::scan::{FileInfo, Progress};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hash {
    pub rows: u64,
    pub cols: u64,
}

impl Hash {
    pub fn distance(&self, o: &Hash) -> u32 {
        (self.rows ^ o.rows).count_ones() + (self.cols ^ o.cols).count_ones()
    }
}

/// 회색조로 9×9로 줄여 이웃 칸 밝기 비교
pub fn dhash(img: &image::DynamicImage) -> Hash {
    let small = image::imageops::resize(&img.to_luma8(), 9, 9, image::imageops::FilterType::Triangle);
    let px = |x: u32, y: u32| small.get_pixel(x, y).0[0];
    let (mut rows, mut cols) = (0u64, 0u64);
    for y in 0..8 {
        for x in 0..8 {
            rows = (rows << 1) | (px(x, y) < px(x + 1, y)) as u64;
            cols = (cols << 1) | (px(x, y) < px(x, y + 1)) as u64;
        }
    }
    Hash { rows, cols }
}

#[derive(Clone, Debug)]
pub struct ImgInfo {
    pub file: FileInfo,
    pub width: u32,
    pub height: u32,
    pub hash: Hash,
}

impl ImgInfo {
    pub fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct CacheEntry {
    size: u64,
    mtime: u64,
    w: u32,
    h: u32,
    hash: Hash,
}

fn mtime_secs(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

fn cache_path() -> PathBuf {
    suite_core::paths::SuitePaths::get().local_dir().join("dedup").join("imghash.json")
}

fn hash_one(f: &FileInfo) -> Option<(u32, u32, Hash)> {
    let img = image::ImageReader::open(&f.path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    Some((img.width(), img.height(), dhash(&img)))
}

/// 이미지마다 해시를 구한다(캐시 사용). 읽지 못한 파일 수도 돌려준다.
pub fn hash_images(files: Vec<FileInfo>, p: &Progress) -> (Vec<ImgInfo>, usize) {
    let cache_file = cache_path();
    let cache: HashMap<String, CacheEntry> = suite_core::fsutil::read_json_or_default(&cache_file);
    p.bytes_total.store(files.len() as u64, Ordering::Relaxed);
    p.bytes_done.store(0, Ordering::Relaxed);
    // (파일, 읽었으면 (너비, 높이, 지문))
    type Hashed = (FileInfo, Option<(u32, u32, Hash)>);
    let results: Vec<Hashed> = files
        .into_par_iter()
        .map(|f| {
            if p.cancelled() {
                return (f, None);
            }
            let key = f.path.to_string_lossy().into_owned();
            let hit = cache.get(&key).filter(|c| c.size == f.size && c.mtime == mtime_secs(f.modified)).map(|c| (c.w, c.h, c.hash));
            let r = hit.or_else(|| hash_one(&f));
            p.bytes_done.fetch_add(1, Ordering::Relaxed);
            (f, r)
        })
        .collect();
    let mut failed = 0;
    let mut out = vec![];
    let mut new_cache = cache;
    for (f, r) in results {
        match r {
            Some((w, h, hash)) => {
                new_cache.insert(f.path.to_string_lossy().into_owned(), CacheEntry { size: f.size, mtime: mtime_secs(f.modified), w, h, hash });
                out.push(ImgInfo { file: f, width: w, height: h, hash });
            }
            None => failed += 1,
        }
    }
    if !p.cancelled() {
        // 없어진 파일은 캐시에서 뺀다
        new_cache.retain(|k, _| Path::new(k).exists());
        if let Some(dir) = cache_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = suite_core::fsutil::write_json(&cache_file, &new_cache);
    }
    (out, failed)
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// 거리가 `threshold`(0~128) 이하인 이미지끼리 묶는다. 묶음 안은 화소 수·파일 크기가 큰 순서.
pub fn group(images: Vec<ImgInfo>, threshold: u32) -> Vec<Vec<ImgInfo>> {
    let n = images.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let pairs: Vec<(usize, usize)> = (0..n)
        .into_par_iter()
        .flat_map_iter(|i| {
            let images = &images;
            ((i + 1)..n).filter(move |&j| images[i].hash.distance(&images[j].hash) <= threshold).map(move |j| (i, j))
        })
        .collect();
    for (i, j) in pairs {
        let (a, b) = (find(&mut parent, i), find(&mut parent, j));
        if a != b {
            parent[a.max(b)] = a.min(b);
        }
    }
    let mut groups: HashMap<usize, Vec<ImgInfo>> = HashMap::new();
    for (i, img) in images.into_iter().enumerate() {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(img);
    }
    let mut out: Vec<Vec<ImgInfo>> = groups.into_values().filter(|g| g.len() > 1).collect();
    for g in &mut out {
        g.sort_by(|a, b| b.pixels().cmp(&a.pixels()).then(b.file.size.cmp(&a.file.size)).then_with(|| a.file.path.cmp(&b.file.path)));
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].file.path.cmp(&b[0].file.path)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgb, RgbImage};

    fn picture(seed: u32) -> RgbImage {
        RgbImage::from_fn(400, 300, |x, y| {
            let v = ((x * (3 + seed) + y * (5 + seed * 2)) % 255) as u8;
            let blob = if (x as i32 - 120 - seed as i32 * 40).pow(2) + (y as i32 - 150).pow(2) < 6000 { 200 } else { 0 };
            Rgb([v / 2 + blob / 2, (y % 255) as u8 / 2 + blob / 3, (x % 200) as u8])
        })
    }

    #[test]
    fn similar_survives_resize_and_jpeg() {
        let d = std::env::temp_dir().join(format!("lite-dedup-sim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let a = picture(0);
        a.save(d.join("a.png")).unwrap();
        DynamicImage::ImageRgb8(a.clone()).resize(200, 150, image::imageops::FilterType::Lanczos3).to_rgb8().save(d.join("a_small.jpg")).unwrap();
        picture(3).save(d.join("b.png")).unwrap();
        std::fs::write(d.join("broken.jpg"), b"not an image").unwrap();
        crate::test_home();
        let p = Progress::default();
        let files = crate::scan::list_files(std::slice::from_ref(&d), &Default::default(), Some(suite_core::catalog::IMAGE_EXTS), &p);
        let (imgs, failed) = hash_images(files, &p);
        assert_eq!((imgs.len(), failed), (3, 1));
        let groups = group(imgs.clone(), 12);
        assert_eq!(groups.len(), 1, "{:?}", imgs.iter().map(|i| (i.file.path.clone(), i.hash)).collect::<Vec<_>>());
        assert_eq!(groups[0].len(), 2);
        assert!(groups[0][0].file.path.ends_with("a.png")); // 큰 쪽이 먼저
        assert!(cache_path().exists());
        // 두 번째는 캐시로
        let (imgs2, _) = hash_images(crate::scan::list_files(std::slice::from_ref(&d), &Default::default(), Some(suite_core::catalog::IMAGE_EXTS), &p), &p);
        assert_eq!(imgs2.len(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }
}
