# LiteSuite 설계 문서

## 1. 원칙

- **상주 없음.** 트레이, 서비스, 파일 감시가 없습니다. 모든 작업은 사용자가 창을 열었거나 우클릭했을 때만 일어납니다.
- **모듈 = 독립 exe.** 모듈끼리는 서로의 코드를 링크하지 않습니다. 넘겨주는 것은 *파일 경로*뿐입니다.
  공용 코드(`suite-core`, `suite-ui`)는 각 exe에 정적으로 들어갑니다.
- **허브는 얇게.** 허브가 하는 일은 설치·연결·엔진·바구니·동기화 설정입니다. 허브가 없어도 각 모듈은 혼자 동작합니다.
- **큰 엔진은 공유.** PDFium, FFmpeg, libmpv는 `engines/`에 한 번만 받아 둡니다. 여러 모듈이 같이 씁니다(10절).

## 2. 저장소 구성

```
crates/suite-core   경로·설정·카탈로그·바구니·handoff·동기화·엔진 위치·시스템 글꼴 찾기 (GUI 없음, 테스트 포함)
crates/suite-ui     egui 공통: 한글 글꼴, 파일 대화상자, 끌어놓기, "보내기" 메뉴, 토스트, 단축키 판정
apps/hub            lite-hub
apps/zip            lite-zip     archive.rs(엔진) + gui.rs + main.rs(CLI)
apps/view           lite-view    loader.rs(백그라운드 디코딩) + ui.rs
apps/imgopt         lite-imgopt  engine.rs + gui.rs
apps/pdf            lite-pdf     ops.rs(lopdf, 페이지 작업) + render.rs(PDFium, 그리기·글자 위치)
                                 + annot.rs(주석 모델·좌표 변환·외관 스트림) + annot_ui.rs(도구·페이지 위 편집) + sign.rs(서명 보관·래스터화)
apps/memo           lite-memo    doc.rs(인코딩·충돌) + markdown.rs
apps/workspace      lite-workspace  문서·달력·마인드맵·가계부(평문 파일)
apps/hwp            lite-hwp     hwp5.rs(OLE)·hwpx.rs(zip/XML) → model.rs → layout.rs(쪽 나누기) → 화면(gui.rs)·pdfout.rs
apps/media          lite-media   ff.rs(ffprobe·인자 만들기·진행률) + gui.rs
apps/player         lite-player  mpv.rs(libmpv 동적 로드·렌더 API) + gui.rs   ※ 별도 cargo 작업 공간
apps/capture        lite-capture grab.rs(GDI·X11 화면/창 목록·휠 입력) + stitch.rs(스크롤 이어 붙이기) + render.rs(tiny-skia 주석 굽기)
                                 + ocr.rs(Windows.Media.Ocr / Tesseract) + tiles.rs(큰 이미지 텍스처 나누기) + gui.rs
apps/dedup          lite-dedup   scan.rs(크기→앞 64KB→전체 blake3) + similar.rs(dHash) + rename.rs(템플릿·두 단계 이름 바꾸기·되돌리기) + gui.rs
scripts/package.sh  번들과 패키지 원본 만들기
```

## 3. 데이터 위치

루트는 다음 순서로 정합니다.
1. 환경 변수 `LITESUITE_HOME`
2. exe 옆에 `portable.flag`가 있으면 `exe폴더\data`
3. 그 외에는 `%APPDATA%\LiteSuite`

| 경로 | 동기화 | 내용 |
|---|---|---|
| `config/<모듈>.json` | ✅ settings | 모듈별 설정. `modules.json`(설치 목록), `hub.json` 포함 |
| `presets/<모듈>/<이름>.json` | ✅ presets | 압축·이미지 최적화 프리셋 등 |
| `workspace/` (위치 바꿀 수 있음) | ✅ workspace | 메모(.md/.txt). 2단계 워크스페이스와 같은 폴더를 씁니다 |
| `local/` | ❌ | `sync.json`(원격 경로·기기 이름), `sync-state/`(3-way 기준), `locks/`, `assoc.json`, `workspace.json` |
| `engines/<id>/` | ❌ | pdfium.dll, ffmpeg.exe·ffprobe.exe, libmpv-2.dll + LICENSE.txt |
| `local/player/watch_later/` | ❌ | 플레이어 이어 보기 위치 |
| `modules/<id>/` | ❌ | 허브가 설치한 모듈 exe |
| `collect/` | ❌ | 여러 파일 우클릭 모으기용 임시 목록 |
| `trash/` | ❌ | 동기화로 지워지거나 밀려난 파일의 사본 |
| `basket.json` | ❌ | 작업 바구니 |

