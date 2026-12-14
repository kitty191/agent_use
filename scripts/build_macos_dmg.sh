#!/usr/bin/env bash
# Item 48: Build drag-to-Applications macOS .dmg installer + SHA-256 checksum
# Does NOT overwrite /Applications/Agent Use.app or sign with fake credentials.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_PATH="${1:-$ROOT_DIR/target/release/bundle/macos/Agent Use.app}"
DMG_DIR="$ROOT_DIR/target/release/bundle/dmg"
VERSION="$(node -p "require('$ROOT_DIR/package.json').version" 2>/dev/null || echo '0.2.1')"
ARCH="$(uname -m)"

if [ ! -d "$APP_PATH" ]; then
  echo "错误：未找到应用包 $APP_PATH，请先运行 npm run tauri build" >&2
  exit 1
fi

mkdir -p "$DMG_DIR"
STAGING="$(mktemp -d "${TMPDIR:-/tmp}/agent-use-dmg.XXXXXX")"
trap 'rm -rf "$STAGING"' EXIT

cp -R "$APP_PATH" "$STAGING/Agent Use.app"
ln -s /Applications "$STAGING/Applications"
cat > "$STAGING/安装说明.txt" <<EOF
Agent Use v${VERSION} (${ARCH})

安装方式：
1. 将「Agent Use.app」拖入右侧「Applications（应用程序）」文件夹。
2. 首次运行若未经过 Apple 开发者公证，请在「系统设置 → 隐私与安全性」中允许打开。
3. 本软件纯本地统计，不会自动上传本地对话日志。
EOF

OUT_DMG="$DMG_DIR/Agent Use_${VERSION}_${ARCH}.dmg"
rm -f "$OUT_DMG"

hdiutil create \
  -volname "Agent Use ${VERSION}" \
  -srcfolder "$STAGING" \
  -ov \
  -format UDZO \
  "$OUT_DMG"

if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  echo "使用指定开发者签名标识签名 DMG: $APPLE_SIGNING_IDENTITY"
  codesign --force --sign "$APPLE_SIGNING_IDENTITY" --timestamp "$OUT_DMG"
fi

shasum -a 256 "$OUT_DMG" > "${OUT_DMG}.sha256"
echo "DMG 已生成：$OUT_DMG"
cat "${OUT_DMG}.sha256"
