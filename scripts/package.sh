#!/usr/bin/env bash
# LiteSuite 배포물 만들기.
#
#   scripts/package.sh [target]        (기본 target: x86_64-pc-windows-gnu)
#
# 결과(dist/):
#   LiteSuite-<버전>-<플랫폼>/          모든 모듈 exe를 한 폴더에(번들). portable.flag를 만들면 포터블 모드
#   LiteSuite-<버전>-<플랫폼>.zip       위 폴더 압축본
#   packages/index.json + lite-<id>-<버전>.zip   허브 [모듈] 탭에서 설치·업데이트할 패키지 원본
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${1:-x86_64-pc-windows-gnu}"
VERSION="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"(.*)".*/\1/')"
case "$TARGET" in
  *windows*) EXT=".exe"; PLAT="win64" ;;
  *apple*)   EXT="";     PLAT="macos" ;;
  *)         EXT="";     PLAT="linux64" ;;
esac
MODULES=(hub zip view imgopt pdf memo sticky workspace hwp media player dedup capture find)

cargo build --release --target "$TARGET"
# 플레이어는 OpenGL 렌더러를 쓰는 별도 작업 공간(결과물은 같은 target 폴더로)
cargo build --release --target "$TARGET" --manifest-path apps/player/Cargo.toml --target-dir target

DIST="dist"
BUNDLE="$DIST/LiteSuite-$VERSION-$PLAT"
rm -rf "$BUNDLE" "$DIST/packages"
mkdir -p "$BUNDLE" "$DIST/packages"

for m in "${MODULES[@]}"; do
  cp "target/$TARGET/release/lite-$m$EXT" "$BUNDLE/"
done
cp README.md "$BUNDLE/README.md"
cat > "$BUNDLE/포터블로 쓰려면.txt" <<TXT
이 폴더에 빈 파일 'portable.flag'를 만들면 설정·메모가 이 폴더의 data\ 에 저장됩니다(USB 휴대용).
만들지 않으면 %APPDATA%\LiteSuite 를 씁니다.
처음에는 lite-hub$EXT 를 실행해 [공용 엔진]에서 필요한 엔진(PDF: PDFium, 미디어 변환: FFmpeg, 플레이어: libmpv)을 설치하고, [연결·우클릭]에서 확장자와 우클릭 메뉴를 등록하세요.
TXT

python3 - "$DIST" "$BUNDLE" "$VERSION" "$TARGET" "$EXT" "${MODULES[@]}" <<'PY'
import hashlib, json, os, sys, zipfile
dist, bundle, version, target, ext, *mods = sys.argv[1:]
def zipdir(src, out):
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for root, _, files in os.walk(src):
            for f in files:
                p = os.path.join(root, f)
                z.write(p, os.path.relpath(p, os.path.dirname(src)))
zipdir(bundle, bundle + ".zip")
index = {"suite_version": version, "modules": []}
for m in mods:
    name = f"lite-{m}-{version}.zip"
    with zipfile.ZipFile(os.path.join(dist, "packages", name), "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        info = zipfile.ZipInfo(f"lite-{m}{ext}")
        info.external_attr = 0o755 << 16
        info.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(info, open(f"target/{target}/release/lite-{m}{ext}", "rb").read())
    # 허브가 설치 전에 확인하는 해시(옮기다 깨진 패키지를 실행 파일로 풀지 않도록)
    digest = hashlib.sha256(open(os.path.join(dist, "packages", name), "rb").read()).hexdigest()
    index["modules"].append({"id": m, "version": version, "file": name, "sha256": digest})
json.dump(index, open(os.path.join(dist, "packages", "index.json"), "w"), indent=2, ensure_ascii=False)
PY

echo "완료:"
ls -la "$BUNDLE" "$DIST/packages"
du -h "$BUNDLE.zip"