## 4. 모듈 사이 규약 (handoff)

모든 모듈은 같은 명령줄 형식을 받습니다.

```
lite-<id> [하위명령] [파일...] [--basket] [--from <보낸 모듈 id>] [--collect <동작> <파일>]
```

- **파일 넘기기:** `lite-pdf img2pdf a.jpg b.jpg --from view`처럼 넘깁니다.
  각 모듈의 "보내기" 메뉴(`suite_ui::send_to_menu`)가 대상 exe를 찾아 분리 실행(detached)합니다.
  exe는 `modules/<id>/`를 먼저 찾고, 없으면 같은 폴더에서 찾습니다.
- **`--basket`:** 바구니에 담긴 파일 전부를 입력으로 씁니다.
- **`--collect`:** 탐색기는 여러 파일을 우클릭하면 파일마다 프로세스를 하나씩 띄웁니다(`MultiSelectModel=Player`여도 경우에 따라 그렇습니다).
  그래서 각 프로세스는 `collect/<동작>.list`에 자기 경로를 덧붙이고 리더 잠금을 시도합니다.
  잠금을 얻은 하나만 목록이 350ms 동안 변하지 않을 때까지 기다린 뒤, 전체 목록으로 작업합니다. 나머지는 바로 끝납니다.
  (테스트 `collect_gathers_all_into_one_leader`: 스레드 6개 → 리더 1개, 파일 6개)

### 작업 바구니 `basket.json`

```json
{ "version": 1, "items": [ { "path": "C:\\a.jpg", "added_at": 1765000000, "source": "view" } ] }
```

모든 쓰기는 `local/locks/basket.lock`(30초 지나면 무효)을 잡은 상태에서 임시 파일에 쓴 뒤 rename으로 바꿉니다.

## 5. 동기화

- **대상:** 범위(scope)는 `settings`(config/), `presets`, `workspace` 세 가지입니다.
  큰 파일(기본 20MB 초과)과 차단 확장자(동영상, 압축 파일 등)는 건너뜁니다.
- **방식:** 로컬 폴더와 원격 폴더(클라우드 동기화 폴더나 NAS)를 3-way로 비교합니다.
  기준은 지난번 동기화 때의 파일별 blake3 해시이고, `local/sync-state/<기기>-<범위>.json`에 둡니다.
  | 로컬 | 원격 | 결과 |
  |---|---|---|
  | 바뀜 | 그대로 | push |
  | 그대로 | 바뀜 | pull |
  | 지움 | 그대로 | 원격 삭제 (원격 `.sync/trash/`에 보관) |
  | 그대로 | 지움 | 로컬 삭제 (`trash/`에 보관) |
  | 바뀜 | 바뀜 | **충돌** |
- **충돌 처리:**
  - `workspace`: 둘 다 남깁니다. 로컬 쪽을 `이름 (충돌 사본 <기기> <날짜>).md`로 바꾸고 원격 쪽을 가져옵니다.
  - `settings`/`presets`: 수정 시각이 최신인 쪽이 이깁니다. 진 쪽은 trash로 갑니다.
- **잠금:** 원격 `.sync/lock.json`(2분 지나면 무효)과 로컬 잠금으로, 두 기기나 두 프로세스가 동시에 돌지 않게 합니다.
- **언제 도나:**
  - 메모를 열 때: 스레드에서 돕니다.
  - 메모를 닫을 때: 분리된 `lite-hub sync --scope workspace --quiet` 프로세스로 돕니다. 창이 바로 닫힙니다.
  - 허브 [지금 동기화] 버튼이나 `lite-hub sync`로 직접 돌릴 수도 있습니다.

## 6. 패키지 원본과 모듈 설치

```
packages/index.json
  { "suite_version": "0.1.0",
    "modules": [ { "id": "pdf", "version": "0.1.0", "file": "lite-pdf-0.1.0.zip" }, ... ] }
```

- **설치:** `modules/.<id>.staging`에 풀어 둡니다. 기존 폴더는 옆으로 옮긴 뒤 교체하므로, 모듈이 실행 중이면 실패하고 안내합니다.
  끝나면 `config/modules.json`에 버전과 출처를 기록합니다.
