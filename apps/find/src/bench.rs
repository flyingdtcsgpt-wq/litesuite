//! 속도 재기. 평소 테스트에는 들어가지 않는다:
//!
//! ```text
//! cargo test --release -p lite-find --features bench bench -- --nocapture --test-threads 1
//! ```

use crate::index::{flag, Index, Meta, Parts, NONE};
use crate::scan::{build, Progress, ScanOpts};
use crate::search::{compile, search, sort, Kind, Opts, Scope, Sort, SortKey};
use std::time::{Duration, Instant};

/// 실제 PC와 비슷한 이름들로 만든 가짜 색인(항목 n개, 열에 하나는 폴더).
pub fn synthetic(n: usize) -> Index {
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut rnd = move |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let en = ["report", "final", "draft", "invoice", "photo", "backup", "project", "meeting", "notes", "budget", "summary", "data", "export", "screenshot", "setup", "readme", "index", "main", "config", "test", "module", "window", "system", "driver", "update", "cache", "temp", "library", "common", "service"];
    let ko = ["보고서", "최종", "초안", "회의록", "사진", "여행", "가족", "견적서", "계약서", "발표", "자료", "정리", "수정본", "제안서", "일정", "예산", "결과", "분석", "매뉴얼", "공지"];
    let ext = ["jpg", "JPG", "png", "txt", "pdf", "hwp", "docx", "xlsx", "mp4", "mp3", "zip", "dll", "exe", "js", "json", "html", "css", "py", "log", "dat", "ini", "xml", "h", "cpp", "rs"];
    let mut names = vec![0u8];
    let mut start = vec![1u32];
    let (mut parent, mut size, mut mtime, mut flags) = (vec![], vec![], vec![], vec![]);
    let mut dirs: Vec<u32> = vec![];
    let root = if cfg!(windows) { "C:\\" } else { "/" };
    for i in 0..n {
        let is_dir = i == 0 || rnd(10) == 0;
        let name = if i == 0 {
            root.to_string()
        } else if is_dir {
            match rnd(4) {
                0 => ko[rnd(ko.len())].to_string(),
                1 => format!("{} {}", ko[rnd(ko.len())], 2000 + rnd(26)),
                2 => format!("{}-{}", en[rnd(en.len())], en[rnd(en.len())]),
                _ => en[rnd(en.len())].to_string(),
            }
        } else {
            let e = ext[rnd(ext.len())];
            match rnd(8) {
                0 => format!("IMG_{:04}.{e}", rnd(10000)),
                1 => format!("{} {} {}.{e}", ko[rnd(ko.len())], ko[rnd(ko.len())], 2000 + rnd(26)),
                2 => format!("{}_{}.{e}", ko[rnd(ko.len())], en[rnd(en.len())]),
                3 => {
                    let (hi, lo) = (rnd(1 << 30) as u64, rnd(1 << 20) as u64);
                    format!("{:016x}.{e}", hi << 20 | lo)
                }
                4 => format!("{}.{e}", en[rnd(en.len())]),
                5 => format!("{}-{}-{}.{e}", en[rnd(en.len())], en[rnd(en.len())], rnd(1000)),
                6 => format!("{}{}.{e}", en[rnd(en.len())].to_uppercase(), rnd(100)),
                _ => format!("{}_{}_v{}.{e}", en[rnd(en.len())], en[rnd(en.len())], rnd(20)),
            }
        };
        names.extend_from_slice(name.as_bytes());
        names.push(0);
        start.push(names.len() as u32);
        // 최근에 만든 폴더일수록 자주 골라 깊이가 생기게 한다
        let near = 1 + rnd(2000);
        parent.push(if i == 0 { NONE } else { dirs[dirs.len() - 1 - rnd(dirs.len().min(near))] });
        size.push(if is_dir { 0 } else { (rnd(1 << 20) * (1 + rnd(64))) as u64 });
        mtime.push(1_500_000_000 + rnd(200_000_000) as u32);
        flags.push(if i == 0 { flag::DIR | flag::ROOT } else if is_dir { flag::DIR } else { 0 });
        if is_dir {
            dirs.push(i as u32);
        }
    }
    Index::from_parts(Parts { names, start, parent, size, mtime, flags, trash: vec![], meta: Meta::default() }).unwrap()
}

fn best(mut f: impl FnMut() -> usize) -> (usize, Duration) {
    let mut out = (0, Duration::MAX);
    for _ in 0..7 {
        let t = Instant::now();
        let n = f();
        out = (n, out.1.min(t.elapsed()));
    }
    out
}

