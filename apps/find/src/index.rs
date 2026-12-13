//! 메모리 색인.
//!
//! 항목(파일·폴더) 하나에 21바이트 + 이름. 이름은 전부 한 덩어리(`\0이름\0이름\0…`)에 이어 붙여 두고,
//! 검색은 그 덩어리를 통째로 훑는다(항목마다 문자열을 따로 만들지 않는다).
//!
//! - 항목은 **이름순으로 저장**한다. 그래서 찾은 결과는 번호순이 곧 이름순이다(다시 정렬하지 않는다).
//! - 경로는 저장하지 않는다. 부모 번호를 따라 올라가며 그때그때 만든다(화면에 보이는 줄만).
//! - 휴지통 항목은 "원래 있던 폴더"를 이름으로 가진 자리 표시 항목 밑에 달린다. 그래서 경로를 만들면
//!   지우기 전 경로가 나온다. 지금 실제로 들어 있는 곳은 [`TrashItem`]에 따로 적는다.
//! - 디스크에 그대로 내려 두었다가([`Index::save`]) 다음 실행 때 읽어([`Index::load`]) 바로 검색한다.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 부모가 없다(뿌리).
pub const NONE: u32 = u32::MAX;
/// 이 OS의 경로 구분자(한 바이트).
pub const SEP: u8 = std::path::MAIN_SEPARATOR as u8;

pub mod flag {
    /// 폴더
    pub const DIR: u8 = 1;
    /// 바로 가기 링크·정션(따라 들어가지 않는다)
    pub const LINK: u8 = 2;
    pub const HIDDEN: u8 = 4;
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const SYSTEM: u8 = 8;
    /// 휴지통 안에 있다
    pub const TRASH: u8 = 16;
    /// 결과에 나오지 않는 자리 표시(휴지통 항목이 원래 있던 폴더)
    pub const HOLDER: u8 = 32;
    /// 색인의 뿌리(드라이브나 고른 폴더). 이름이 전체 경로다.
    pub const ROOT: u8 = 64;
}

/// 휴지통에 들어 있는 것 하나(지운 단위). 지운 폴더 안의 파일들은 이 항목의 자손이다.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrashItem {
    pub entry: u32,
    /// 지금 들어 있는 곳(Windows: `$R…`, 그 외: `Trash/files/…`)
    pub real: PathBuf,
    /// 되살리면 지울 기록(Windows: `$I…`, 그 외: `Trash/info/….trashinfo`)
    pub info: PathBuf,
    /// 지운 때(유닉스 초). 모르면 0.
    pub deleted: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    /// 색인을 만든 때(유닉스 초)
    pub built: i64,
    /// 만드는 데 걸린 시간
    pub took_ms: u64,
    pub roots: Vec<String>,
    pub device: String,
    pub files: u64,
    pub dirs: u64,
    pub trashed: u64,
    /// 권한이 없어 읽지 못한 폴더 수
    pub denied: u64,
    /// 너무 많아 다 담지 못했다
    pub truncated: bool,
    /// 어떻게 읽었는지("walk": 폴더를 하나씩 읽었다. 지금은 이것뿐이고, 비어 있으면 옛 형식이라 새로 만든다)
    pub source: String,
    /// 만들 때 휴지통들의 모습([`crate::trash::signature`]). 지금 값과 다르면 그사이 지우거나 되살린 것이 있다.
    pub trash_sig: u64,
}

pub struct Index {
    names: Vec<u8>,
    start: Vec<u32>,
    parent: Vec<u32>,
    size: Vec<u64>,
    mtime: Vec<u32>,
    flags: Vec<u8>,
    trash: Vec<TrashItem>,
    pub meta: Meta,
    chunks: Vec<(u32, u32)>,
    ranks: OnceLock<Vec<u32>>,
}