- **번들 실행:** exe 폴더에 함께 있는 모듈은 허브가 시작할 때 `source: "bundled"`로 자동 등록합니다.
- **업데이트:** `index.json`의 버전이 설치된 버전보다 높으면 업데이트 대상으로 표시합니다.

## 7. 확장자 연결과 우클릭 메뉴 (Windows)

`HKCU\Software\Classes`에만 씁니다(관리자 권한 불필요).

- ProgID `LiteSuite.<id>`(열기 명령과 아이콘)를 만들고, `.<ext>\OpenWithProgids`에 등록합니다.
- 우클릭 동사는 `SystemFileAssociations\.<ext>\shell\LiteSuite.<동사>`, `*\shell`, `Directory\shell`에 등록합니다.
  `MultiSelectModel=Player`를 씁니다.
- 쓴 키는 모두 `local/assoc.json`에 기록해서 [모두 해제]할 때 정확히 지웁니다. 쓴 뒤 `SHChangeNotify`를 호출합니다.
- `.reg` 내보내기(UTF-16LE)도 지원합니다. 다른 PC에 적용하거나 미리 검토할 때 씁니다.

## 8. 기능 범위 (컷라인)

- **PDF:** 페이지 작업(합치기, 나누기, 순서, 회전, 삭제, 추출)과 이미지↔PDF, 주석과 손글씨 서명.
  편집은 lopdf, 그리기는 PDFium(동적 로드)으로 합니다. 그래서 PDFium이 없어도 편집은 됩니다.
  주석은 사용자 공간(pt) 좌표로 들고 있고, 페이지마다 고유 번호(`Pick::uid`)에 붙어 있어 순서 바꾸기·회전·삭제를 따라갑니다.
  저장할 때 표준 주석(Highlight·Underline·StrikeOut·Ink·Square·Circle·Line·FreeText)을 외관 스트림(/AP)과 함께 씁니다.
  외관 스트림이 있으므로 어느 뷰어에서나 같게 보입니다. 글자는 시스템 글꼴의 윤곽선을 경로로 그려 한글도 깨지지 않습니다.
  회전된 페이지(/Rotate와 화면 회전 모두)에서도 글자·서명이 화면 기준으로 똑바로 서도록 방향 벡터로 그립니다.
  "굳혀 저장"이면 같은 외관을 Form XObject로 페이지 내용 뒤에 붙입니다. 서명(이미지 + SMask)은 늘 이렇게 굳힙니다.
  형광펜·밑줄·취소선은 PDFium의 글자 상자를 줄 단위로 묶어 맞춥니다. 글자가 없으면 끈 영역을 씁니다.
  기존 주석은 PDFium이 그려 보여 주고 저장 때 그대로 유지하지만, 고치지는 않습니다. 인증서 기반 전자 서명은 하지 않습니다.
- **압축:** RAR은 풀기만 됩니다(라이선스 때문). ZIP 암호는 AES-256입니다. 7Z는 헤더까지 암호화합니다.
- **이미지 최적화:** JPEG가 아닌 출력에서 원본보다 커지면 원본을 유지하는 옵션(`keep_if_larger`)이 있습니다.
- **HWP:** 보기, 찾기, 텍스트 복사, PDF·PNG·TXT 내보내기만 합니다. 편집은 하지 않습니다.
  자체 배치 엔진(pt 단위)이 쪽을 나누고, 같은 배치를 화면과 PDF가 함께 씁니다. 그래서 화면과 PDF의 줄바꿈이 같습니다.
  PDF에는 시스템 글꼴을 부분 내장(CID, ToUnicode 포함)하므로 내보낸 PDF에서 글자 검색·복사가 됩니다.
  글상자·도형·수식·차트는 그리지 않고 경고로 알립니다.
- **미디어 변환:** 변환, 무손실 자르기(키프레임 기준)·이어붙이기(concat, 형식이 같을 때만), 음량 평준화(loudnorm),
  잡음 제거(afftdn·hqdn3d), 오디오 추출만 합니다. 타임라인 편집은 하지 않습니다.
  출력은 `<이름>.작업중.<확장자>`에 쓰고 끝나면 이름을 바꾸므로, 취소하거나 실패해도 반쯤 된 파일이 남지 않습니다.
- **플레이어:** 재생, 재생 목록, 자막(불러오기·선택·싱크), 소리 트랙, 구간 반복, 배속, 프레임 이동, 장면 저장, 이어 보기.
  스트리밍·라이브러리 관리·필터 편집은 하지 않습니다.
