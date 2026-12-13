//! `lite-view --raw-helper …`를 실제로 띄워 본다: 손으로 만든 작은 DNG를 읽고 현상한다.
//!
//! 뷰어는 RAW의 센서 자료를 이 방식(같은 실행 파일을 한 번 더 띄우기)으로만 해석하므로,
//! 프로세스를 띄우고 답을 주고받는 길 전체를 여기서 확인한다.
#![cfg(feature = "raw")]

use std::path::{Path, PathBuf};
use std::process::Command;

/// 압축하지 않은 16비트 베이어(RGGB) DNG 한 장을 만든다.
fn tiny_dng(w: u32, h: u32, orientation: u16, pixel: impl Fn(u32, u32) -> u16) -> Vec<u8> {
    const BYTE: u16 = 1;
    const ASCII: u16 = 2;
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    const RATIONAL: u16 = 5;
    const SRATIONAL: u16 = 10;
    let rational = |v: &[(i32, i32)]| v.iter().flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()].concat()).collect::<Vec<u8>>();
    let shorts = |v: &[u16]| v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
    let longs = |v: &[u32]| v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
    // XYZ → 카메라 색(여기서는 sRGB 원색을 쓰는 가상의 카메라)
    let matrix = [3.2406, -1.5372, -0.4986, -0.9689, 1.8758, 0.0415, 0.0557, -0.2040, 1.0570].map(|v: f64| ((v * 10000.0).round() as i32, 10000));
    // (꼬리표, 자료형, 개수, 값). 꼬리표 번호순이어야 한다. 자료 위치(273)는 아래에서 채운다
    let mut tags: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (254, LONG, 1, longs(&[0])),
        (256, LONG, 1, longs(&[w])),
        (257, LONG, 1, longs(&[h])),
        (258, SHORT, 1, shorts(&[16])),
        (259, SHORT, 1, shorts(&[1])),
        (262, SHORT, 1, shorts(&[32803])),
        (271, ASCII, 10, b"LiteSuite\0".to_vec()),
        (272, ASCII, 5, b"Test\0".to_vec()),
        (273, LONG, 1, longs(&[0])),
        (274, SHORT, 1, shorts(&[orientation])),
        (277, SHORT, 1, shorts(&[1])),
        (278, LONG, 1, longs(&[h])),
        (279, LONG, 1, longs(&[w * h * 2])),
        (33421, SHORT, 2, shorts(&[2, 2])),
        (33422, BYTE, 4, vec![0, 1, 1, 2]),
        (50706, BYTE, 4, vec![1, 4, 0, 0]),
        (50708, ASCII, 15, b"LiteSuite Test\0".to_vec()),
        (50714, SHORT, 1, shorts(&[0])),
        (50717, LONG, 1, longs(&[65535])),
        (50721, SRATIONAL, 9, rational(&matrix)),
        (50728, RATIONAL, 3, rational(&[(1, 1), (1, 1), (1, 1)])),
        (50778, SHORT, 1, shorts(&[21])),
    ];
    let ifd_len = 2 + tags.len() * 12 + 4;
    let mut extra_at = 8 + ifd_len;
    let mut extra: Vec<u8> = vec![];
    let mut place = |bytes: &[u8]| -> u32 {
        let at = extra_at + extra.len();
        extra.extend_from_slice(bytes);
        if extra.len() % 2 == 1 {
            extra.push(0);
        }
        at as u32
    };
    let mut entries: Vec<(u16, u16, u32, [u8; 4])> = vec![];
    for (tag, kind, count, value) in &tags {
        let mut field = [0u8; 4];
        if value.len() <= 4 {
            field[..value.len()].copy_from_slice(value);
        } else {
            field = place(value).to_le_bytes();
        }
        entries.push((*tag, *kind, *count, field));
    }
    extra_at += extra.len();
    tags.clear();
    let mut out = b"II*\0".to_vec();
    out.extend(8u32.to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, count, mut field) in entries {
        if tag == 273 {
            field = (extra_at as u32).to_le_bytes();
        }
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(field);
    }
    out.extend(0u32.to_le_bytes());
    out.extend(extra);
    for y in 0..h {
        for x in 0..w {
            out.extend(pixel(x, y).to_le_bytes());
        }
    }
    out
}