/// 색인을 이루는 배열들(만드는 쪽과 읽는 쪽이 같은 검사를 거치게 한다).
pub struct Parts {
    /// `\0이름0\0이름1\0…이름n-1\0`
    pub names: Vec<u8>,
    /// 항목 수 + 1개. `start[i]`가 i번째 이름의 시작, `start[i+1] - 1`이 끝(그 자리는 `\0`).
    pub start: Vec<u32>,
    pub parent: Vec<u32>,
    pub size: Vec<u64>,
    pub mtime: Vec<u32>,
    pub flags: Vec<u8>,
    pub trash: Vec<TrashItem>,
    pub meta: Meta,
}

const MAGIC: &[u8; 8] = b"LSFIND1\n";

#[derive(Serialize, Deserialize)]
struct Header {
    n: u64,
    names_len: u64,
    trash_len: u64,
    sep: u8,
    meta: Meta,
}

impl Index {
    pub fn empty() -> Index {
        Index::from_parts(Parts { names: vec![0], start: vec![1], parent: vec![], size: vec![], mtime: vec![], flags: vec![], trash: vec![], meta: Meta::default() }).unwrap()
    }

    /// 배열들이 서로 맞는지 모두 확인하고 색인으로 만든다. 깨진 저장 파일도 여기서 걸러진다
    /// (통과했으면 이후의 색인 접근은 범위를 벗어나지 않고, 부모를 따라 올라가면 반드시 끝난다).
    pub fn from_parts(p: Parts) -> Result<Index> {
        let n = p.flags.len();
        ensure!(n < NONE as usize, "항목이 너무 많습니다");
        ensure!(p.parent.len() == n && p.size.len() == n && p.mtime.len() == n && p.start.len() == n + 1, "배열 길이가 맞지 않습니다");
        ensure!(p.names.len() <= u32::MAX as usize && p.names.first() == Some(&0), "이름 덩어리가 올바르지 않습니다");
        ensure!(p.start[0] == 1 && p.start[n] as usize == p.names.len(), "이름 위치가 올바르지 않습니다");
        for i in 0..n {
            let (a, b) = (p.start[i], p.start[i + 1]);
            ensure!(a < b && b as usize <= p.names.len() && p.names[b as usize - 1] == 0, "이름 위치가 올바르지 않습니다");
        }
        // 이름 안에는 \0이 없다: \0은 맨 앞 하나 + 이름마다 끝에 하나
        ensure!(memchr::memchr_iter(0, &p.names).count() == n + 1, "이름 덩어리가 올바르지 않습니다");
        for (i, &par) in p.parent.iter().enumerate() {
            ensure!(par == NONE || ((par as usize) < n && par as usize != i && p.flags[par as usize] & flag::DIR != 0), "부모 번호가 올바르지 않습니다");
        }
        // 부모를 따라가면 뿌리에 닿는다(돌고 도는 고리가 없다)
        let mut seen = vec![0u32; n];
        for i in 0..n {
            let mark = i as u32 + 1;
            let mut e = i as u32;
            while e != NONE && seen[e as usize] == 0 {
                seen[e as usize] = mark;
                e = p.parent[e as usize];
            }
            ensure!(e == NONE || seen[e as usize] != mark, "부모 고리가 있습니다");
        }
        for w in p.trash.windows(2) {
            ensure!(w[0].entry < w[1].entry, "휴지통 표가 올바르지 않습니다");
        }
        for t in &p.trash {
            ensure!((t.entry as usize) < n && p.flags[t.entry as usize] & flag::TRASH != 0, "휴지통 표가 올바르지 않습니다");
        }
        let chunks = make_chunks(&p.start);
        Ok(Index { names: p.names, start: p.start, parent: p.parent, size: p.size, mtime: p.mtime, flags: p.flags, trash: p.trash, meta: p.meta, chunks, ranks: OnceLock::new() })
    }

    pub fn len(&self) -> usize {
        self.flags.len()
    }

    /// 이름(바이트). Windows에서는 항상 UTF-8, 그 외에서는 파일 시스템이 준 그대로.
    #[inline]
    pub fn name(&self, i: u32) -> &[u8] {
        &self.names[self.start[i as usize] as usize..self.start[i as usize + 1] as usize - 1]
    }