- **화면 캡처:** 상주하지 않으므로 전역 단축키를 직접 잡지 않고, Windows 바로 가기 키 + `--region` 같은 인자로 대신합니다.
  화면은 Windows GDI(BitBlt, DPI 인식 켬, 가상 화면 전체)·Linux X11(Wayland 전용 세션은 `grim`)·macOS `screencapture`로 찍습니다.
  창을 숨긴 뒤 찍고, 찍어 둔 화면을 전체 화면 덮개로 보여 주며 고르게 합니다(창 경계는 DWM 확장 프레임 기준, 그림자 제외).
  스크롤 캡처는 휠 입력을 보내고 앞뒤 화면의 행 해시를 비교해 겹친 만큼만 이어 붙입니다. 고정 머리글·바닥글은 한 번만 넣습니다.
  주석은 모양 목록으로 들고 있다가 tiny-skia로 원본 위에 구워 내므로, 되돌리기가 원본을 잃지 않습니다.
  OCR은 Windows 내장 엔진이 기본이고, Tesseract는 선택입니다. 동영상 녹화는 하지 않습니다.
- **중복·이름 정리:** 지우기는 늘 OS 휴지통(또는 폴더로 옮기기)입니다. 묶음마다 하나는 반드시 남깁니다.
  이름 바꾸기는 임시 이름을 거치는 두 단계로 해서 A↔B 맞바꾸기도 되고, 중간에 실패하면 되돌립니다. 최근 20번을 되돌릴 수 있습니다.

## 9. 다음 단계

설계 문서의 1·2·3단계는 모두 끝났습니다. PDF 주석·서명·형광펜까지 들어갔습니다.

단축키는 `suite_ui::shortcut`이나 키 이벤트마다 딸린 modifiers로 판정합니다.
`InputState::modifiers`는 프레임 끝 상태라서, Ctrl을 같은 프레임에 떼면 Ctrl+S 같은 단축키를 놓칩니다.

새 모듈을 추가하는 절차:
1. `apps/<id>`를 만들고 `suite_core::handoff::LaunchArgs::from_env()`로 입력을 받습니다.
2. `catalog.rs`에서 `implemented: true`로 바꾸고 우클릭 동사를 적습니다.
3. `package.sh`의 `MODULES`에 추가합니다.

## 10. 공용 엔진

`suite_core::engines`에 엔진마다 받는 곳·필요한 파일·라이선스를 적고, 허브가 내려받아 풉니다(tgz, zip, 7z).
GitHub 릴리스는 `releases/latest` API로 이름 앞뒤가 맞는 파일을 고릅니다. 받은 파일은 `engines/<id>/.download.tmp`에 쓰고,
필요한 파일만 꺼내 임시 이름으로 쓴 뒤 바꿔 넣습니다(쓰는 중인 엔진이 깨지지 않게).

| id | 파일 | 찾는 순서 |
|---|---|---|
| `pdfium` | pdfium.dll / libpdfium.so | engines → exe 폴더 |
| `ffmpeg` | ffmpeg(.exe), ffprobe(.exe) | engines → exe 폴더 → PATH |
| `mpv` | libmpv-2.dll / libmpv.so.2 | engines → exe 폴더 → 시스템 라이브러리 폴더 |
| `tesseract` (선택) | tesseract(.exe) | engines → exe 폴더 → PATH → `Program Files\Tesseract-OCR`·Homebrew. OS 설치만 지원(언어 데이터가 따로 필요) |

- 모듈은 엔진을 **실행하거나(FFmpeg) 동적 로드(PDFium, libmpv)** 할 뿐 링크하지 않습니다. 엔진이 없으면 해당 기능만 꺼지고,
  화면에 "허브에서 설치" 버튼이 나옵니다.
- FFmpeg는 Windows에서 `CREATE_NO_WINDOW`로 실행해 콘솔 창이 뜨지 않게 하고, `-progress pipe:1`로 진행률을 읽습니다.
- 플레이어는 libmpv 렌더 API(OpenGL)로 우리 FBO 텍스처에 그리게 하고, egui가 그 텍스처를 화면에 놓습니다.
  그래서 플레이어만 eframe의 glow 렌더러를 씁니다. glow 기능을 켜면 `App::on_exit` 같은 eframe API가 바뀌고
  cargo 기능 통합 때문에 같은 작업 공간의 다른 모듈까지 바뀌므로, `apps/player`는 루트 작업 공간에서 빼고 따로 빌드합니다.
  결과물은 `--target-dir target`으로 같은 폴더에 모읍니다.
