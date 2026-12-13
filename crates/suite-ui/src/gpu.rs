//! GPU 설정. wgpu 기본값은 게임·3D 앱 기준이라 작은 유틸리티 창에는 과하다. 세 가지를 바꾼다.
//!
//! 1. **그래픽 API 하나만 올린다.** 기본은 쓸 수 있는 API(Vulkan·DX12·OpenGL)를 모두 초기화한 뒤 고르는데,
//!    그 과정에서 API마다 그래픽 드라이버가 통째로 올라온다. 소프트웨어 렌더러(lavapipe)로 잰 값으로
//!    메모리가 약 21MB(RSS 149→128MB) 줄고 스레드가 24→15개가 됐다. 시작 시간 차이는 10ms 안팎이었다.
//!    그래서 플랫폼 기본 API(Windows는 DX12)에서 하드웨어 GPU를 찾으면 그것만 쓰고, 못 찾을 때만
//!    예전처럼 전부 살핀다. (실제 GPU 드라이버에서는 재지 못했다. 드라이버가 더 크므로 차이도 더 클 것으로 본다.)
//! 2. **저전력 GPU를 고른다.** 기본은 "고성능"이라 노트북에서 외장 GPU를 깨운다(시작이 느려지고
//!    배터리를 쓴다). 2D 화면에는 내장 GPU로 충분하다.
//! 3. **GPU 메모리를 작게 잡는다.** 기본은 128MB(+업로드용 64MB) 덩어리로 잡아서 글꼴 아틀라스 하나만
//!    올려도 그만큼을 쓴다. 8MB(+4MB)에서 시작해 필요할 때만 늘린다. 내장 GPU에서는 이것이 곧 시스템 메모리다.
//!
//! 문제가 생기면 환경 변수로 바꿀 수 있다. `WGPU_BACKEND=vulkan`(또는 `dx12`, `gl`, 쉼표로 여러 개)을
//! 주면 1번을 건너뛰고 그 API들만 살핀다. `WGPU_POWER_PREF=high`는 고성능 GPU를 고른다.

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew, WgpuSetupExisting};
use eframe::wgpu;
use std::sync::Arc;

pub(crate) fn configure(cfg: &mut WgpuConfiguration) {
    let WgpuSetup::CreateNew(setup) = &mut cfg.wgpu_setup else { return };
    setup.power_preference = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::LowPower);
    let base = setup.device_descriptor.clone();
    setup.device_descriptor = Arc::new(move |adapter| wgpu::DeviceDescriptor { memory_hints: wgpu::MemoryHints::MemoryUsage, ..base(adapter) });
    if let Some(existing) = single_backend(setup) {
        cfg.wgpu_setup = WgpuSetup::Existing(existing);
    }
}

/// 이 플랫폼의 기본 그래픽 API.
fn native_backend() -> wgpu::Backends {
    if cfg!(windows) {
        wgpu::Backends::DX12
    } else if cfg!(target_vendor = "apple") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::VULKAN
    }
}

/// 기본 API 하나로만 장치를 만든다. 하드웨어 GPU가 없거나 실패하면 None → 호출한 쪽이 모든 API를 살핀다.
fn single_backend(setup: &WgpuSetupCreateNew) -> Option<WgpuSetupExisting> {
    // 사용자가 직접 고른 경우는 그대로 따른다(문제가 생겼을 때의 비상구)
    if wgpu::Backends::from_env().is_some() {
        return None;
    }
    let backend = native_backend();
    let desc = &setup.instance_descriptor;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: backend,
        flags: desc.flags,
        backend_options: desc.backend_options.clone(),
        memory_budget_thresholds: desc.memory_budget_thresholds,
        display: None,
    });
    let adapters = pollster::block_on(instance.enumerate_adapters(backend));
    let kinds: Vec<wgpu::DeviceType> = adapters.iter().map(|a| a.get_info().device_type).collect();
    let adapter = adapters.into_iter().nth(pick(&kinds, setup.power_preference)?)?;
    let (device, queue) = pollster::block_on(adapter.request_device(&(setup.device_descriptor)(&adapter))).ok()?;
    Some(WgpuSetupExisting { instance, adapter, device, queue })
}

/// 전원 설정에 맞는 하드웨어 GPU. 소프트웨어 렌더러뿐이면 None(다른 API에 하드웨어가 있을 수 있다).
fn pick(kinds: &[wgpu::DeviceType], pref: wgpu::PowerPreference) -> Option<usize> {
    use wgpu::{DeviceType as D, PowerPreference as P};
    let rank = |kind: D| match (pref, kind) {
        (_, D::Cpu) => None,
        (P::LowPower, D::IntegratedGpu) | (P::HighPerformance, D::DiscreteGpu) => Some(0),
        (P::LowPower, D::DiscreteGpu) | (P::HighPerformance, D::IntegratedGpu) => Some(1),
        (P::None, D::IntegratedGpu | D::DiscreteGpu) => Some(0),
        (_, D::VirtualGpu) => Some(2),
        (_, D::Other) => Some(3),
    };
    kinds.iter().enumerate().filter_map(|(i, k)| Some((rank(*k)?, i))).min().map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::{DeviceType as D, PowerPreference as P};

    #[test]
    fn picks_hardware_by_power_preference() {
        let laptop = [D::DiscreteGpu, D::IntegratedGpu, D::Cpu];
        assert_eq!(pick(&laptop, P::LowPower), Some(1), "노트북에서는 내장 GPU");
        assert_eq!(pick(&laptop, P::HighPerformance), Some(0));
        assert_eq!(pick(&laptop, P::None), Some(0), "지정이 없으면 드라이버가 준 순서");
        assert_eq!(pick(&[D::DiscreteGpu], P::LowPower), Some(0), "외장 GPU뿐이면 그것을 쓴다");
        assert_eq!(pick(&[D::Cpu, D::VirtualGpu], P::LowPower), Some(1), "가상 머신의 GPU도 쓴다");
        // 소프트웨어 렌더러뿐이면 이 API는 포기하고 다른 API를 살피게 한다
        assert_eq!(pick(&[D::Cpu], P::LowPower), None);
        assert_eq!(pick(&[], P::LowPower), None);
    }
}
