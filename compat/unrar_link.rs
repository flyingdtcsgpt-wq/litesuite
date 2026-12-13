// RAR을 푸는 실행 파일(lite-zip, lite-view)의 build.rs가 `include!`로 불러 쓴다.
//
// unrar_sys 0.5.x의 build.rs는 호스트 기준으로 isnt.cpp를 넣거나 빼므로, 리눅스에서 windows-gnu로
// 교차 빌드하면 WinNT()/IsWindows11OrGreater() 정의가 빠진다. 그때만 compat/unrar_isnt_shim.cpp를
// 컴파일해 채운다. 링크 인자는 의존 크레이트에서 넘어오지 않으므로 실행 파일마다 이 과정을 거쳐야 한다.
fn link_unrar_shim() {
    let shim = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/unrar_isnt_shim.cpp");
    println!("cargo:rerun-if-changed={}", shim.display());
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    let rar = std::env::var("CARGO_FEATURE_RAR").is_ok();
    if rar && target_windows && !host_windows {
        // 정적 라이브러리로 넣으면 링크 순서상 unrar_sys보다 앞에 와서 무시되므로 오브젝트 파일을 직접 링크한다
        let objs = cc::Build::new().cpp(true).file(&shim).compile_intermediates();
        for o in objs {
            println!("cargo:rustc-link-arg-bins={}", o.display());
        }
        println!("cargo:rustc-link-lib=powrprof");
        println!("cargo:rustc-link-lib=shell32");
    }
}