    pub fn name_str(&self, i: u32) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(self.name(i))
    }

    #[inline]
    pub fn parent(&self, i: u32) -> u32 {
        self.parent[i as usize]
    }

    /// 파일 크기. 폴더는 안에 든 파일 크기의 합.
    #[inline]
    pub fn size(&self, i: u32) -> u64 {
        self.size[i as usize]
    }

    /// 수정한 때(유닉스 초). 모르면 0.
    #[inline]
    pub fn mtime(&self, i: u32) -> u32 {
        self.mtime[i as usize]
    }

    #[inline]
    pub fn flags(&self, i: u32) -> u8 {
        self.flags[i as usize]
    }

    #[inline]
    pub fn is_dir(&self, i: u32) -> bool {
        self.flags[i as usize] & flag::DIR != 0
    }

    /// 이름 덩어리 전체(검색용).
    pub(crate) fn names(&self) -> &[u8] {
        &self.names
    }

    pub(crate) fn starts(&self) -> &[u32] {
        &self.start
    }

    /// 검색을 나눠 돌릴 구간들(항목 번호 범위). 구간 하나가 이름 128KB쯤이다.
    pub(crate) fn chunks(&self) -> &[(u32, u32)] {
        &self.chunks
    }

    #[cfg(test)]
    pub fn trash_items(&self) -> &[TrashItem] {
        &self.trash
    }

    /// 전체 경로(휴지통 항목은 지우기 전 경로)를 `out`에 쓴다.
    pub fn path_bytes(&self, i: u32, out: &mut Vec<u8>) {
        out.clear();
        // 길이를 먼저 세고 뒤에서부터 채운다(중간 버퍼 없이)
        let mut len = 0usize;
        let mut top = i;
        let mut e = i;
        while e != NONE {
            len += self.name(e).len() + 1;
            top = e;
            e = self.parent[e as usize];
        }
        len -= 1;
        // 뿌리 이름이 구분자로 끝나면(C:\, /) 그 뒤에는 구분자를 더 넣지 않는다
        let glued = top != i && self.name(top).last() == Some(&SEP);
        if glued {
            len -= 1;
        }
        out.resize(len, 0);
        let mut pos = len;
        let mut e = i;
        while e != NONE {
            let name = self.name(e);
            pos -= name.len();
            out[pos..pos + name.len()].copy_from_slice(name);
            e = self.parent[e as usize];
            if e != NONE && !(glued && e == top) {
                pos -= 1;
                out[pos] = SEP;
            }
        }
        debug_assert_eq!(pos, 0);
    }

    /// 들어 있는 폴더의 경로(뿌리는 빈 글).
    pub fn dir_bytes(&self, i: u32, out: &mut Vec<u8>) {
        match self.parent[i as usize] {
            NONE => out.clear(),
            p => self.path_bytes(p, out),
        }
    }

    /// 전체 경로(휴지통 항목은 지우기 전 경로).
    pub fn path(&self, i: u32) -> PathBuf {
        let mut b = vec![];
        self.path_bytes(i, &mut b);
        bytes_to_path(&b)
    }

    /// 이 항목이 속한 휴지통 항목(자기 자신이거나 지운 폴더)과, 그 폴더 안에서의 상대 경로.
    pub fn trash_of(&self, i: u32) -> Option<(&TrashItem, PathBuf)> {
        if self.flags[i as usize] & flag::TRASH == 0 {
            return None;
        }
        let mut below: Vec<u32> = vec![];
        let mut e = i;
        while e != NONE {
            if let Ok(k) = self.trash.binary_search_by_key(&e, |t| t.entry) {
                let mut rel = PathBuf::new();
                for &b in below.iter().rev() {
                    rel.push(bytes_to_path(self.name(b)));
                }
                return Some((&self.trash[k], rel));
            }
            below.push(e);
            e = self.parent[e as usize];
        }
        None
    }

    /// 지금 실제로 들어 있는 곳. 휴지통 항목이면 휴지통 속 경로, 아니면 [`Index::path`]와 같다.
    pub fn real_path(&self, i: u32) -> PathBuf {
        match self.trash_of(i) {
            Some((t, rel)) if rel.as_os_str().is_empty() => t.real.clone(),
            Some((t, rel)) => t.real.join(rel),
            None => self.path(i),
        }
    }

    /// 지운 때(유닉스 초). 휴지통 항목이 아니거나 모르면 0.
    pub fn deleted(&self, i: u32) -> i64 {
        self.trash_of(i).map(|(t, _)| t.deleted).unwrap_or(0)
    }

    /// 경로 순서에서의 차례(폴더를 위에서부터, 폴더 안은 이름순으로 훑을 때 몇 번째인지).
    /// "위치" 열로 정렬할 때 쓴다. 처음 부를 때 한 번 계산한다.
    pub fn ranks(&self) -> &[u32] {
        self.ranks.get_or_init(|| {
            let n = self.len();
            let slot = |p: u32| if p == NONE { n } else { p as usize };
            let mut head = vec![0u32; n + 2];
            for &p in &self.parent {
                head[slot(p) + 1] += 1;
            }
            for k in 0..=n {
                head[k + 1] += head[k];
            }
            let mut fill = head[..=n].to_vec();
            let mut kids = vec![0u32; n];
            for (i, &p) in self.parent.iter().enumerate() {
                let k = slot(p);
                kids[fill[k] as usize] = i as u32;
                fill[k] += 1;
            }
            drop(fill);
            let mut rank = vec![0u32; n];
            let mut next = 0u32;
            let mut stack = vec![(head[n], head[n + 1])];
            while let Some((cur, end)) = stack.last_mut() {
                if cur == end {
                    stack.pop();
                    continue;
                }
                let e = kids[*cur as usize] as usize;
                *cur += 1;
                rank[e] = next;
                next += 1;
                if head[e] != head[e + 1] {
                    stack.push((head[e], head[e + 1]));
                }
            }
            rank
        })
    }

    /// 메모리에 차지하는 양(어림).
    pub fn memory(&self) -> u64 {
        (self.names.len() + self.len() * 21 + self.ranks.get().map_or(0, |r| r.len() * 4)) as u64
    }

    // ───────── 저장·읽기 ─────────

    /// 색인을 파일로 내려 둔다(임시 파일에 쓴 뒤 바꿔치기).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut trash = vec![];
        for t in &self.trash {
            trash.extend_from_slice(&t.entry.to_le_bytes());
            trash.extend_from_slice(&t.deleted.to_le_bytes());
            for p in [&t.real, &t.info] {
                let b = path_to_bytes(p);
                trash.extend_from_slice(&(b.len() as u32).to_le_bytes());
                trash.extend_from_slice(&b);
            }
        }
        let header = serde_json::to_vec(&Header { n: self.len() as u64, names_len: self.names.len() as u64, trash_len: trash.len() as u64, sep: SEP, meta: self.meta.clone() })?;
        let tmp = suite_core::fsutil::tmp_sibling(path);
        let write = || -> Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            let mut hash = blake3::Hasher::new();
            f.write_all(MAGIC)?;
            f.write_all(&(header.len() as u32).to_le_bytes())?;
            f.write_all(&header)?;
            hash.update(&header);
            let mut put = |bytes: &[u8]| -> Result<()> {
                hash.update(bytes);
                f.write_all(bytes)?;
                Ok(())
            };
            put(&self.names)?;
            let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);
            macro_rules! put_ints {
                ($v:expr) => {
                    for block in $v.chunks(8192) {
                        buf.clear();
                        for x in block {
                            buf.extend_from_slice(&x.to_le_bytes());
                        }
                        put(&buf)?;
                    }
                };
            }
            put_ints!(self.start);
            put_ints!(self.parent);
            put_ints!(self.size);
            put_ints!(self.mtime);
            put(&self.flags)?;
            put(&trash)?;
            f.write_all(hash.finalize().as_bytes())?;
            f.flush()?;
            Ok(())
        };
        if let Err(e) = write() {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("색인 저장 실패: {}", path.display()));
        }
        suite_core::fsutil::replace_file(&tmp, path)
    }

    /// 내려 둔 색인을 읽는다. 조금이라도 이상하면 오류(호출한 쪽이 새로 만든다).
    pub fn load(path: &Path) -> Result<Index> {
        let mut f = std::fs::File::open(path)?;
        let file_len = f.metadata()?.len();
        let mut head = [0u8; 12];
        f.read_exact(&mut head)?;
        ensure!(&head[..8] == MAGIC, "색인 파일이 아닙니다");
        let header_len = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
        ensure!(header_len < 1 << 20 && 12 + header_len <= file_len, "색인 파일이 깨졌습니다");
        let mut header = vec![0u8; header_len as usize];
        f.read_exact(&mut header)?;
        let mut hash = blake3::Hasher::new();
        hash.update(&header);
        let h: Header = serde_json::from_slice(&header).context("색인 머리말")?;
        ensure!(h.sep == SEP, "다른 운영체제에서 만든 색인입니다");
        ensure!(h.n < NONE as u64 && h.names_len <= u32::MAX as u64, "색인 파일이 깨졌습니다");
        // 크기가 머리말과 정확히 맞을 때만 읽는다(깨진 머리말 때문에 큰 메모리를 잡지 않게)
        let want = 12 + header_len + h.names_len + (h.n + 1) * 4 + h.n * (4 + 8 + 4 + 1) + h.trash_len + 32;
        ensure!(want == file_len, "색인 파일 크기가 맞지 않습니다");
        let n = h.n as usize;
        let mut names = vec![0u8; h.names_len as usize];
        f.read_exact(&mut names)?;
        hash.update(&names);
        let mut buf = vec![0u8; 1 << 16];
        macro_rules! get_ints {
            ($t:ty, $count:expr) => {{
                const W: usize = std::mem::size_of::<$t>();
                let mut v: Vec<$t> = Vec::with_capacity($count);
                let mut left = $count * W;
                while left > 0 {
                    let take = left.min(buf.len());
                    f.read_exact(&mut buf[..take])?;
                    hash.update(&buf[..take]);
                    v.extend(buf[..take].chunks_exact(W).map(|c| <$t>::from_le_bytes(c.try_into().unwrap())));
                    left -= take;
                }
                v
            }};
        }
        let start = get_ints!(u32, n + 1);
        let parent = get_ints!(u32, n);
        let size = get_ints!(u64, n);
        let mtime = get_ints!(u32, n);
        let mut flags = vec![0u8; n];
        f.read_exact(&mut flags)?;
        hash.update(&flags);
        let mut raw = vec![0u8; h.trash_len as usize];
        f.read_exact(&mut raw)?;
        hash.update(&raw);
        let mut sum = [0u8; 32];
        f.read_exact(&mut sum)?;
        ensure!(hash.finalize().as_bytes() == &sum, "색인 파일이 깨졌습니다(검사합 불일치)");
        let mut trash = vec![];
        let mut r = &raw[..];
        let mut take = |k: usize| -> Result<&[u8]> {
            ensure!(r.len() >= k, "휴지통 표가 깨졌습니다");
            let (a, b) = r.split_at(k);
            r = b;
            Ok(a)
        };
        loop {
            let Ok(e) = take(4) else { break };
            let entry = u32::from_le_bytes(e.try_into().unwrap());
            let deleted = i64::from_le_bytes(take(8)?.try_into().unwrap());
            let mut paths = [PathBuf::new(), PathBuf::new()];
            for p in &mut paths {
                let len = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                *p = bytes_to_path(take(len)?);
            }
            let [real, info] = paths;
            trash.push(TrashItem { entry, real, info, deleted });
        }
        if !r.is_empty() {
            bail!("휴지통 표가 깨졌습니다");
        }
        Index::from_parts(Parts { names, start, parent, size, mtime, flags, trash, meta: h.meta })
    }
}

