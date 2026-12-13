# LiteSuite

상주 프로세스 없이 쓰는 가벼운 개인 유틸리티 모음입니다. **얇은 허브 + 독립 파일 도구 + 폴더 기반 기록 앱** 구조입니다.
모듈은 각각 혼자 실행되는 exe이고, 파일 경로를 넘겨 받는 방식(명령줄·우클릭·작업 바구니)으로 서로 연결됩니다.
트레이 아이콘, 서비스, 백그라운드 감시는 없습니다. 동기화는 앱을 열 때, 닫을 때, 또는 직접 눌렀을 때만 돕니다.

Rust와 egui로 만들었습니다. exe 하나가 10~12MB(zip으로 4~5MB) 정도이고, 설치 없이 폴더째 복사해서 씁니다.

## 구현 현황 (1·2·3단계)

| 모듈 | exe | 상태 | 주요 기능 |
|---|---|---|---|
| 허브 | `lite-hub` | ✅ | 모듈 설치·삭제·업데이트, 확장자 연결과 우클릭 메뉴, 공용 엔진(PDFium·FFmpeg·libmpv) 내려받기, 작업 바구니, 동기화 설정 |
| 압축 | `lite-zip` | ✅ | ZIP/7Z/TAR/TGZ 만들기·풀기, RAR 풀기, AES-256 암호, 압축 안 미리보기(텍스트·이미지), 한글(CP949) 파일 이름, 여러 파일 우클릭을 한 번에 처리 |
| 이미지 뷰어 | `lite-view` | ✅ | 폴더 넘겨보기, 이웃 이미지 미리 불러오기, EXIF, 회전·자르기 후 저장, 전체 화면, 다른 모듈로 보내기 |
| 이미지 최적화 | `lite-imgopt` | ✅ | WebP/JPG/PNG 변환, 크기 줄이기, 압축, 워터마크, 메타데이터 제거, 프리셋, 병렬 처리 |
| PDF 도구 | `lite-pdf` | ✅ | 합치기·나누기·순서 바꾸기·회전·삭제, 이미지→PDF, 이미지 추출, 썸네일, 보기, 암호 PDF 열기, 주석(형광펜·밑줄·취소선·펜·도형·화살표·글자), 서명 |
| 메모 | `lite-memo` | ✅ | 텍스트·마크다운, 스크래치패드, 미리보기, 자동 저장, 디스크 변경 감지와 충돌 처리, 열고 닫을 때 동기화 |
| 워크스페이스 | `lite-workspace` | ✅ 2단계 | 문서(위키 링크·할 일)·달력(일정·반복·일기)·마인드맵·가계부. 메모와 같은 폴더의 평문 파일, 워크스페이스 동기화 |
| HWP 뷰어 | `lite-hwp` | ✅ 2단계 | HWP(5.x)·HWPX 보기(표·병합·배경·각주·그림), 찾기, 텍스트 복사, PDF(글꼴 내장)·PNG·TXT로 내보내기. 편집 없음 |
| 미디어 변환 | `lite-media` | ✅ 2단계 | MP4(H.264/H.265)·WebM·GIF·MP3·M4A·Opus·FLAC·WAV 변환, 무손실 자르기·이어붙이기, 음량 평준화, 잡음 제거, 오디오 추출 (FFmpeg) |
| 미디어 플레이어 | `lite-player` | ✅ 2단계 | 영상·음악 재생, 재생 목록, 자막 불러오기·싱크, 구간 반복(A-B), 배속, 프레임 이동, 장면 저장, 이어 보기 (libmpv) |
| 화면 캡처 | `lite-capture` | ✅ 3단계 | 영역·창·전체 화면·스크롤 캡처(돋보기, 창 자동 인식), 펜·형광펜·사각형·원·화살표·글자·번호·모자이크·자르기, 되돌리기, 클립보드·저장·보내기, 화면 글자 읽기(OCR) |
| 중복·이름 정리 | `lite-dedup` | ✅ 3단계 | 내용이 같은 파일(크기→앞부분→전체 해시)·비슷한 이미지 찾아 휴지통으로, 일괄 이름 바꾸기(번호·날짜·찍은 날·찾아 바꾸기·정규식, 미리보기·되돌리기) |

### PDF 주석·서명 쓰는 법

- 페이지 위 도구 막대에서 형광펜·밑줄·취소선·펜·사각형·원·화살표·글자·서명을 고릅니다.
  **형광펜·밑줄·취소선**은 글자 위를 끌면 줄 단위로 글자에 딱 맞춰지고, 글자가 없는 곳(스캔본 등)에서는 끈 영역에 칠해집니다.
