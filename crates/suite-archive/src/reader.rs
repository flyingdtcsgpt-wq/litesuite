//! 압축 파일 속 항목을 "여러 번, 아무 순서로" 읽는 창구. 이미지 뷰어가 압축 파일을 폴더처럼 넘겨 볼 때 쓴다.
//!
//! [`read_entry`](super::read_entry)는 부를 때마다 압축 파일을 새로 열고, 솔리드 7z·솔리드 RAR·tar.gz처럼
//! 앞에서부터 풀어야 하는 형식에서는 매번 처음부터 다시 푼다. 그림을 넘겨 볼 때 그렇게 하면 뒤로 갈수록
//! 한 장 넘기는 시간이 길어진다(n장을 보는 데 n²).
//!
//! [`Reader`]는 압축 파일마다 작업 스레드 하나를 두고 "풀던 자리"를 기억한다.
//! - ZIP: 항목마다 따로 압축돼 있어 바로 읽는다.
//! - 7Z: 묶음(블록) 단위로 앞에서부터 푼다. 파일마다 묶음이 다르면(비솔리드) 바로 읽는 것과 같다.
//! - RAR: 솔리드가 아니면 머리글만 건너뛰며 가고, 솔리드면 앞에서부터 푼다.
//! - TAR: 그대로면 건너뛰며 가고, 압축된 tar(gz·bz2·xz·zst)는 앞에서부터 푼다.
//!
//! 앞에서부터 풀어야 하는 경우에는 지나가는 길에 만난 "간직할 항목"([`Reader::keep`], 뷰어라면 그림들)을
//! 기억해 두므로 뒤로 돌아갈 때 처음부터 다시 풀지 않는다. 기억해 둔 양이 메모리 한도를 넘으면 오래된
//! 것부터 임시 폴더로 내리고, 창구를 닫을 때 지운다.

use super::*;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Condvar;
use std::time::Duration;

/// 항목 하나의 크기 한도. 이보다 큰 항목은 메모리에 올리지 않는다.
pub const MAX_ENTRY: u64 = 512 << 20;

/// 바로 꺼내 읽을 수 있는 형식에서 잠깐 들고 있는 양(같은 그림을 미리보기·원본으로 두 번 읽는 일을 줄인다).
const SMALL_CACHE: u64 = 48 << 20;
/// 임시 폴더에 내려 둘 수 있는 양. 넘으면 오래된 것부터 지운다(다시 필요하면 다시 푼다).
const SPILL_LIMIT: u64 = 2 << 30;

const SPILL_PREFIX: &str = "litesuite-arc-";
const CHANGED: &str = "압축 파일이 바뀌었습니다. 다시 열어 주세요";

/// [`Reader::read`]를 부른 쪽이 더 기다리지 않겠다고 해서 그만둔 경우.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "취소되었습니다")
    }
}
impl std::error::Error for Cancelled {}

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

fn too_big() -> anyhow::Error {
    anyhow!("항목이 너무 큽니다({}MB 초과). 압축을 풀어서 열어 주세요", MAX_ENTRY >> 20)
}

fn check_size(size: u64) -> Result<()> {
    if size > MAX_ENTRY {
        return Err(too_big());
    }
    Ok(())
}

/// 기다리는 쪽 여럿에게 같은 실패를 나눠 줄 수 있게 한 오류.
#[derive(Clone, Debug)]
enum Fail {
    /// 암호 문제(true면 틀린 암호)
    Password(bool),
    Other(String),
}

impl Fail {
    fn of(e: &anyhow::Error) -> Fail {
        match password_error(e) {
            Some(PasswordError::Wrong) => Fail::Password(true),
            Some(PasswordError::Required) => Fail::Password(false),
            None => Fail::Other(format!("{e:#}")),
        }
    }

    fn into_error(self) -> anyhow::Error {
        match self {
            Fail::Password(true) => PasswordError::Wrong.into(),
            Fail::Password(false) => PasswordError::Required.into(),
            Fail::Other(s) => anyhow!(s),
        }
    }
}

type Outcome = std::result::Result<Arc<Vec<u8>>, Fail>;

enum Blob {
    Mem(Arc<Vec<u8>>),
    /// 임시 폴더로 내린 것(길이)
    Disk(u64),
}

struct Cache {
    map: HashMap<usize, Blob>,
    /// 메모리에 있는 것들, 들어온 순서(앞이 가장 오래됨)
    order: VecDeque<usize>,
    mem: u64,
    disk: u64,
    budget: u64,
    /// 임시 폴더에 내린 것들, 내린 순서(앞이 가장 오래됨)
    disk_order: VecDeque<usize>,
    disk_budget: u64,
    /// 한도를 넘은 것을 버리지 않고 임시 폴더로 내릴지(앞에서부터 풀어야 하는 묶음을 만나면 켠다)
    spill: bool,
}

impl Cache {
    /// 넣고, 한도를 넘어 밀려난 것들을 돌려준다(`spill`이면 임시 폴더로 내릴 대상, 아니면 그냥 버린 것).
    fn insert(&mut self, i: usize, data: Arc<Vec<u8>>) -> Vec<(usize, Arc<Vec<u8>>)> {
        self.forget(i);
        self.mem += data.len() as u64;
        self.map.insert(i, Blob::Mem(data));
        self.order.push_back(i);
        let mut pushed_out = vec![];
        while self.mem > self.budget && self.order.len() > 1 {
            let Some(old) = self.order.pop_front() else { break };
            let Some(Blob::Mem(data)) = self.map.get(&old) else { continue };
            self.mem -= data.len() as u64;
            if self.spill {
                // 임시 폴더에 다 쓸 때까지는 메모리의 것을 그대로 읽을 수 있게 둔다
                pushed_out.push((old, data.clone()));
            } else {
                self.map.remove(&old);
            }
        }
        pushed_out
    }

    fn forget(&mut self, i: usize) {
        match self.map.remove(&i) {
            Some(Blob::Mem(d)) => {
                if let Some(pos) = self.order.iter().position(|&x| x == i) {
                    self.order.remove(pos);
                    self.mem -= d.len() as u64;
                }
            }
            Some(Blob::Disk(len)) => {
                self.disk -= len;
                self.disk_order.retain(|&x| x != i);
            }
            None => {}
        }
    }