fn make_chunks(start: &[u32]) -> Vec<(u32, u32)> {
    const TARGET: u32 = 128 << 10;
    let n = start.len() - 1;
    let mut out = vec![];
    let mut a = 0usize;
    while a < n {
        let goal = start[a].saturating_add(TARGET);
        let b = start.partition_point(|&s| s < goal).clamp(a + 1, n);
        out.push((a as u32, b as u32));
        a = b;
    }
    out
}

/// 경로 → 색인에 넣을 바이트. Windows에서는 UTF-8(짝이 안 맞는 대리 문자는 `?` 모양으로 바뀐다).
pub fn path_to_bytes(p: &Path) -> Vec<u8> {
    os_to_bytes(p.as_os_str())
}

pub fn os_to_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStrExt::as_bytes(s).to_vec()
    }
    #[cfg(not(unix))]
    {
        s.to_string_lossy().into_owned().into_bytes()
    }
}

pub fn bytes_to_path(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    /// (이름, 부모 번호, 크기, 플래그)들로 작은 색인을 만든다. 번호는 준 순서 그대로.
    pub fn tiny(items: &[(&str, u32, u64, u8)]) -> Index {
        let mut names = vec![0u8];
        let mut start = vec![1u32];
        for (name, ..) in items {
            names.extend_from_slice(name.as_bytes());
            names.push(0);
            start.push(names.len() as u32);
        }
        Index::from_parts(Parts {
            names,
            start,
            parent: items.iter().map(|i| i.1).collect(),
            size: items.iter().map(|i| i.2).collect(),
            mtime: (0..items.len() as u32).map(|i| 1_700_000_000 + i).collect(),
            flags: items.iter().map(|i| i.3).collect(),
            trash: vec![],
            meta: Meta::default(),
        })
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::flag::*;
    use super::*;

    fn s(ix: &Index, i: u32) -> String {
        let mut b = vec![];
        ix.path_bytes(i, &mut b);
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn paths_are_rebuilt_from_parents() {
        let sep = SEP as char;
        let root = format!("{sep}"); // "/" 또는 "\": 구분자로 끝나는 뿌리
        let ix = testutil::tiny(&[(&root, NONE, 0, DIR | ROOT), ("home", 0, 0, DIR), ("a.txt", 1, 5, 0), ("data", NONE, 0, DIR | ROOT), ("b.txt", 3, 7, 0), ("deep", 3, 0, DIR), ("c", 5, 1, 0)]);
        assert_eq!(s(&ix, 0), root);
        assert_eq!(s(&ix, 1), format!("{sep}home"));
        assert_eq!(s(&ix, 2), format!("{sep}home{sep}a.txt"));
        assert_eq!(s(&ix, 3), "data");
        assert_eq!(s(&ix, 4), format!("data{sep}b.txt"));
        assert_eq!(s(&ix, 6), format!("data{sep}deep{sep}c"));
        let mut d = vec![];
        ix.dir_bytes(2, &mut d);
        assert_eq!(d, format!("{sep}home").as_bytes());
        ix.dir_bytes(0, &mut d);
        assert!(d.is_empty());
        // 경로 순서: 뿌리 → 그 안 → 다음 뿌리
        assert_eq!(ix.ranks(), &[0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn broken_parts_are_rejected() {
        let ok = || Parts { names: b"\0a\0b\0".to_vec(), start: vec![1, 3, 5], parent: vec![NONE, 0], size: vec![0, 1], mtime: vec![0, 0], flags: vec![DIR, 0], trash: vec![], meta: Meta::default() };
        assert!(Index::from_parts(ok()).is_ok());
        type Break = Box<dyn Fn(&mut Parts)>;
        let cases: Vec<(&str, Break)> = vec![
            ("부모가 범위 밖", Box::new(|p| p.parent[1] = 9)),
            ("부모가 파일", Box::new(|p| p.flags[0] = 0)),
            ("자기 자신이 부모", Box::new(|p| p.parent[0] = 0)),
            ("고리", Box::new(|p| {
                p.flags[1] = DIR;
                p.parent[0] = 1;
            })),
            ("이름 위치가 뒤로", Box::new(|p| p.start[1] = 6)),
            ("이름 끝이 \\0이 아님", Box::new(|p| p.start[1] = 2)),
            ("이름 안에 \\0", Box::new(|p| {
                p.names = b"\0a\0\0\0".to_vec();
            })),
            ("길이 불일치", Box::new(|p| p.size.pop().map(|_| ()).unwrap())),
            ("휴지통 표가 휴지통 아닌 항목을 가리킴", Box::new(|p| p.trash.push(TrashItem { entry: 1, ..Default::default() }))),
        ];
        for (what, f) in cases {
            let mut p = ok();
            f(&mut p);
            assert!(Index::from_parts(p).is_err(), "{what}");
        }
    }

    #[test]
    fn saved_index_comes_back_identical_and_damage_is_noticed() {
        let dir = std::env::temp_dir().join(format!("lite-find-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.bin");
        let mut ix = testutil::tiny(&[("root", NONE, 0, DIR | ROOT), ("보고서.hwp", 0, 1234, 0), ("old", NONE, 0, DIR | HOLDER | TRASH), ("지운 것.txt", 2, 9, TRASH)]);
        ix.trash.push(TrashItem { entry: 3, real: PathBuf::from("bin").join("$RABC.txt"), info: PathBuf::from("bin").join("$IABC.txt"), deleted: 1_700_000_123 });
        ix.meta = Meta { built: 42, took_ms: 7, roots: vec!["root".into()], device: "pc".into(), files: 1, dirs: 1, trashed: 1, denied: 0, truncated: false, source: "walk".into(), trash_sig: 0xDEAD_BEEF_0123_4567 };
        ix.save(&file).unwrap();
        let back = Index::load(&file).unwrap();
        assert_eq!((back.len(), &back.meta, back.trash_items()), (4, &ix.meta, ix.trash_items()));
        for i in 0..4 {
            assert_eq!((back.name(i), back.parent(i), back.size(i), back.mtime(i), back.flags(i)), (ix.name(i), ix.parent(i), ix.size(i), ix.mtime(i), ix.flags(i)));
        }
        assert_eq!(back.real_path(3), PathBuf::from("bin").join("$RABC.txt"));
        assert_eq!(back.path(3), PathBuf::from("old").join("지운 것.txt"));
        assert_eq!(back.deleted(3), 1_700_000_123);
        assert_eq!(back.deleted(1), 0);

        // 한 바이트만 바뀌어도, 잘려도, 덧붙어도 읽지 않는다
        let good = std::fs::read(&file).unwrap();
        for at in [9usize, 40, good.len() / 2, good.len() - 40, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 0x55;
            std::fs::write(&file, &bad).unwrap();
            assert!(Index::load(&file).is_err(), "{at}번째 바이트");
        }
        std::fs::write(&file, &good[..good.len() - 3]).unwrap();
        assert!(Index::load(&file).is_err());
        std::fs::write(&file, [&good[..], b"x"].concat()).unwrap();
        assert!(Index::load(&file).is_err());
        std::fs::write(&file, b"LSFIND1\n\xff\xff\xff\xff").unwrap();
        assert!(Index::load(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunks_cover_everything_in_order() {
        let items: Vec<(String, u32, u64, u8)> = (0..50_000).map(|i| (format!("파일 이름 {i:05}.txt"), NONE, 0, 0)).collect();
        let refs: Vec<(&str, u32, u64, u8)> = items.iter().map(|(n, p, s, f)| (n.as_str(), *p, *s, *f)).collect();
        let ix = testutil::tiny(&refs);
        let ch = ix.chunks();
        assert!(ch.len() > 5);
        assert_eq!(ch[0].0, 0);
        assert_eq!(ch.last().unwrap().1 as usize, ix.len());
        for w in ch.windows(2) {
            assert_eq!(w[0].1, w[1].0);
        }
        assert_eq!(Index::empty().chunks().len(), 0);
    }
}
