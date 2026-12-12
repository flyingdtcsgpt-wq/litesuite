# LiteSuite

상주 프로세스 없이 쓰는 가벼운 개인 유틸리티 모음입니다. **얇은 허브 + 독립 파일 도구 + 폴더 기반 기록 앱** 구조입니다.
모듈은 각각 혼자 실행되는 exe이고, 파일 경로를 넘겨 받는 방식(명령줄·우클릭·작업 바구니)으로 서로 연결됩니다.
트레이 아이콘, 서비스, 백그라운드 감시는 없습니다. 동기화는 앱을 열 때, 닫을 때, 또는 직접 눌렀을 때만 돕니다.

Rust와 egui로 만들었습니다. exe 하나가 10~12MB(zip으로 4~5MB) 정도이고, 설치 없이 폴더째 복사해서 씁니다.

## 1단계 구현 현황

| 모듈 | exe | 상태 | 주요 기능 |
|---|---|---|---|
| 허브 | `lite-hub` | ✅ | 모듈 설치·삭제·업데이트, 확장자 연결과 우클릭 메뉴, 공용 엔진(PDFium) 내려받기, 작업 바구니, 동기화 설정 |
| 압축 | `lite-zip` | ✅ | ZIP/7Z/TAR/TGZ 만들기·풀기, RAR 풀기, AES-256 암호, 압축 안 미리보기(텍스트·이미지), 한글(CP949) 파일 이름, 여러 파일 우클릭을 한 번에 처리 |
| 이미지 뷰어 | `lite-view` | ✅ | 폴더 넘겨보기, 이웃 이미지 미리 불러오기, EXIF, 회전·자르기 후 저장, 전체 화면, 다른 모듈로 보내기 |
| 이미지 최적화 | `lite-imgopt` | ✅ | WebP/JPG/PNG 변환, 크기 줄이기, 압축, 워터마크, 메타데이터 제거, 프리셋, 병렬 처리 |
| PDF 도구 | `lite-pdf` | ✅ (주석 제외) | 합치기·나누기·순서 바꾸기·회전·삭제, 이미지→PDF, 이미지 추출, 썸네일, 보기, 암호 PDF 열기 |
| 메모 | `lite-memo` | ✅ | 텍스트·마크다운, 스크래치패드, 미리보기, 자동 저장, 디스크 변경 감지와 충돌 처리, 열고 닫을 때 동기화 |

2단계(통합 워크스페이스, HWP 뷰어, 미디어 플레이어, 미디어 변환)와 3단계(캡처+OCR, 중복 찾기·일괄 이름 바꾸기)는
카탈로그에만 등록되어 있습니다. 허브에서는 "준비 중"으로 보입니다. PDF 주석·서명·형광펜도 아직 만들지 않았습니다.

## 빠른 시작 (Windows)

1. `LiteSuite-<버전>-win64.zip`을 아무 폴더에 풉니다.
   USB 같은 곳에서 휴대용으로 쓰려면 같은 폴더에 빈 `portable.flag` 파일을 만듭니다.
2. `lite-hub.exe`를 실행합니다.
   - **공용 엔진** 탭에서 PDFium을 설치합니다. PDF 미리보기와 썸네일에 씁니다(약 5MB, GitHub에서 받음).
     PDF 합치기·나누기 같은 페이지 작업은 PDFium 없이도 됩니다.
   - **연결·우클릭** 탭에서 확장자 연결과 탐색기 우클릭 메뉴를 켭니다. 관리자 권한이 필요 없습니다(HKCU에 기록).
     Windows 10/11은 프로그램이 기본 앱을 직접 바꾸지 못하게 막습니다. 그래서 허브는 "기본 앱 설정 열기" 버튼만 제공합니다.
   - **동기화** 탭에서 클라우드 폴더를 지정합니다(예: OneDrive나 Dropbox 안의 `LiteSuite` 폴더).
3. 탐색기에서 파일을 여러 개 고르고 우클릭 → **LiteSuite: 압축하기**, **여기에 풀기**, **PDF로 합치기**, **이미지 최적화**를 씁니다.

### 예시 흐름

압축 풀기 → 뷰어에서 고르기 → 일괄 리사이즈·최적화 → PDF로 합치기 → 암호 걸어 다시 압축

- `lite-zip`: [여기에 풀기]
- `lite-view`: 넘겨보며 고른 뒤 [보내기 ▸ 이미지 최적화]
- `lite-imgopt`: 프리셋 "웹용 1600px"로 실행한 뒤 [결과 보내기 ▸ PDF로 합치기]
- `lite-pdf`: 순서를 정리하고 저장한 뒤 [보내기 ▸ 압축하기]
- `lite-zip`: 7Z와 암호를 고르고 [압축]

중간에 아무 창에서나 **바구니에 담기**를 하면, 허브의 작업 바구니에 파일을 모아 두었다가 한꺼번에 보낼 수 있습니다.

## 명령줄

모든 모듈은 GUI 없이도 쓸 수 있습니다(콘솔에서 실행하면 출력이 보입니다).

```
lite-zip a -o 결과.7z -p 암호 -l 9 폴더 파일들...
lite-zip x 묶음.zip [-o 대상폴더] [-p 암호]
lite-zip l 묶음.rar
lite-imgopt run --preset 웹용 -f webp -q 80 --max 1600x1600 --out 출력폴더 *.jpg
lite-pdf merge a.pdf b.pdf -o 합본.pdf
lite-pdf img2pdf *.jpg -o 앨범.pdf
lite-pdf split 문서.pdf --ranges "1-3,5,8-" -o 출력폴더
lite-pdf rotate 문서.pdf 90 --pages 2-4
lite-pdf images 문서.pdf -o 이미지폴더
lite-hub sync [--scope settings|presets|workspace]
lite-hub engine install pdfium
lite-hub module install imgopt --from \\서버\packages
lite-hub assoc export 연결.reg
lite-hub basket add 파일...
```

각 명령의 자세한 옵션은 `lite-<모듈> --help`로 볼 수 있습니다.

## 빌드

```bash
cargo test --workspace
```

```bash
cargo build --release
```

```bash
scripts/package.sh x86_64-pc-windows-gnu
```

Linux에서 Windows용으로 크로스 빌드하려면 `mingw-w64`와 `rustup target add x86_64-pc-windows-gnu`가 필요합니다.
`package.sh`는 `dist/`에 두 가지를 만듭니다.
- 포터블 번들(폴더와 zip)
- 허브용 패키지 원본(`packages/index.json`과 모듈별 zip)

`packages/` 폴더를 공유 폴더에 두고 허브의 "패키지 원본"으로 지정하면, 여러 PC에서 모듈을 설치하고 업데이트할 수 있습니다.

설계, 데이터 위치, 모듈 사이 규약, 동기화 규칙은 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)에 있습니다.

## 라이선스 메모

- PDFium은 BSD-3 라이선스입니다. 허브가 내려받을 때 `LICENSE.txt`를 함께 저장합니다.
- RAR 풀기는 unrar 소스(RARLAB 라이선스: 풀기만 허용)를 씁니다. RAR로 압축하는 기능은 없습니다.
