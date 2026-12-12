fn main() {
    println!("cargo:rerun-if-changed=../../compat/unrar_isnt_shim.cpp");
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    let rar = std::env::var("CARGO_FEATURE_RAR").is_ok();
    if rar && target_windows && !host_windows {
        // 정적 라이브러리로 넣으면 링크 순서상 unrar_sys보다 앞에 와서 무시되므로 오브젝트 파일을 직접 링크한다
        let objs = cc::Build::new().cpp(true).file("../../compat/unrar_isnt_shim.cpp").compile_intermediates();
        for o in objs {
            println!("cargo:rustc-link-arg-bins={}", o.display());
        }
        println!("cargo:rustc-link-lib=powrprof");
        println!("cargo:rustc-link-lib=shell32");
    }
}