- **글자**: 누른 곳에 입력 칸이 뜹니다. Enter로 넣고 Shift+Enter로 줄을 바꿉니다. 넣은 글자를 다시 누르면 고칠 수 있습니다.
- **고르기** 도구로 주석을 눌러 옮기고 Delete로 지웁니다. Ctrl+Z/Ctrl+Y로 되돌립니다. Esc는 그리기 취소 → 선택 해제 → 고르기 도구 순입니다.
- **서명**: 오른쪽 패널에서 [새로 그리기]로 마우스·펜으로 쓰거나, [이미지에서…]로 종이에 쓴 서명 사진을 불러옵니다(흰 배경은 투명해집니다).
  저장한 서명을 고르고 페이지를 누르면 찍히고, 모서리 손잡이로 크기를 바꿉니다. 서명은 `local/pdf/signatures`에 PNG로 남습니다.
- 저장하면 주석은 표준 PDF 주석으로 들어가 다른 PDF 프로그램에서도 보이고 고칠 수 있습니다.
  **굳혀 저장**을 켜면 주석이 페이지 내용으로 합쳐져 지울 수 없게 됩니다. 서명은 언제나 굳혀 저장됩니다.
- 이 서명은 손글씨 그림이며, 인증서를 쓰는 전자 서명(디지털 서명)은 아닙니다.
- 이미 PDF에 있던 주석은 그대로 보이고 저장할 때 유지되지만, 이 프로그램에서 고치거나 지울 수는 없습니다.

### 화면 캡처 쓰는 법

- 처음 화면에서 [영역]·[창]·[전체 화면]·[스크롤]·[글자 읽기]를 누르면 창이 숨고 화면을 찍은 뒤 선택 화면이 뜹니다.
  끌어서 영역을 고르고, 그냥 누르면 마우스 아래 창이 찍힙니다. Esc나 오른쪽 클릭은 취소입니다.
- **스크롤 캡처**는 고른 영역에 마우스 휠을 자동으로 굴리며 이어 찍습니다. 끝에 닿거나 Esc를 누르면 멈춥니다.
  고정된 머리글·바닥글은 한 번만 들어갑니다.
- 찍은 뒤에는 편집기에서 표시를 넣습니다. 단축키는 P(펜)·H(형광펜)·R(사각형)·E(원)·A(화살표)·T(글자)·N(번호)·M(모자이크)·C(자르기),
  Ctrl+Z/Y, Ctrl+C(복사), Ctrl+S(저장 폴더에 바로 저장), Ctrl+Shift+S(다른 이름으로)입니다.
- **바로 가기 키**: 상주 프로그램이 없으므로 Windows 바로 가기 키를 씁니다.
  `lite-capture.exe`의 바로 가기를 만들고, 대상 끝에 ` --region`(또는 `--window`, `--full`, `--scroll`, `--ocr`)을 붙입니다.
  그다음 [속성 ▸ 바로 가기 키]에서 `Ctrl+Alt+A` 같은 키를 정합니다. 바로 가기는 시작 메뉴나 바탕 화면에 있어야 키가 동작합니다.
- **글자 읽기(OCR)**: Windows 10/11은 내장 글자 인식을 씁니다. 한국어가 안 되면 [설정 ▸ 시간 및 언어 ▸ 언어 ▸ 한국어 ▸ 언어 옵션]에서
  "광학 문자 인식"을 설치하세요. Tesseract가 설치되어 있으면 언어 목록에 함께 나옵니다.
  Linux·macOS는 Tesseract를 씁니다(`apt install tesseract-ocr tesseract-ocr-kor`).
- 이미지 뷰어의 [보내기 ▸ 표시·모자이크 넣기]나 탐색기 우클릭 **LiteSuite: 표시·모자이크 넣기**로 기존 이미지도 편집할 수 있습니다.

### 공용 엔진