fn ms(d: Duration) -> String {
    format!("{:7.2}ms", d.as_secs_f64() * 1000.0)
}

fn queries(ix: &Index) {
    let sep = std::path::MAIN_SEPARATOR;
    let list: Vec<(String, Opts)> = vec![
        ("".into(), Opts::default()),
        ("report".into(), Opts::default()),
        ("a".into(), Opts::default()),
        ("zzzqqq".into(), Opts::default()),
        ("보고서".into(), Opts::default()),
        ("보고서 최종 2024".into(), Opts::default()),
        ("ㅂㄱㅅ".into(), Opts::default()),
        ("report final pdf".into(), Opts::default()),
        ("hwp|pdf|docx".into(), Opts::default()),
        ("!report !a".into(), Opts::default()),
        ("*.hwp".into(), Opts::default()),
        ("img_00??.jpg".into(), Opts::default()),
        ("ext:jpg;png".into(), Opts::default()),
        ("size:>50mb".into(), Opts::default()),
        ("date:2020".into(), Opts::default()),
        ("".into(), Opts { kind: Kind::Image, ..Opts::default() }),
        ("".into(), Opts { scope: Scope::Dirs, ..Opts::default() }),
        (format!("보고서{sep}"), Opts::default()),
        (format!("사진{sep}여행{sep}"), Opts::default()),
        (format!("사진{sep} jpg"), Opts::default()),
        ("report".into(), Opts { path: true, ..Opts::default() }),
        ("Report".into(), Opts { case: true, ..Opts::default() }),
    ];
    for (q, o) in list {
        let parsed = crate::query::parse(&q, chrono::Local::now());
        // 준비(경로 조건의 기억 칸 만들기)까지 넣어 잰다
        let (n, t) = best(|| search(ix, &compile(ix, &parsed, &o), &|| false).unwrap().ids.len());
        let tag = match (o.path, o.case, o.kind != Kind::Any, o.scope != Scope::All) {
            (true, ..) => " [경로 포함]",
            (_, true, ..) => " [대소문자]",
            (_, _, true, _) => " [그림만]",
            (_, _, _, true) => " [폴더만]",
            _ => "",
        };
        println!("  {} {:>9}개  {q:?}{tag}", ms(t), n);
    }
    let all = search(ix, &compile(ix, &crate::query::parse("", chrono::Local::now()), &Opts::default()), &|| false).unwrap().ids;
    for key in [SortKey::Size, SortKey::Modified, SortKey::Path, SortKey::Name] {
        let mut ids = all.clone();
        let t = Instant::now();
        sort(ix, &mut ids, Sort { key, desc: true });
        println!("  {} 전체 {}개를 {key:?} 순으로 정렬", ms(t.elapsed()), ids.len());
    }
}

#[test]
fn bench_synthetic() {
    for n in [1_000_000usize, 3_000_000] {
        let t = Instant::now();
        let ix = synthetic(n);
        println!("\n가짜 색인 {n}개: 메모리 {}MB (만드는 데 {:.1}초), 코어 {}개", ix.memory() >> 20, t.elapsed().as_secs_f64(), suite_core::sys::cpu_count());
        queries(&ix);
        let file = std::env::temp_dir().join(format!("lite-find-bench-{}.bin", std::process::id()));
        let t = Instant::now();
        ix.save(&file).unwrap();
        let saved = t.elapsed();
        let t = Instant::now();
        let back = Index::load(&file).unwrap();
        println!("  저장 {} · 읽기 {} · 파일 {}MB", ms(saved), ms(t.elapsed()), std::fs::metadata(&file).unwrap().len() >> 20);
        assert_eq!(back.len(), ix.len());
        let _ = std::fs::remove_file(&file);
    }
}

#[test]
fn bench_real_disk() {
    let root = std::env::var("FIND_BENCH_ROOT").unwrap_or_else(|_| "/".into());
    for threads in [1usize, 0] {
        let t = Instant::now();
        let p = Progress::default();
        let ix = build(&ScanOpts { roots: vec![root.clone().into()], excludes: vec![], trash: false, bins: None, threads, gentle: false }, &p).unwrap();
        println!("\n{root} 색인(스레드 {}): 파일 {} · 폴더 {} · 못 읽은 폴더 {} · {:.2}초 · 메모리 {}MB", if threads == 0 { "자동".into() } else { threads.to_string() }, ix.meta.files, ix.meta.dirs, ix.meta.denied, t.elapsed().as_secs_f64(), ix.memory() >> 20);
        if threads == 0 {
            queries(&ix);
        }
    }
}
