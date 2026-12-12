// unrar_sys 0.5.x의 build.rs는 호스트 기준(cfg!(windows))으로 isnt.cpp를 넣거나 빼므로,
// Linux에서 windows-gnu로 크로스 빌드하면 WinNT()/IsWindows11OrGreater() 정의가 빠진다.
// 그 경우에만 lite-zip의 build.rs가 이 파일을 컴파일해 채운다. (isnt.cpp의 비-MSVC 경로와 같은 동작)
#include <windows.h>

typedef LONG (WINAPI *RtlGetVersionFn)(OSVERSIONINFOW *);

static void real_version(DWORD *major, DWORD *minor, DWORD *build) {
  OSVERSIONINFOW v = {};
  v.dwOSVersionInfoSize = sizeof(v);
  HMODULE nt = GetModuleHandleW(L"ntdll.dll");
  RtlGetVersionFn f = nt ? (RtlGetVersionFn)(void *)GetProcAddress(nt, "RtlGetVersion") : nullptr;
  if (f && f(&v) == 0) {
    *major = v.dwMajorVersion; *minor = v.dwMinorVersion; *build = v.dwBuildNumber;
  } else {
    *major = 6; *minor = 2; *build = 9200;
  }
}

DWORD WinNT() {
  DWORD ma, mi, b;
  real_version(&ma, &mi, &b);
  return ma * 0x100 + mi;
}

bool IsWindows11OrGreater() {
  DWORD ma, mi, b;
  real_version(&ma, &mi, &b);
  return ma > 10 || (ma == 10 && b >= 22000);
}
