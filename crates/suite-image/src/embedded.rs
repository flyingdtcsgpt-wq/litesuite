//! 다른 파일 속에 들어 있는 JPEG 찾기.
//!
//! 카메라 RAW 파일은 거의 모두 카메라가 만든 JPEG 미리보기를 품고 있다(작은 것부터 원본 크기까지 여러 장).
//! 형식마다 그 위치를 적는 방법이 다르므로(TIFF 태그, 제조사 노트, 상자, 고정 머리말…) 구조를 따라가지 않고
//! 파일 전체에서 JPEG 시작 표시를 찾아 머리말이 멀쩡한 것만 고른다. 압축된 센서 자료 안에서 우연히 같은
//! 바이트가 나오는 일은 드물고, 나와도 머리말 검사(양자화 표 → 8비트 프레임)에서 걸러진다.

/// 파일 속 JPEG 한 장.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Embedded {
    /// JPEG이 시작하는 자리(끝은 디코더가 알아서 멈춘다)
    pub offset: usize,
    pub width: u32,
    pub height: u32,
}

impl Embedded {
    pub fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// 머리말을 이만큼까지만 읽는다(EXIF·색 프로필·미리보기의 미리보기가 앞에 붙어도 넉넉하다).
const HEADER_LIMIT: usize = 1 << 20;

/// `data` 안의 JPEG을 큰 것부터 돌려준다. 긴 변이 `min_side`보다 작은 것은 뺀다.
pub fn find_jpegs(data: &[u8], min_side: u32) -> Vec<Embedded> {
    let mut found: Vec<Embedded> = memchr::memmem::find_iter(data, b"\xFF\xD8\xFF")
        .filter_map(|offset| {
            let (width, height) = frame_size(&data[offset..])?;
            (width.max(height) >= min_side).then_some(Embedded { offset, width, height })
        })
        .collect();
    found.sort_by_key(|e| (std::cmp::Reverse(e.pixels()), e.offset));
    found
}

/// JPEG 머리말을 훑어 그림 크기를 얻는다. 화면에 띄울 수 있는 JPEG(8비트, 회색 또는 3색, 순차·점진식)만 인정한다.
///
/// 프레임 머리말만 보고 믿지 않고 화소 자료가 시작하는 곳(SOS)까지 표시들이 올바르게 이어지는지,
/// 그 사이에 양자화 표가 있었는지를 확인한다(표는 프레임 머리말 앞에도 뒤에도 올 수 있다).
fn frame_size(jpeg: &[u8]) -> Option<(u32, u32)> {
    let end = jpeg.len().min(HEADER_LIMIT);
    let mut p = 2;
    let mut tables = false;
    let mut size = None;
    while p + 4 <= end {
        if jpeg[p] != 0xFF {
            return None;
        }
        let marker = jpeg[p + 1];
        match marker {
            0xFF => {
                p += 1; // 채움 바이트
                continue;
            }
            0x01 => {
                p += 2; // 길이가 없는 표시
                continue;
            }
            // 화소 자료 앞에 다시 시작(D0~D7)·시작(D8)·끝(D9)이 나오면 JPEG이 아니다
            0x00 | 0xD0..=0xD9 => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([jpeg[p + 2], jpeg[p + 3]]) as usize;
        if len < 2 || p + 2 + len > jpeg.len() {
            return None;
        }
        match marker {
            0xDB => tables = true,
            // 기본·확장 순차, 점진식
            0xC0..=0xC2 => {
                if len < 8 || size.is_some() {
                    return None;
                }
                let s = &jpeg[p + 4..];
                let (precision, height, width, parts) = (s[0], u16::from_be_bytes([s[1], s[2]]), u16::from_be_bytes([s[3], s[4]]), s[5]);
                if precision != 8 || !(parts == 1 || parts == 3) || width < 16 || height < 16 || len != 8 + 3 * parts as usize {
                    return None;
                }
                size = Some((width as u32, height as u32));
            }
            // 무손실(C3)·산술 부호(C9~) 등은 RAW 센서 자료이거나 볼 수 없는 것이다
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xDA => return size.filter(|_| tables),
            _ => {}
        }
        p += 2 + len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, 90]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn finds_every_embedded_jpeg_largest_first() {
        let (small, big) = (jpeg(160, 120), jpeg(640, 424));
        let mut file = b"II*\0 fake raw header ".to_vec();
        let small_at = file.len();
        file.extend(&small);
        // 센서 자료처럼 보이는 잡음: JPEG 시작 표시가 우연히 들어 있다
        file.extend((0..50_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8));
        file.extend(b"\xFF\xD8\xFF\xC4\x00\x02\xFF\xC3\x00\x0E\x0E\x10\x00\x10\x00\x02"); // 무손실 JPEG(센서 자료)
        file.extend(b"\xFF\xD8\xFF\xFF\xFF\xFF\xFF\xFF");
        let big_at = file.len();
        file.extend(&big);
        file.extend(b"\xFF\xD8\xFF\xE0"); // 파일 끝에서 잘린 것

        let found = find_jpegs(&file, 32);
        assert_eq!(found, [Embedded { offset: big_at, width: 640, height: 424 }, Embedded { offset: small_at, width: 160, height: 120 }]);
        assert_eq!(find_jpegs(&file, 200).len(), 1);
        // 찾은 자리에서 파일 끝까지를 그대로 디코더에 주면 된다
        let img = image::load_from_memory_with_format(&file[big_at..], image::ImageFormat::Jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (640, 424));
        assert!(find_jpegs(b"no jpeg here", 1).is_empty());
        assert!(find_jpegs(&[], 1).is_empty());
    }
}