struct Answer {
    lines: Vec<String>,
    pixels: Option<(u32, u32, Vec<u8>)>,
}

impl Answer {
    fn value(&self, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| l.strip_prefix(key)?.strip_prefix('\t'))
    }
}

fn ask(mode: &str, file: &Path) -> Answer {
    let out = Command::new(env!("CARGO_BIN_EXE_lite-view")).arg("--raw-helper").arg(mode).arg(file).output().expect("lite-view 실행");
    let mut rest = &out.stdout[..];
    let mut lines = vec![];
    let mut pixels = None;
    while let Some(end) = rest.iter().position(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        if let Some(size) = line.strip_prefix("pixels\t") {
            let (w, h) = size.split_once('\t').unwrap();
            pixels = Some((w.parse().unwrap(), h.parse().unwrap(), rest.to_vec()));
            lines.push(line);
            break;
        }
        lines.push(line);
    }
    Answer { lines, pixels }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("view-raw-helper-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn a_dng_is_described_and_developed_by_the_helper_process() {
    // 왼쪽 절반은 밝은 빨강, 오른쪽 절반은 어두운 회색인 64×48 센서(RGGB)
    let (w, h) = (64u32, 48u32);
    let dng = tiny_dng(w, h, 6, |x, y| {
        let red_site = x % 2 == 0 && y % 2 == 0;
        if x < w / 2 {
            if red_site {
                60000
            } else {
                3000
            }
        } else {
            8000
        }
    });
    let file = temp("가로로 찍어 세운 사진.dng");
    std::fs::write(&file, dng).unwrap();

    let info = ask("info", &file);
    assert_eq!(info.lines.first().map(String::as_str), Some("LVRAW1"), "{:?}", info.lines);
    assert_eq!((info.value("width"), info.value("height"), info.value("orientation")), (Some("64"), Some("48"), Some("6")), "{:?}", info.lines);
    assert!(info.lines.contains(&"row\t제조사\tLiteSuite".to_string()) && info.lines.contains(&"row\t모델\tTest".to_string()), "{:?}", info.lines);
    assert_eq!(info.lines.last().map(String::as_str), Some("end"));
    assert!(info.pixels.is_none());

    // 현상: 방향(6 = 시계 방향 90°)까지 바로잡은 RGB가 온다
    let developed = ask("develop:4096", &file);
    let (pw, ph, px) = developed.pixels.expect("그림이 와야 한다");
    assert_eq!((pw, ph), (48, 64), "{:?}", developed.lines);
    assert_eq!(px.len(), 48 * 64 * 3);
    let at = |x: u32, y: u32| -> [u8; 3] {
        let i = ((y * pw + x) * 3) as usize;
        [px[i], px[i + 1], px[i + 2]]
    };
    // 센서의 왼쪽(빨강)은 돌린 뒤 위쪽, 오른쪽(회색)은 아래쪽이다.
    // 카메라 미리보기가 없는 파일이라 노출을 올려 준다: 어두운 회색(선형 0.12)이 밝은 회색이 된다
    let [r, g, b] = at(24, 10);
    assert!(r > 200 && g < 160 && b < 160 && r - g > 90, "빨강이어야 한다: {r} {g} {b}");
    let [r, g, b] = at(24, 54);
    assert!(r.abs_diff(g) < 12 && g.abs_diff(b) < 12 && (150..225).contains(&g), "밝은 회색이어야 한다: {r} {g} {b}");

    // 긴 변 제한
    let small = ask("develop:32", &file);
    let (pw, ph, px) = small.pixels.unwrap();
    assert_eq!((pw, ph, px.len()), (24, 32, 24 * 32 * 3));

    // RAW가 아닌 파일·없는 파일은 이유를 한 줄로 알린다(뷰어는 이때 카메라 미리보기만 쓴다)
    let bogus = temp("가짜.arw");
    std::fs::write(&bogus, b"this is not a raw file at all").unwrap();
    for file in [bogus, temp("없는 파일.nef")] {
        let failed = ask("info", &file);
        assert_eq!(failed.lines.first().map(String::as_str), Some("LVRAW1"));
        assert!(failed.value("error").is_some_and(|why| !why.is_empty()), "{:?}", failed.lines);
    }
    let _ = std::fs::remove_dir_all(temp("x").parent().unwrap());
}
