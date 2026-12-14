//! Windows를 시작할 때(로그인할 때) 붙임쪽지 열기. 기본은 꺼짐.
//!
//! Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`에 값 하나. Linux: `~/.config/autostart/` 바로 가기.
//! 켜 두어도 띄울 쪽지가 없으면 창 없이 바로 끝난다(`--startup`).

use anyhow::Result;

#[cfg(windows)]
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const NAME: &str = "LiteSuite 붙임쪽지";

fn command() -> Result<String> {
    Ok(format!("\"{}\" --startup", std::env::current_exe()?.display()))
}

#[cfg(windows)]
pub fn enabled() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN).and_then(|k| k.get_value::<String, _>(NAME)).is_ok()
}

#[cfg(windows)]
pub fn set(on: bool) -> Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN)?;
    if on {
        key.set_value(NAME, &command()?)?;
    } else if key.get_value::<String, _>(NAME).is_ok() {
        key.delete_value(NAME)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn desktop_file() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("autostart").join("litesuite-sticky.desktop"))
}

#[cfg(not(windows))]
pub fn enabled() -> bool {
    desktop_file().is_some_and(|p| p.exists())
}

#[cfg(not(windows))]
pub fn set(on: bool) -> Result<()> {
    let path = desktop_file().ok_or_else(|| anyhow::anyhow!("설정 폴더를 찾지 못했습니다"))?;
    if on {
        std::fs::create_dir_all(path.parent().expect("autostart 폴더"))?;
        std::fs::write(&path, format!("[Desktop Entry]\nType=Application\nName=LiteSuite 붙임쪽지\nExec={}\nX-GNOME-Autostart-enabled=true\n", command()?))?;
    } else if path.exists() {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}
