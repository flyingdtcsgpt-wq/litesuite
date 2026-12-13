//! 이 PC의 자원(코어 수, 남은 메모리). 압축·이미지 변환이 스레드 수와 버퍼 크기를 정할 때 쓴다.

/// 논리 코어 수(최소 1).
pub fn cpu_count() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// 지금 바로 쓸 수 있는 물리 메모리(바이트). 알 수 없으면 2GB로 본다.
pub fn available_memory() -> u64 {
    imp::available().unwrap_or(2 << 30)
}

/// 작업에 써도 되는 메모리: 남은 메모리의 절반, 256MB~8GB 사이.
pub fn memory_budget() -> u64 {
    (available_memory() / 2).clamp(256 << 20, 8 << 30)
}

/// 동시에 처리 중인 작업들의 메모리 어림값 합이 예산을 넘지 않게 막는 문.
/// 예산보다 큰 작업도 혼자서는 통과한다.
///
/// 주의: rayon 작업자 안에서 기다리면 안 된다. 안쪽 병렬 처리가 훔쳐 온 다른 작업이 같은 문 앞에서
/// 멈춰 교착될 수 있다. 문을 지나는 작업은 전용 스레드(`std::thread::scope`)에서 돌린다.
pub struct MemoryGate {
    budget: u64,
    used: std::sync::Mutex<u64>,
    freed: std::sync::Condvar,
}

/// [`MemoryGate::acquire`]로 받은 몫. 버리면 돌려준다.
pub struct Permit<'a>(&'a MemoryGate, u64);

impl MemoryGate {
    pub fn new(budget: u64) -> MemoryGate {
        MemoryGate { budget, used: std::sync::Mutex::new(0), freed: std::sync::Condvar::new() }
    }

    /// 남은 메모리의 절반([`memory_budget`])을 예산으로 삼는다.
    pub fn for_this_pc() -> MemoryGate {
        MemoryGate::new(memory_budget())
    }

    pub fn acquire(&self, cost: u64) -> Permit<'_> {
        let mut used = self.used.lock().unwrap();
        while *used > 0 && *used + cost > self.budget {
            used = self.freed.wait(used).unwrap();
        }
        *used += cost;
        Permit(self, cost)
    }

    /// 지금 쓰고 있는 양(테스트·표시용).
    pub fn in_use(&self) -> u64 {
        *self.used.lock().unwrap()
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.used.lock().unwrap() -= self.1;
        self.0.freed.notify_all();
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    pub fn available() -> Option<u64> {
        let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut st) } != 0).then_some(st.ullAvailPhys)
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn available() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = text.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kb * 1024)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sane_values() {
        assert!(super::cpu_count() >= 1);
        assert!(super::available_memory() > 16 << 20);
        let b = super::memory_budget();
        assert!((256 << 20..=8 << 30).contains(&b));
    }

    #[test]
    fn memory_gate_limits_but_never_blocks_a_lone_job() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let gate = super::MemoryGate::new(100);
        // 예산보다 큰 작업도 혼자면 통과
        drop(gate.acquire(1000));
        let peak = AtomicUsize::new(0);
        let now = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let _p = gate.acquire(40);
                    let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    now.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert!(peak.load(Ordering::SeqCst) <= 2, "동시에 {}개", peak.load(Ordering::SeqCst));
        assert_eq!(gate.in_use(), 0);
    }
}