무거운 엔진은 exe에 넣지 않고, 허브의 **공용 엔진** 탭에서 한 번 받아 여러 모듈이 같이 씁니다(`<데이터>\engines\<id>\`).

| 엔진 | 쓰는 모듈 | 받는 곳 (Windows) | 크기 |
|---|---|---|---|
| PDFium | PDF 도구(미리보기), HWP 뷰어(PNG 내보내기) | bblanchon/pdfium-binaries | 약 5MB |
| FFmpeg | 미디어 변환 | BtbN/FFmpeg-Builds (GPL) | 약 200MB(압축) |
| libmpv | 미디어 플레이어 | shinchiro/mpv-winbuild-cmake | 약 30MB(압축) |
| Tesseract (선택) | 화면 캡처 OCR | 직접 설치(UB-Mannheim). Windows는 내장 OCR이 있어 없어도 됨 | — |

Linux·macOS에서는 FFmpeg와 libmpv를 시스템 패키지(예: `apt install ffmpeg libmpv2`)로 설치하면 그대로 찾아 씁니다.
exe 옆에 `ffmpeg.exe`나 `libmpv-2.dll`을 직접 두어도 됩니다.

## 빠른 시작 (Windows)

1. `LiteSuite-<버전>-win64.zip`을 아무 폴더에 풉니다.
   USB 같은 곳에서 휴대용으로 쓰려면 같은 폴더에 빈 `portable.flag` 파일을 만듭니다.
2. `lite-hub.exe`를 실행합니다.
   - **공용 엔진** 탭에서 필요한 엔진을 설치합니다(모두 GitHub에서 받음).
     PDFium은 PDF 미리보기·썸네일과 HWP→PNG에, FFmpeg는 미디어 변환에, libmpv는 플레이어에 씁니다.
     PDF 합치기·나누기, HWP 보기·PDF 내보내기는 엔진 없이도 됩니다.
   - **연결·우클릭** 탭에서 확장자 연결과 탐색기 우클릭 메뉴를 켭니다. 관리자 권한이 필요 없습니다(HKCU에 기록).
     Windows 10/11은 프로그램이 기본 앱을 직접 바꾸지 못하게 막습니다. 그래서 허브는 "기본 앱 설정 열기" 버튼만 제공합니다.
   - **동기화** 탭에서 클라우드 폴더를 지정합니다(예: OneDrive나 Dropbox 안의 `LiteSuite` 폴더).
3. 탐색기에서 파일을 여러 개 고르고 우클릭 → **LiteSuite: 압축하기**, **여기에 풀기**, **PDF로 합치기**, **이미지 최적화**,
   **미디어 변환**, **플레이어로 재생**, **중복 파일 찾기**, **이름 일괄 바꾸기**를 씁니다.

### 예시 흐름

압축 풀기 → 뷰어에서 고르기 → 일괄 리사이즈·최적화 → PDF로 합치기 → 암호 걸어 다시 압축

- `lite-zip`: [여기에 풀기]
- `lite-view`: 넘겨보며 고른 뒤 [보내기 ▸ 이미지 최적화]
- `lite-imgopt`: 프리셋 "웹용 1600px"로 실행한 뒤 [결과 보내기 ▸ PDF로 합치기]
- `lite-pdf`: 순서를 정리하고 저장한 뒤 [보내기 ▸ 압축하기]
- `lite-zip`: 7Z와 암호를 고르고 [압축]

HWP 문서는 `lite-hwp`에서 [내보내기 ▸ PDF 도구에서 열기]로 바로 PDF 도구에 넘길 수 있습니다.

중간에 아무 창에서나 **바구니에 담기**를 하면, 허브의 작업 바구니에 파일을 모아 두었다가 한꺼번에 보낼 수 있습니다.

## 명령줄

파일 도구는 GUI 없이도 쓸 수 있습니다(콘솔에서 실행하면 출력이 보입니다).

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
lite-hwp --to-pdf 결과.pdf 문서.hwp
lite-hwp --to-txt - 문서.hwpx
lite-hwp --to-png 출력폴더 문서.hwp 150
lite-player 영상.mp4 자막.srt
lite-capture --region                     (바로 영역 캡처: --window --full --scroll --ocr, --delay 3)
lite-capture grab 화면.png [--delay 3]
lite-capture ocr 캡처.png [--lang ko]
lite-capture langs
lite-dedup dups 사진폴더 [--min 10k] [--ext jpg,png]
lite-dedup similar 사진폴더 [--threshold 10]
lite-dedup rename --template "여행_{n:3}_{taken:%Y%m%d}" [--dry-run] *.jpg
lite-dedup undo
lite-hub sync [--scope settings|presets|workspace]
lite-hub engine install pdfium|ffmpeg|mpv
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

플레이어는 OpenGL(glow) 렌더러를 쓰기 때문에 별도 작업 공간입니다(기능이 섞여 다른 모듈의 eframe API가 바뀌지 않도록).

```bash
cargo build --release --manifest-path apps/player/Cargo.toml --target-dir target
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
- FFmpeg(BtbN GPL 빌드)와 libmpv는 별도 프로그램으로 내려받아 실행·동적 로드만 합니다. LiteSuite에 포함되지 않습니다.
- HWP 뷰어는 한컴의 공개 문서 형식(HWP 5.0, OWPML) 설명을 바탕으로 새로 만들었습니다. 내보낸 PDF에는 시스템 글꼴(맑은 고딕 등)의 쓰인 글자만 내장됩니다.
- RAR 풀기는 unrar 소스(RARLAB 라이선스: 풀기만 허용)를 씁니다. RAR로 압축하는 기능은 없습니다.