    /// 임시 폴더로 내렸다고 적고, 한도를 넘어 지워야 할 것들(오래된 순)을 돌려준다.
    fn spilled(&mut self, i: usize, len: u64) -> Vec<usize> {
        self.map.insert(i, Blob::Disk(len));
        self.disk += len;
        self.disk_order.push_back(i);
        let mut gone = vec![];
        while self.disk > self.disk_budget && self.disk_order.len() > 1 {
            let Some(old) = self.disk_order.pop_front() else { break };
            if let Some(&Blob::Disk(len)) = self.map.get(&old) {
                self.map.remove(&old);
                self.disk -= len;
                gone.push(old);
            }
        }
        gone
    }
}

struct State {
    password: Option<String>,
    /// 암호가 바뀔 때마다 오른다. 풀던 흐름은 이 값이 달라지면 그만두고 새 암호로 다시 연다
    generation: u64,
    /// 앞에서부터 풀며 지나갈 때 간직할 항목
    keep: Vec<bool>,
    next_ticket: u64,
    /// 기다리는 요청(표 번호 → 항목 번호). 표 번호가 작을수록 먼저 온 요청이다
    tickets: BTreeMap<u64, usize>,
    results: HashMap<u64, Outcome>,
    cache: Cache,
    /// 앞에서부터 푸는 중이면 (시작한 자리, 지금 자리) — 풀린 바이트 기준
    walk: Option<(u64, u64)>,
    /// 압축 흐름을 처음부터 다시 연 횟수(테스트·진단용)
    sessions: u64,
    running: bool,
    quit: bool,
}

struct Inner {
    path: PathBuf,
    kind: Kind,
    entries: Vec<EntryInfo>,
    /// offsets[i] = 앞선 항목들의 풀린 크기 합(길이는 항목 수 + 1)
    offsets: Vec<u64>,
    big_budget: u64,
    spill_dir: PathBuf,
    st: Mutex<State>,
    /// 작업 스레드를 깨운다(요청·암호 변경·종료)
    work: Condvar,
    /// 기다리는 쪽을 깨운다(항목 도착·실패)
    done: Condvar,
    quit: AtomicBool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.spill_dir);
    }
}

/// 압축 파일 하나를 열어 두고 항목을 읽는 창구. 버리면 작업 스레드와 임시 폴더가 정리된다.
pub struct Reader {
    inner: Arc<Inner>,
}

impl Reader {
    /// 목록을 읽어 연다. 이름까지 암호로 잠긴 압축이면 [`PasswordError`]가 난다.
    pub fn open(path: &Path, password: Option<&str>) -> Result<Reader> {
        let budget = (suite_core::sys::available_memory() / 8).clamp(64 << 20, 512 << 20);
        Self::open_with_budget(path, password, budget, SPILL_LIMIT)
    }

    /// `budget`: 앞에서부터 풀어야 하는 압축에서 메모리에 간직할 양(넘으면 임시 폴더로 내린다).
    /// `disk_budget`: 임시 폴더에 내려 둘 양(넘으면 오래된 것부터 지운다).
    pub fn open_with_budget(path: &Path, password: Option<&str>, budget: u64, disk_budget: u64) -> Result<Reader> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let kind = detect(path).ok_or_else(|| anyhow!("지원하지 않는 압축 형식입니다"))?;
        let entries = list(path, password)?;
        let mut offsets = Vec::with_capacity(entries.len() + 1);
        let mut sum = 0u64;
        offsets.push(0);
        for e in &entries {
            sum = sum.saturating_add(e.size);
            offsets.push(sum);
        }
        let spill_dir = std::env::temp_dir().join(format!("{SPILL_PREFIX}{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let st = State {
            password: password.map(str::to_string),
            generation: 0,
            keep: vec![false; entries.len()],
            next_ticket: 0,
            tickets: BTreeMap::new(),
            results: HashMap::new(),
            cache: Cache { map: HashMap::new(), order: VecDeque::new(), mem: 0, disk: 0, budget: SMALL_CACHE.min(budget), spill: false, disk_order: VecDeque::new(), disk_budget },
            walk: None,
            sessions: 0,
            running: false,
            quit: false,
        };
        Ok(Reader {
            inner: Arc::new(Inner {
                path: path.to_path_buf(),
                kind,
                entries,
                offsets,
                big_budget: budget,
                spill_dir,
                st: Mutex::new(st),
                work: Condvar::new(),
                done: Condvar::new(),
                quit: AtomicBool::new(false),
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    pub fn kind(&self) -> Kind {
        self.inner.kind
    }

    /// 목록([`list`]와 같은 순서). [`Reader::read`]의 번호는 이 목록의 자리다.
    pub fn entries(&self) -> &[EntryInfo] {
        &self.inner.entries
    }

    pub fn password(&self) -> Option<String> {
        self.inner.st.lock().unwrap().password.clone()
    }

    /// 암호를 바꾼다. 풀던 흐름은 새 암호로 다시 연다.
    pub fn set_password(&self, password: Option<String>) {
        let mut st = self.inner.st.lock().unwrap();
        if st.password != password {
            st.password = password;
            st.generation += 1;
            self.inner.work.notify_all();
        }
    }

    /// 앞으로 읽을 만한 항목들(뷰어라면 그림 파일). 앞에서부터 풀어야 하는 압축에서 지나가는 길에
    /// 이 항목들을 간직해 두어, 순서를 건너뛰거나 되돌아가도 다시 풀지 않게 한다.
    pub fn keep(&self, indices: impl IntoIterator<Item = usize>) {
        let mut st = self.inner.st.lock().unwrap();
        for i in indices {
            if let Some(k) = st.keep.get_mut(i) {
                *k = true;
            }
        }
    }

    /// 항목 하나의 내용. 여러 스레드에서 불러도 된다. `cancelled`가 true를 돌려주면 기다리기를 그만두고
    /// [`Cancelled`] 오류로 끝낸다(다른 그림으로 넘어갔을 때).
    pub fn read(&self, index: usize, cancelled: &dyn Fn() -> bool) -> Result<Arc<Vec<u8>>> {
        let inner = &self.inner;
        let entry = inner.entries.get(index).ok_or_else(|| anyhow!("항목을 찾을 수 없습니다"))?;
        if entry.is_dir {
            bail!("폴더는 읽을 수 없습니다");
        }
        check_size(entry.size)?;
        let mut ticket: Option<u64> = None;
        let mut st = inner.st.lock().unwrap();
        loop {
            match ticket {
                Some(t) => {
                    if let Some(out) = st.results.remove(&t) {
                        return out.map_err(Fail::into_error);
                    }
                }
                None => {
                    match st.cache.map.get(&index) {
                        Some(Blob::Mem(data)) => return Ok(data.clone()),
                        Some(&Blob::Disk(len)) => {
                            drop(st);
                            match std::fs::read(inner.spill_path(index)) {
                                Ok(v) if v.len() as u64 == len => return Ok(Arc::new(v)),
                                _ => {
                                    // 임시 파일이 사라졌다(청소 프로그램 등): 다시 풀어 온다
                                    st = inner.st.lock().unwrap();
                                    if matches!(st.cache.map.get(&index), Some(Blob::Disk(_))) {
                                        st.cache.forget(index);
                                    }
                                    continue;
                                }
                            }
                        }
                        None => {}
                    }
                    let t = st.next_ticket;
                    st.next_ticket += 1;
                    st.tickets.insert(t, index);
                    ticket = Some(t);
                    if !st.running {
                        st.running = true;
                        let inner = inner.clone();
                        std::thread::spawn(move || inner.run());
                    }
                    inner.work.notify_all();
                }
            }
            if st.quit || cancelled() {
                if let Some(t) = ticket {
                    st.tickets.remove(&t);
                    st.results.remove(&t);
                }
                inner.work.notify_all();
                return Err(Cancelled.into());
            }
            st = inner.done.wait_timeout(st, Duration::from_millis(50)).unwrap().0;
        }
    }

    /// 앞에서부터 풀어야 하는 압축에서, 기다리는 항목까지 얼마나 왔는지(0~1).
    /// 바로 읽는 중이거나 금방 끝날 양이면 None.
    pub fn progress(&self) -> Option<f32> {
        let st = self.inner.st.lock().unwrap();
        let (start, cur) = st.walk?;
        let far = st.tickets.values().copied().max()?;
        let total = self.inner.offsets.get(far + 1)?.checked_sub(start)?;
        if total < (8 << 20) {
            return None;
        }
        Some((cur.saturating_sub(start) as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// 간직하고 있는 양: (메모리, 임시 폴더) 바이트.
    pub fn cached_bytes(&self) -> (u64, u64) {
        let st = self.inner.st.lock().unwrap();
        (st.cache.mem, st.cache.disk)
    }

    /// 압축 흐름을 처음부터 연 횟수. 넘겨 보는 동안 이 값이 계속 오르면 매번 다시 풀고 있다는 뜻이다.
    pub fn sessions(&self) -> u64 {
        self.inner.st.lock().unwrap().sessions
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.inner.quit.store(true, Ordering::Relaxed);
        self.inner.st.lock().unwrap().quit = true;
        self.inner.work.notify_all();
        self.inner.done.notify_all();
        // 작업 스레드가 끝나며 한 번 더 지우지만, 프로그램이 곧 끝나는 경우를 위해 지금도 지운다
        let _ = std::fs::remove_dir_all(&self.inner.spill_dir);
    }
}

/// 비정상 종료로 남은 임시 폴더(하루 넘은 것)를 치운다. 프로세스마다 한 번.
fn sweep_stale_temp() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) else { return };
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().starts_with(SPILL_PREFIX) {
                continue;
            }
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(24 * 3600));
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
}

enum Step {
    Read,
    Skip,
    Stop,
}

fn read_all(r: &mut dyn Read, size_hint: u64, quit: &AtomicBool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(size_hint.min(MAX_ENTRY) as usize).map_err(|_| anyhow!("메모리가 부족합니다"))?;
    let mut buf = vec![0u8; 256 << 10];
    loop {
        if quit.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        match r.read(&mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if (out.len() + n) as u64 > MAX_ENTRY {
                    return Err(too_big());
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

impl Inner {
    fn spill_path(&self, index: usize) -> PathBuf {
        self.spill_dir.join(index.to_string())
    }

    fn password(&self) -> Option<String> {
        self.st.lock().unwrap().password.clone()
    }

    fn run(self: Arc<Self>) {
        sweep_stale_temp();
        loop {
            let gen = {
                let mut st = self.st.lock().unwrap();
                loop {
                    if st.quit {
                        st.running = false;
                        return;
                    }
                    if !st.tickets.is_empty() {
                        break st.generation;
                    }
                    st = self.work.wait(st).unwrap();
                }
            };
            let res = match self.kind {
                Kind::Zip => self.serve_zip(gen),
                Kind::SevenZ => self.serve_7z(gen),
                Kind::Rar => self.serve_rar(gen),
                Kind::Tar | Kind::TarGz | Kind::TarBz2 | Kind::TarXz | Kind::TarZst => self.serve_tar(gen),
            };
            self.end_walk();
            if let Err(e) = res {
                // 압축 파일 자체를 열지 못했다(암호·손상·삭제): 기다리던 요청을 모두 실패로 돌린다
                self.fail_range(0, usize::MAX, Fail::of(&e));
            }
        }
    }

    /// 가장 먼저 온 요청의 항목 번호. 요청이 없으면 기다린다. 끝내야 하면(종료·암호 변경) None.
    fn next_target(&self, gen: u64) -> Option<usize> {
        let mut st = self.st.lock().unwrap();
        loop {
            if st.quit || st.generation != gen {
                return None;
            }
            if let Some((_, &i)) = st.tickets.iter().next() {
                return Some(i);
            }
            st = self.work.wait(st).unwrap();
        }
    }

    /// 앞에서부터 가는 흐름이 항목 `i` 앞에 섰다. 이 흐름은 `first..=last` 항목을 순서대로 지난다.
    /// `solid`면 건너뛰는 데에도 푸는 시간이 든다(그래서 지나는 김에 간직할 항목을 챙긴다).
    fn at_entry(&self, gen: u64, i: usize, first: usize, last: usize, solid: bool) -> Step {
        let mut st = self.st.lock().unwrap();
        if solid {
            st.walk = Some((self.offsets[first.min(self.offsets.len() - 1)], self.offsets[i.min(self.offsets.len() - 1)]));
        }
        loop {
            if st.quit || st.generation != gen {
                return Step::Stop;
            }
            if st.tickets.is_empty() {
                // 풀던 자리에서 다음 요청을 기다린다
                st = self.work.wait(st).unwrap();
                continue;
            }
            if st.tickets.values().any(|&w| w == i) {
                return Step::Read;
            }
            if !st.tickets.values().any(|&w| w > i && w <= last) {
                return Step::Stop; // 남은 요청은 지나온 쪽이거나 다른 묶음에 있다
            }
            if solid && st.keep.get(i).copied().unwrap_or(false) && !st.cache.map.contains_key(&i) {
                return Step::Read;
            }
            return Step::Skip;
        }
    }

    /// 압축 흐름을 처음부터 연다고 알린다. 돌려주는 값은 "이 시점까지 온 요청"의 경계(표 번호)다:
    /// 흐름을 끝까지 훑고도 답하지 못한 요청 가운데 이 경계 앞의 것만 "없는 항목"으로 돌린다.
    /// (훑는 동안, 이미 지나온 항목에 새로 들어온 요청은 다음 흐름에서 답한다.)
    fn begin_session(&self) -> u64 {
        let mut st = self.st.lock().unwrap();
        st.sessions += 1;
        st.next_ticket
    }

    fn end_walk(&self) {
        self.st.lock().unwrap().walk = None;
    }

    /// 앞에서부터 풀어야 하는 묶음을 만났다: 간직하는 양을 늘리고, 넘치면 임시 폴더로 내린다.
    fn use_big_cache(&self) {
        let mut st = self.st.lock().unwrap();
        st.cache.budget = self.big_budget;
        st.cache.spill = true;
    }

    /// 읽은 결과를 기다리던 요청들에 넘기고 간직한다.
    fn deliver(&self, i: usize, res: Result<Vec<u8>>) {
        let out: Outcome = match res {
            Ok(v) => Ok(Arc::new(v)),
            Err(e) => Err(Fail::of(&e)),
        };
        let pushed_out = {
            let mut st = self.st.lock().unwrap();
            let ids: Vec<u64> = st.tickets.iter().filter(|(_, &w)| w == i).map(|(&t, _)| t).collect();
            for t in ids {
                st.tickets.remove(&t);
                st.results.insert(t, out.clone());
            }
            match &out {
                Ok(data) => st.cache.insert(i, data.clone()),
                Err(_) => vec![],
            }
        };
        self.done.notify_all();
        self.spill(pushed_out);
    }

    /// 메모리 한도에서 밀려난 것들을 임시 폴더에 쓴다. 쓰지 못하면(디스크 부족 등) 그냥 잊는다.
    fn spill(&self, items: Vec<(usize, Arc<Vec<u8>>)>) {
        if items.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.spill_dir);
        for (i, data) in items {
            let path = self.spill_path(i);
            let ok = std::fs::write(&path, &data[..]).is_ok();
            let mut st = self.st.lock().unwrap();
            // 그 사이 같은 항목을 다시 넣었다면(같은 내용이 아니면) 손대지 않는다
            if !matches!(st.cache.map.get(&i), Some(Blob::Mem(cur)) if Arc::ptr_eq(cur, &data)) || st.cache.order.contains(&i) {
                continue;
            }
            let gone = if ok {
                st.cache.spilled(i, data.len() as u64)
            } else {
                st.cache.map.remove(&i);
                vec![i]
            };
            drop(st);
            for old in gone {
                let _ = std::fs::remove_file(self.spill_path(old));
            }
        }
    }

    /// `first..=last` 항목을 기다리던 요청을 모두 실패로 돌린다.
    fn fail_range(&self, first: usize, last: usize, fail: Fail) {
        self.fail_tickets(first, last, u64::MAX, fail)
    }

    /// 흐름을 끝까지 훑었는데도 답하지 못한 요청(흐름을 열기 전에 온 것만)을 "없는 항목"으로 돌린다.
    fn fail_missed(&self, first: usize, last: usize, before: u64) {
        self.fail_tickets(first, last, before, Fail::Other("항목을 찾을 수 없습니다".into()))
    }

    fn fail_tickets(&self, first: usize, last: usize, before: u64, fail: Fail) {
        let mut st = self.st.lock().unwrap();
        let ids: Vec<u64> = st.tickets.iter().filter(|(&t, &w)| t < before && w >= first && w <= last).map(|(&t, _)| t).collect();
        for t in ids {
            st.tickets.remove(&t);
            st.results.insert(t, Err(fail.clone()));
        }
        drop(st);
        self.done.notify_all();
    }

    /// 암호가 걸린 항목을 읽다가 난 오류는 대개 틀린 암호 탓이다(풀린 내용이 엉터리라 검사값이 안 맞는다).
    fn blame_password(&self, i: usize, e: anyhow::Error) -> anyhow::Error {
        let encrypted = self.entries.get(i).is_some_and(|x| x.encrypted);
        if !encrypted || password_error(&e).is_some() || is_cancelled(&e) || e.to_string().contains("너무 큽니다") {
            return e;
        }
        if self.password().is_some() { PasswordError::Wrong.into() } else { PasswordError::Required.into() }
    }

    // ───────────────────────────── ZIP ─────────────────────────────

    fn serve_zip(&self, gen: u64) -> Result<()> {
        let mut zip = zip::ZipArchive::new(BufReader::with_capacity(256 << 10, File::open(&self.path)?)).context("ZIP을 읽을 수 없습니다")?;
        if zip.len() != self.entries.len() {
            bail!(CHANGED);
        }
        self.begin_session();
        while let Some(i) = self.next_target(gen) {
            let pw = self.password();
            let res = self.read_zip(&mut zip, i, pw.as_deref());
            self.deliver(i, res);
        }
        Ok(())
    }

    fn read_zip(&self, zip: &mut zip::ZipArchive<BufReader<File>>, i: usize, password: Option<&str>) -> Result<Vec<u8>> {
        let (encrypted, size) = {
            let e = zip.by_index_data(i)?;
            (e.encrypted(), e.size())
        };
        check_size(size)?;
        let mut e = if encrypted {
            let pw = password.ok_or(PasswordError::Required)?;
            zip.by_index_decrypt(i, pw.as_bytes()).map_err(map_zip_err)?
        } else {
            zip.by_index(i).map_err(map_zip_err)?
        };
        read_all(&mut e, size, &self.quit).map_err(|e| self.blame_password(i, e))
    }

    // ───────────────────────────── 7Z ─────────────────────────────

    fn serve_7z(&self, gen: u64) -> Result<()> {
        let pw_text = self.password();
        let pw = pw_text.as_deref().map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
        let mut file = File::open(&self.path)?;
        let ar = sevenz_rust2::Archive::read(&mut file, &pw).map_err(map_7z_err)?;
        if ar.files.len() != self.entries.len() {
            bail!(CHANGED);
        }
        // 묶음마다 (첫 항목, 끝 항목, 내용이 있는 파일 수)
        let mut blocks = vec![(usize::MAX, 0usize, 0usize); ar.blocks.len()];
        for (i, b) in ar.stream_map.file_block_index.iter().enumerate() {
            if let Some(r) = b.and_then(|b| blocks.get_mut(b)) {
                r.0 = r.0.min(i);
                r.1 = r.1.max(i);
                r.2 += ar.files[i].has_stream() as usize;
            }
        }
        while let Some(target) = self.next_target(gen) {
            let Some(block) = ar.stream_map.file_block_index.get(target).copied().flatten() else {
                self.deliver(target, Ok(vec![])); // 내용이 없는 항목
                continue;
            };
            let (first, last, streams) = blocks[block];
            let solid = streams > 1;
            if solid {
                self.use_big_cache();
            }
            let asked_before = self.begin_session();
            let mut next = first;
            let mut finished = true;
            // 검사값(CRC)은 다음 항목으로 넘어갈 때 확인되므로, 읽은 내용은 그때 넘긴다
            let mut pending: Option<(usize, Result<Vec<u8>>)> = None;
            let res = sevenz_rust2::BlockDecoder::new(1, block, &ar, &pw, &mut file).for_each_entries(&mut |entry, reader| {
                if let Some((i, res)) = pending.take() {
                    self.deliver(i, res);
                }
                let i = if ar.files.get(next).is_some_and(|f| std::ptr::eq(f, entry)) {
                    next
                } else {
                    match (first..=last).find(|&k| std::ptr::eq(&ar.files[k], entry)) {
                        Some(k) => k,
                        None => return Ok(true),
                    }
                };
                next = i + 1;
                match self.at_entry(gen, i, first, last, solid) {
                    Step::Stop => {
                        finished = false;
                        Ok(false)
                    }
                    Step::Skip => Ok(true),
                    Step::Read => {
                        let res = check_size(entry.size()).and_then(|_| read_all(reader, entry.size(), &self.quit));
                        pending = Some((i, res.map_err(|e| self.blame_password(i, e))));
                        Ok(true)
                    }
                }
            });
            self.end_walk();
            match res {
                Ok(_) => {
                    if let Some((i, res)) = pending.take() {
                        self.deliver(i, res);
                    }
                    if finished {
                        self.fail_missed(first, last, asked_before);
                    }
                }
                Err(e) => {
                    let e = map_7z_err(e);
                    if let Some((i, _)) = pending.take() {
                        self.deliver(i, Err(self.blame_password(i, anyhow!("{e:#}"))));
                    }
                    let fail = match Fail::of(&e) {
                        Fail::Other(_) if self.entries[first..=last].iter().any(|x| x.encrypted) => Fail::of(&self.blame_password(first, e)),
                        f => f,
                    };
                    self.fail_range(first, last, fail);
                }
            }
        }
        Ok(())
    }

    // ───────────────────────────── RAR ─────────────────────────────

    #[cfg(feature = "rar")]
    fn serve_rar(&self, gen: u64) -> Result<()> {
        use super::rar::{map, open};
        let last = self.entries.len().saturating_sub(1);
        while self.next_target(gen).is_some() {
            let pw = self.password().map(String::into_bytes);
            let asked_before = self.begin_session();
            let mut ar = open(&self.path, &pw).open_for_processing().map_err(map)?;
            let solid = ar.is_solid();
            if solid {
                self.use_big_cache();
            }
            let mut n = 0usize;
            let mut finished = true;
            while let Some(h) = ar.read_header().map_err(map)? {
                let name = h.entry().filename.to_string_lossy().replace('\\', "/");
                if self.entries.get(n).is_none_or(|e| e.name != name) {
                    bail!(CHANGED);
                }
                let i = n;
                n += 1;
                ar = match self.at_entry(gen, i, 0, last, solid) {
                    Step::Stop => {
                        finished = false;
                        break;
                    }
                    Step::Skip => h.skip().map_err(map)?,
                    Step::Read if h.entry().unpacked_size > MAX_ENTRY => {
                        self.deliver(i, Err(too_big()));
                        h.skip().map_err(map)?
                    }
                    Step::Read => match h.read() {
                        Ok((data, next)) => {
                            self.deliver(i, Ok(data));
                            next
                        }
                        Err(e) => {
                            // 읽다 실패하면 이 자리에서 더 갈 수 없다: 이 항목만 실패로 돌리고 흐름을 새로 연다
                            self.deliver(i, Err(self.blame_password(i, map(e))));
                            finished = false;
                            break;
                        }
                    },
                };
            }
            self.end_walk();
            if finished {
                self.fail_missed(0, last, asked_before);
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "rar"))]
    fn serve_rar(&self, _gen: u64) -> Result<()> {
        bail!("이 빌드는 RAR을 지원하지 않습니다")
    }

    // ───────────────────────────── TAR ─────────────────────────────

    fn serve_tar(&self, gen: u64) -> Result<()> {
        let last = self.entries.len().saturating_sub(1);
        if !holds_tar(&self.path, self.kind)? {
            // 파일 하나를 압축한 흐름(.gz 등)
            while let Some(i) = self.next_target(gen) {
                let size = self.entries.get(i).map(|e| e.size).unwrap_or(0);
                self.begin_session();
                let res = open_stream(&self.path, self.kind).and_then(|mut r| read_all(&mut r, size, &self.quit));
                self.deliver(i, res);
            }
            return Ok(());
        }
        let solid = self.kind != Kind::Tar;
        if solid {
            self.use_big_cache();
        }
        while self.next_target(gen).is_some() {
            let asked_before = self.begin_session();
            let finished = if solid {
                let mut ar = tar::Archive::new(open_stream(&self.path, self.kind)?);
                let entries = ar.entries()?;
                self.walk_tar(entries, gen, last, solid)?
            } else {
                // 압축하지 않은 tar는 읽지 않을 항목을 건너뛸 수 있다
                let mut ar = tar::Archive::new(File::open(&self.path)?);
                let entries = ar.entries_with_seek()?;
                self.walk_tar(entries, gen, last, solid)?
            };
            self.end_walk();
            if finished {
                self.fail_missed(0, last, asked_before);
            }
        }
        Ok(())
    }

    /// 끝까지 갔으면 true, 중간에 그만뒀으면 false.
    fn walk_tar<R: Read>(&self, entries: tar::Entries<'_, R>, gen: u64, last: usize, solid: bool) -> Result<bool> {
        for (n, e) in entries.enumerate() {
            let mut e = e.map_err(|e| anyhow!("손상된 압축 파일입니다 ({e})"))?;
            if self.entries.get(n).is_none_or(|x| x.name != String::from_utf8_lossy(&e.path_bytes())) {
                bail!(CHANGED);
            }
            match self.at_entry(gen, n, 0, last, solid) {
                Step::Stop => return Ok(false),
                Step::Skip => {}
                Step::Read => {
                    let size = e.size();
                    let res = check_size(size).and_then(|_| read_all(&mut e, size, &self.quit));
                    self.deliver(n, res);
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arc-reader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn noise(seed: u64, n: usize) -> Vec<u8> {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 24) as u8
            })
            .collect()
    }

    /// 만화책처럼 생긴 폴더: 줄지 않는 그림(jpg), 잘 줄어드는 그림(bmp), 글, 빈 파일, 하위 폴더.
    fn book(dir: &Path) -> (PathBuf, Vec<(String, Vec<u8>)>) {
        let src = dir.join("책");
        std::fs::create_dir_all(src.join("2권")).unwrap();
        let mut files: Vec<(String, Vec<u8>)> = vec![];
        for i in 0..9u64 {
            files.push((format!("{:03}.jpg", i + 1), noise(i + 1, 20_000 + i as usize * 7_000)));
        }
        for i in 0..6u64 {
            files.push((format!("2권/p{i}.bmp"), format!("{i}쪽 그림 자료 ").repeat(4_000 + i as usize * 500).into_bytes()));
        }
        files.push(("읽어보세요.txt".into(), "설명 ".repeat(2_000).into_bytes()));
        files.push(("빈.png".into(), vec![]));
        for (name, data) in &files {
            std::fs::write(src.join(name), data).unwrap();
        }
        (src, files)
    }

    fn pack(tag: &str, kind: Kind, password: Option<&str>) -> (PathBuf, PathBuf, Vec<(String, Vec<u8>)>) {
        let dir = tmp(tag);
        let (src, files) = book(&dir);
        let out = dir.join(format!("책.{}", kind.ext()));
        compress(&[src], &out, &CompressOptions { kind, level: 6, password: password.map(String::from) }, &Progress::new()).unwrap();
        (dir, out, files)
    }

    fn index_of(r: &Reader, name: &str) -> usize {
        r.entries().iter().position(|e| !e.is_dir && e.name.ends_with(name)).unwrap_or_else(|| panic!("{name} 없음: {:?}", r.entries().iter().map(|e| &e.name).collect::<Vec<_>>()))
    }

    fn never() -> bool {
        false
    }

    /// 어떤 순서로 몇 번을 읽어도 내용이 맞아야 한다. 메모리 한도가 아주 작아도(임시 폴더로 내려도) 마찬가지다.
    fn any_order(kind: Kind, password: Option<&str>, budget: u64) {
        any_order_with_disk(kind, password, budget, SPILL_LIMIT)
    }

    fn any_order_with_disk(kind: Kind, password: Option<&str>, budget: u64, disk_budget: u64) {
        let tag = format!("any-{}-{}-{budget}-{disk_budget}", kind.ext(), password.is_some());
        let (dir, out, files) = pack(&tag, kind, password);
        let r = Reader::open_with_budget(&out, password, budget, disk_budget).unwrap();
        assert_eq!(r.kind(), kind);
        let idx: Vec<usize> = files.iter().map(|(n, _)| index_of(&r, n)).collect();
        r.keep(idx.iter().copied());

        // 뒤에서 앞으로 한 번
        for k in (0..files.len()).rev() {
            assert_eq!(&r.read(idx[k], &never).unwrap()[..], &files[k].1[..], "{} ({})", files[k].0, kind.label());
        }
        let after_first_pass = r.sessions();
        // 뒤죽박죽으로 두 번 더
        for round in 0..2 {
            for step in 0..files.len() {
                let k = (step * 7 + round * 3) % files.len();
                assert_eq!(&r.read(idx[k], &never).unwrap()[..], &files[k].1[..], "{}", files[k].0);
            }
        }
        let solid = matches!(kind, Kind::SevenZ | Kind::TarGz);
        let roomy = disk_budget == SPILL_LIMIT;
        if solid {
            let (mem, disk) = r.cached_bytes();
            let total: u64 = files.iter().map(|f| f.1.len() as u64).sum();
            let largest = files.iter().map(|f| f.1.len() as u64).max().unwrap();
            assert!(mem <= budget.max(largest) + largest, "메모리 {mem} > 한도 {budget}");
            if budget < total / 2 {
                assert!(disk > 0, "한도를 넘은 것은 임시 폴더로 내려야 한다");
                assert!(r.inner.spill_dir.is_dir());
            }
            if roomy {
                // 한 번 훑은 뒤에는 간직해 둔 것으로 답한다: 압축 흐름을 다시 열지 않는다
                assert_eq!(r.sessions(), after_first_pass, "{}: 다시 풀었다", kind.label());
            } else {
                // 임시 폴더도 한도가 있다: 넘으면 오래된 것부터 지우고, 필요하면 다시 푼다
                assert!(disk <= disk_budget.max(largest), "임시 폴더 {disk} > 한도 {disk_budget}");
                let on_disk: u64 = std::fs::read_dir(&r.inner.spill_dir).unwrap().flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
                assert!(on_disk <= disk_budget.max(largest) + largest, "임시 폴더에 남은 파일 {on_disk}");
                assert!(r.sessions() > after_first_pass, "한도가 이렇게 작으면 다시 풀어야 한다");
            }
        }
        if kind == Kind::TarGz && roomy {
            assert_eq!(r.sessions(), 1, "tar.gz는 한 번만 훑으면 된다");
        }

        // 폴더·없는 번호
        let folder = r.entries().iter().position(|e| e.is_dir);
        if let Some(d) = folder {
            assert!(r.read(d, &never).is_err());
        }
        assert!(r.read(r.entries().len() + 5, &never).is_err());

        let spill = r.inner.spill_dir.clone();
        drop(r);
        let start = std::time::Instant::now();
        while spill.exists() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!spill.exists(), "임시 폴더가 남았다");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn zip_any_order() { any_order(Kind::Zip, None, 64 << 20) }
    #[test] fn zip_aes_any_order() { any_order(Kind::Zip, Some("암호"), 64 << 20) }
    #[test] fn sevenz_any_order() { any_order(Kind::SevenZ, None, 64 << 20) }
    #[test] fn sevenz_any_order_tiny_memory() { any_order(Kind::SevenZ, None, 40_000) }
    #[test] fn sevenz_aes_any_order() { any_order(Kind::SevenZ, Some("pw"), 64 << 20) }
    #[test] fn tar_any_order() { any_order(Kind::Tar, None, 64 << 20) }
    #[test] fn targz_any_order() { any_order(Kind::TarGz, None, 64 << 20) }
    #[test] fn targz_any_order_tiny_memory() { any_order(Kind::TarGz, None, 40_000) }
    #[test] fn targz_any_order_tiny_memory_and_disk() { any_order_with_disk(Kind::TarGz, None, 40_000, 90_000) }
    #[test] fn sevenz_any_order_tiny_memory_and_disk() { any_order_with_disk(Kind::SevenZ, None, 40_000, 90_000) }

    /// 앞에서부터 차례로 넘겨 볼 때는 풀던 자리에서 이어 간다(장마다 처음부터 다시 풀지 않는다).
    #[test]
    fn paging_forward_continues_where_it_stopped() {
        for kind in [Kind::TarGz, Kind::SevenZ] {
            let (dir, out, files) = pack(&format!("fwd-{}", kind.ext()), kind, None);
            let r = Reader::open_with_budget(&out, None, 64 << 20, SPILL_LIMIT).unwrap();
            // 압축 파일에 든 순서대로 읽는다
            let mut order: Vec<(usize, usize)> = files.iter().enumerate().map(|(k, (n, _))| (index_of(&r, n), k)).collect();
            order.sort();
            r.keep(order.iter().map(|o| o.0));
            for &(i, k) in &order {
                assert_eq!(&r.read(i, &never).unwrap()[..], &files[k].1[..]);
            }
            // 7z는 묶음(블록)마다 한 번, tar.gz는 통틀어 한 번
            let limit = if kind == Kind::TarGz { 1 } else { 4 };
            assert!(r.sessions() <= limit, "{}: 흐름을 {}번 열었다", kind.label(), r.sessions());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn zip_asks_for_password_per_entry() {
        let (dir, out, files) = pack("zip-pw", Kind::Zip, Some("열쇠"));
        // ZIP은 암호 없이도 목록이 보인다
        let r = Reader::open(&out, None).unwrap();
        let i = index_of(&r, "001.jpg");
        assert!(r.entries()[i].encrypted);
        assert!(matches!(password_error(&r.read(i, &never).unwrap_err()), Some(PasswordError::Required)));
        r.set_password(Some("틀림".into()));
        assert!(matches!(password_error(&r.read(i, &never).unwrap_err()), Some(PasswordError::Wrong)));
        r.set_password(Some("열쇠".into()));
        assert_eq!(&r.read(i, &never).unwrap()[..], &files[0].1[..]);
        assert_eq!(r.password().as_deref(), Some("열쇠"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sevenz_with_hidden_names_needs_password_to_open() {
        let (dir, out, files) = pack("7z-pw", Kind::SevenZ, Some("열쇠"));
        assert!(matches!(password_error(&Reader::open(&out, None).err().unwrap()), Some(PasswordError::Required)));
        assert!(password_error(&Reader::open(&out, Some("틀림")).err().unwrap()).is_some());
        let r = Reader::open(&out, Some("열쇠")).unwrap();
        let i = index_of(&r, "2권/p3.bmp");
        assert_eq!(&r.read(i, &never).unwrap()[..], &files[9 + 3].1[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 7-Zip 기본값처럼 이름은 보이고 내용만 잠긴 7z: 목록은 열리고, 읽을 때 암호를 묻는다.
    #[test]
    fn sevenz_with_visible_names_asks_when_reading() {
        use sevenz_rust2::{encoder_options::AesEncoderOptions, ArchiveEntry, ArchiveWriter, EncoderMethod, Password};
        let dir = tmp("7z-content-pw");
        let out = dir.join("잠금.7z");
        let pages: Vec<Vec<u8>> = (0..4).map(|i| format!("{i}쪽 ").repeat(5_000 + i * 100).into_bytes()).collect();
        let mut w = ArchiveWriter::create(&out).unwrap();
        w.set_encrypt_header(false);
        w.set_content_methods(vec![AesEncoderOptions::new(Password::from("열쇠")).into(), EncoderMethod::LZMA2.into()]);
        let entries: Vec<ArchiveEntry> = (0..4).map(|i| ArchiveEntry::new_file(&format!("{i}.bmp"))).collect();
        let readers: Vec<sevenz_rust2::SourceReader<&[u8]>> = pages.iter().map(|p| sevenz_rust2::SourceReader::new(&p[..])).collect();
        w.push_archive_entries(entries, readers).unwrap();
        w.finish().unwrap();

        let r = Reader::open(&out, None).unwrap();
        assert_eq!(r.entries().len(), 4);
        assert!(r.entries().iter().all(|e| e.encrypted));
        r.keep(0..4);
        let e = r.read(2, &never).unwrap_err();
        assert!(password_error(&e).is_some(), "{e:#}");
        r.set_password(Some("틀림".into()));
        let e = r.read(2, &never).unwrap_err();
        assert!(matches!(password_error(&e), Some(PasswordError::Wrong)), "{e:#}");
        r.set_password(Some("열쇠".into()));
        for i in [3usize, 0, 2, 1] {
            assert_eq!(&r.read(i, &never).unwrap()[..], &pages[i][..]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_can_be_cancelled() {
        let (dir, out, files) = pack("cancel", Kind::TarGz, None);
        let r = Reader::open(&out, None).unwrap();
        let i = index_of(&r, "009.jpg");
        let e = r.read(i, &|| true).unwrap_err();
        assert!(is_cancelled(&e), "{e:#}");
        // 취소한 뒤에도 정상으로 읽힌다
        assert_eq!(&r.read(i, &never).unwrap()[..], &files[8].1[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn many_threads_read_at_once() {
        let (dir, out, files) = pack("threads", Kind::SevenZ, None);
        let r = Reader::open_with_budget(&out, None, 100_000, SPILL_LIMIT).unwrap();
        let idx: Vec<usize> = files.iter().map(|(n, _)| index_of(&r, n)).collect();
        r.keep(idx.iter().copied());
        std::thread::scope(|s| {
            for t in 0..6usize {
                let (r, idx, files) = (&r, &idx, &files);
                s.spawn(move || {
                    for step in 0..files.len() * 2 {
                        let k = (step * (t + 2) + t) % files.len();
                        assert_eq!(&r.read(idx[k], &never).unwrap()[..], &files[k].1[..]);
                    }
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 확장자와 실제 형식이 다른 파일(만화책 파일에 흔하다)은 내용으로 알아본다.
    #[test]
    fn misnamed_archives_are_opened_by_content() {
        let (dir, out, files) = pack("misnamed", Kind::Zip, None);
        for name in ["책.cbr", "책.rar", "책.7z", "책.dat"] {
            let other = dir.join(name);
            std::fs::copy(&out, &other).unwrap();
            assert_eq!(detect(&other), Some(Kind::Zip), "{name}");
            let r = Reader::open(&other, None).unwrap();
            assert_eq!(&r.read(index_of(&r, "003.jpg"), &never).unwrap()[..], &files[2].1[..]);
        }
        // 내용으로 알 수 없으면 확장자를 믿는다
        let odd = dir.join("머리말붙음.cbz");
        std::fs::write(&odd, [b"MZ stub ".repeat(100), std::fs::read(&out).unwrap()].concat()).unwrap();
        assert_eq!(detect(&odd), Some(Kind::Zip));
        assert_eq!(detect(&dir.join("없는파일.cb7")), Some(Kind::SevenZ));
        assert_eq!(detect(&dir.join("없는파일.txt")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_entry_fails_without_stopping_others() {
        let (dir, out, files) = pack("damaged", Kind::Zip, None);
        // 001.jpg는 줄지 않아 그대로 저장돼 있다: 그 내용 한가운데를 망가뜨린다
        let mut bytes = std::fs::read(&out).unwrap();
        let needle = &files[0].1[1000..1016];
        let at = bytes.windows(needle.len()).position(|w| w == needle).unwrap();
        bytes[at] ^= 0xFF;
        std::fs::write(&out, &bytes).unwrap();
        let r = Reader::open(&out, None).unwrap();
        let e = r.read(index_of(&r, "001.jpg"), &never).unwrap_err();
        assert!(password_error(&e).is_none() && !is_cancelled(&e), "{e:#}");
        assert_eq!(&r.read(index_of(&r, "002.jpg"), &never).unwrap()[..], &files[1].1[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// unrar 크레이트(MIT/Apache-2.0)의 견본 파일. RAR은 만들 수 없어 견본으로만 확인한다.
    #[cfg(feature = "rar")]
    #[test]
    fn rar_samples() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let r = Reader::open(&data.join("version.rar"), None).unwrap();
        assert_eq!(r.kind(), Kind::Rar);
        assert_eq!(r.entries()[0].name, "VERSION");
        assert_eq!(&r.read(0, &never).unwrap()[..], b"unrar-0.4.0");
        assert_eq!(&r.read(0, &never).unwrap()[..], b"unrar-0.4.0");

        let r = Reader::open(&data.join("solid.rar"), None).unwrap();
        assert_eq!(r.read(0, &never).unwrap().len() as u64, r.entries()[0].size);

        let r = Reader::open(&data.join("crypted.rar"), None).unwrap();
        assert!(r.entries()[0].encrypted);
        let e = r.read(0, &never).unwrap_err();
        assert!(matches!(password_error(&e), Some(PasswordError::Required)), "{e:#}");
        r.set_password(Some("wrong".into()));
        let e = r.read(0, &never).unwrap_err();
        assert!(matches!(password_error(&e), Some(PasswordError::Wrong)), "{e:#}");
        r.set_password(Some("unrar".into()));
        assert_eq!(r.read(0, &never).unwrap().len() as u64, r.entries()[0].size);
    }
}
