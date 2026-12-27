#!/usr/bin/env bash
# GarminWong 桌面客户端发布脚本（bash 版：macOS / Linux / GitHub Actions）
#
# 产出（每行一个文件路径写到 stdout，供 CI 上传）：
#   macOS   arm64 : garminwong-<ver>-macos-aarch64.dmg（.app 拖拽安装）
#                    garminwong-<ver>-macos-aarch64.pkg（双击安装）
#   Linux   x86_64: garminwong-<ver>-linux-x86_64.tar.gz
#   Windows x86_64: 由 script/release.ps1 产出 garminwong-<ver>-windows-x86_64.zip
#
# 用法：
#   ./script/release.sh --build-only [--out-dir dist]   # 只构建当前平台安装包（CI 用）
#   ./script/release.sh --notes-only                    # 输出 Release 说明（git log）
#   ./script/release.sh --version v0.1.0                # 完整发布流程（打标签 + 推 + 建 Release）
#
# 依赖：git、cargo；macOS 打包还需要 hdiutil / pkgbuild / codesign / sips / tiffutil。

set -euo pipefail

cd "$(dirname "$0")/.."
REPO_ROOT="$(pwd)"
APP_DIR="app"
BIN_NAME="garminwong"
APP_DISPLAY_NAME="GarminWong"
BUNDLE_ID="com.wangcw.garminwong"
REPO_URL="https://github.com/redgreat/garminwong"

VERSION=""
BUILD_ONLY=0
NOTES_ONLY=0
NO_BUILD=0
FORCE_BUILD=0
DRY_RUN=0
OUT_DIR="dist"

while [ $# -gt 0 ]; do
  case "$1" in
    --version|-v)   VERSION="${2:-}"; shift 2 ;;
    --build-only)   BUILD_ONLY=1; shift ;;
    --build)        FORCE_BUILD=1; shift ;;
    --no-build)     NO_BUILD=1; shift ;;
    --notes-only)   NOTES_ONLY=1; shift ;;
    --dry-run)      DRY_RUN=1; shift ;;
    --out-dir)      OUT_DIR="${2:-}"; shift 2 ;;
    -h|--help)      sed -n '2,16p' "$0"; exit 0 ;;
    *)              echo "未知参数: $1（用 --help 看用法）" >&2; exit 1 ;;
  esac
done

say()  { printf '%s\n' "$*"; }
step() { printf '\033[36m==> %s\033[0m\n' "$*"; }
ok()   { printf '\033[32m   %s\033[0m\n' "$*"; }
warn() { printf '\033[33m!  %s\033[0m\n' "$*"; }
die()  { printf '\033[31m错误: %s\033[0m\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

CAP_CODE=0
CAP_OUT=""
capture() {
  CAP_OUT="$("$@" 2>&1)" && CAP_CODE=0 || CAP_CODE=$?
  return 0
}
gitq() {
  capture git "$@"
  [ "$CAP_CODE" -eq 0 ] || die "git $* 失败（退出码 $CAP_CODE）
$CAP_OUT"
  printf '%s' "$CAP_OUT"
}

# ---------------------------------------------------------------- 基础信息
host_os() {
  case "$(uname -s)" in
    Darwin) echo macos ;;
    Linux)  echo linux ;;
    MINGW*|MSYS*|CYGWIN*) echo windows ;;
    *)      echo linux ;;
  esac
}

host_arch() {
  case "$(uname -m)" in
    aarch64|arm64) echo aarch64 ;;
    x86_64|amd64)  echo x86_64 ;;
    *)             echo "$(uname -m)" ;;
  esac
}

host_target() {
  case "$(host_os)" in
    macos)   echo aarch64-apple-darwin ;;
    windows) echo x86_64-pc-windows-msvc ;;
    *)       if [ "$(host_arch)" = "aarch64" ]; then echo aarch64-unknown-linux-gnu; else echo x86_64-unknown-linux-gnu; fi ;;
  esac
}

os_label()   { case "$1" in *windows*) echo windows ;; *darwin*) echo macos ;; *) echo linux ;; esac; }
arch_label() { case "$1" in aarch64*) echo aarch64 ;; *) echo x86_64 ;; esac; }

cargo_version() {
  awk '/^version = "/ { gsub(/"/, "", $3); print $3; exit }' "$APP_DIR/Cargo.toml"
}

set_cargo_version() {
  local ver="$1" tmp
  tmp="$(mktemp)"
  awk -v v="$ver" '!d && /^version = "/ { print "version = \"" v "\""; d=1; next } { print }' \
    "$APP_DIR/Cargo.toml" > "$tmp"
  if cmp -s "$tmp" "$APP_DIR/Cargo.toml"; then rm -f "$tmp"; return 1; fi
  mv "$tmp" "$APP_DIR/Cargo.toml"
}

latest_tag() { capture git tag --list 'v*.*.*' --sort=-version:refname; [ "$CAP_CODE" -eq 0 ] && printf '%s' "$CAP_OUT" | head -n1; }

next_version() {
  local latest="$1"
  if [ -z "$latest" ]; then cargo_version; return; fi
  if [[ "$latest" =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
    echo "${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.$(( ${BASH_REMATCH[3]} + 1 ))"
  else
    cargo_version
  fi
}

release_notes() {
  local from="$1" to="$2" range
  if [ -n "$from" ]; then range="$from..$to"; else range="$to"; fi
  if [ -n "$from" ]; then printf '## 变更记录（%s .. %s）\n' "$from" "$to"; else printf '## 变更记录\n'; fi
  local lines
  capture git log --no-merges --pretty='format:* %s (%h)' "$range"
  lines="$CAP_OUT"
  if [ -z "$lines" ]; then printf '本次发布没有新的提交记录。\n'; else printf '%s\n' "$lines"; fi
  cat <<'EOF'

## 安装说明

**macOS (Apple Silicon)**：推荐直接双击 `garminwong-*-macos-aarch64.pkg` 安装（安装器写入的 app 不带隔离属性，装完即可打开）。
也可以下载 `.dmg`：把「GarminWong」拖进「应用程序」后**右键 → 打开**，或在
「系统设置 → 隐私与安全性」点「仍要打开」（未做 Apple 公证，首次需手动放行一次）。

如果一定要用命令清除隔离属性，请把 app 放在用户目录（`/Applications` 受 macOS「应用管理」保护，
`xattr` 会报 `Operation not permitted`）：

```
mkdir -p ~/Applications
cp -R /Volumes/"GarminWong"*"/GarminWong.app" ~/Applications/
xattr -dr com.apple.quarantine ~/Applications/"GarminWong.app"
open ~/Applications/"GarminWong.app"
```

**Windows**：解压 zip 后运行 `garminwong.exe`（无参数启动图形界面，`garminwong help` 查看命令）。

**Linux**：解压 tar.gz 后运行 `garminwong`。

## 使用

1. 启动后在「设置」页填写 MQTT broker（地址、端口、用户名密码、topic 前缀），可以点「测试连接」验证。
2. 回到同步页点「扫描设备」，在扫描结果里点选一台佳明手表（佳明设备带徽标、排在最前面）。
3. 点中间的大圆钮开始同步：连上手表 → 读目录 → 逐个下载 FIT → 发布到 MQTT。
   圆环显示下载与发布进度，运行中可以点它取消（当前文件下完后停止）。
4. 发布模式 `raw` 只发原始 FIT 分片，`normalized` 只发归一化 JSON，`both` 两者都发。
5. 底部状态栏右侧「待重传 N」可点，把上次发布失败的消息补发出去；「日志」开关打开日志抽屉。

界面支持深色 / 浅色主题（设置 → 外观），选择立即生效并记住。

本客户端只发布 MQTT，不登录 / 不导入 Garmin Connect，不写消费端数据库。
EOF
}

# ---------------------------------------------------------------- 构建
build_app() {
  local target="$1"
  step "构建 $target"
  if ! have cargo; then
    local tools="${CARGO_HOME:-$HOME/.cargo}/bin"
    if [ ! -x "$tools/cargo" ]; then
      tools="${RUSTUP_HOME:-$HOME/.rustup}/toolchains/stable-$target/bin"
    fi
    if [ -x "$tools/cargo" ]; then export PATH="$tools:$PATH"; fi
  fi
  have cargo || die '找不到 cargo，请先安装 Rust 工具链；或者用 --no-build 让 GitHub Actions 构建（推荐）'
  # 改了 Cargo.toml 的版本号却没提交 Cargo.lock 时，--locked 会直接失败。
  # 这里先跑一次 cargo metadata 把 lock 同步好（不会动依赖版本，只补自身版本号）。
  (
    cd "$APP_DIR"
    cargo metadata --format-version 1 >/dev/null 2>&1 || true
  )
  (
    cd "$APP_DIR"
    cargo build --release --locked --target "$target"
  ) || die "构建失败（target=$target）"
  ok '构建完成'
}

# macOS 应用图标：Finder / Dock 需要包内的 ICNS。
make_app_icon() (
  local out="$1" tmp size
  local frames=()
  tmp="$(mktemp -d "$OUT_DIR/.icon.XXXXXX")" || exit 1
  trap 'rm -rf "$tmp"' EXIT
  local src="$APP_DIR/assets/icon.png"
  [ -f "$src" ] || src="$APP_DIR/assets/icon256.png"
  [ -f "$src" ] || { echo "找不到图标源文件" >&2; exit 1; }
  for size in 16 32 128 256 512; do
    sips -s format tiff -z "$size" "$size" "$src" --out "$tmp/$size.tiff" >/dev/null || exit 1
    frames+=("$tmp/$size.tiff")
  done
  tiffutil -catnosizecheck "${frames[@]}" -out "$tmp/icon.tiff" >&2 || exit 1
  tiff2icns "$tmp/icon.tiff" "$out" || exit 1
  test -s "$out"
)

make_app_bundle() { # make_app_bundle <stage> <bin> <ver>
  local stage="$1" bin="$2" ver="$3"
  local contents="$stage/$APP_DISPLAY_NAME.app/Contents"
  mkdir -p "$contents/MacOS" "$contents/Resources"
  cp "$bin" "$contents/MacOS/$BIN_NAME"
  chmod +x "$contents/MacOS/$BIN_NAME"
  make_app_icon "$contents/Resources/AppIcon.icns" || die '生成 macOS 应用图标失败'
  [ -f "$APP_DIR/README.md" ] && cp "$APP_DIR/README.md" "$contents/Resources/README.txt"
  [ -f LICENSE ] && cp LICENSE "$contents/Resources/"
  cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP_DISPLAY_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_DISPLAY_NAME</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleExecutable</key><string>$BIN_NAME</string>
  <key>CFBundleIconFile</key><string>AppIcon.icns</string>
  <key>CFBundleVersion</key><string>$ver</string>
  <key>CFBundleShortVersionString</key><string>$ver</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key><string>需要蓝牙权限以连接佳明手表并同步 FIT 数据</string>
</dict>
</plist>
PLIST
  # Apple Silicon 要求代码对象具有签名；没有 Developer ID 时使用 ad-hoc 签名。
  # 这只能保证包结构可运行，不能通过 Gatekeeper 信任校验。
  plutil -lint "$contents/Info.plist" >&2 || die 'Info.plist 校验失败'
  codesign --force --deep --sign - "$stage/$APP_DISPLAY_NAME.app" || die 'macOS ad-hoc 签名失败'
  codesign --verify --deep --strict "$stage/$APP_DISPLAY_NAME.app" || die 'macOS 签名校验失败'
}

make_dmg() (
  local stage="$1" volume="$2" out="$3" tmp
  tmp="$(mktemp -d "$OUT_DIR/.dmg.XXXXXX")" || exit 1
  trap 'rm -rf "$tmp"' EXIT
  # 先离线生成带卷名的 HFS+ 镜像，无需挂载临时磁盘（CI 环境挂载常常失败）。
  hdiutil makehybrid -hfs -hfs-volume-name "$volume" -o "$tmp/raw.dmg" "$stage" >/dev/null || exit 1
  if ! diskutil image create from --format UDZO "$tmp/raw.dmg" "$tmp/app.dmg" >"$tmp/diskutil.log" 2>&1; then
    if ! hdiutil convert "$tmp/raw.dmg" -format UDZO -ov -o "$tmp/app.dmg" >"$tmp/convert.log" 2>&1; then
      cat "$tmp/diskutil.log" "$tmp/convert.log" >&2
      exit 1
    fi
  fi
  hdiutil verify "$tmp/app.dmg" >/dev/null || exit 1
  mv -f "$tmp/app.dmg" "$out"
)

make_deb() { # make_deb <stage> <bin> <ver> <out.deb>
  local stage="$1" bin="$2" ver="$3" out="$4"
  local root="$stage-deb"
  rm -rf "$root"
  mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/share/doc/$BIN_NAME"
  cp "$bin" "$root/usr/bin/$BIN_NAME"
  [ -f "$APP_DIR/README.md" ] && cp "$APP_DIR/README.md" "$root/usr/share/doc/$BIN_NAME/README.md"
  cat > "$root/DEBIAN/control" <<CTRL
Package: $BIN_NAME
Version: $ver
Section: utils
Priority: optional
Architecture: amd64
Maintainer: wangcw <rubygreat@msn.com>
Homepage: $REPO_URL
Description: GarminWong - 佳明设备 FIT 直传 MQTT
 通过 BLE 直连读取佳明手表目录并下载 FIT 文件，
 只发布到 MQTT（原始 FIT + 归一化 JSON），不导入 Garmin Connect。
CTRL
  if dpkg-deb --build --root-owner-group "$root" "$out" >/dev/null 2>&1 \
     || dpkg-deb --build "$root" "$out" >/dev/null 2>&1; then
    rm -rf "$root"; return 0
  fi
  rm -rf "$root"; return 1
}

make_package() { # make_package <target> <ver>  —— 输出产出的文件（每行一个）
  local target="$1" ver="$2"
  local os arch name stage bin
  os="$(os_label "$target")"; arch="$(arch_label "$target")"
  name="$BIN_NAME-$ver-$os-$arch"
  # 暂存目录放在隐藏子目录里，避免 upload-artifact 把暂存内容一起打包。
  stage="$OUT_DIR/.stage/$name"
  rm -rf "$stage"; mkdir -p "$stage"

  bin="$APP_DIR/target/$target/release/$BIN_NAME"
  [ "$os" = "windows" ] && bin="$bin.exe"
  [ -f "$bin" ] || die "找不到构建产物: $bin"

  if [ "$os" = "macos" ]; then
    make_app_bundle "$stage" "$bin" "$ver"
  else
    cp "$bin" "$stage/$BIN_NAME"
    chmod +x "$stage/$BIN_NAME"
    [ -f "$APP_DIR/README.md" ] && cp "$APP_DIR/README.md" "$stage/README.txt"
    [ -f LICENSE ] && cp LICENSE "$stage/"
    [ -f "$APP_DIR/assets/icon.ico" ] && cp "$APP_DIR/assets/icon.ico" "$stage/"
  fi

  if [ "$os" = "macos" ]; then
    have hdiutil || die '生成 DMG 需要 macOS hdiutil'
    local pkg="$OUT_DIR/$name.pkg"
    pkgbuild --component "$stage/$APP_DISPLAY_NAME.app" --install-location /Applications \
      --identifier "$BUNDLE_ID" --version "$ver" "$pkg" >&2 || die '生成 PKG 失败'
    ok "产出 $name.pkg（未签名 / 未公证）" >&2
    echo "$pkg"
    ln -s /Applications "$stage/Applications" || die '创建应用程序快捷方式失败'
    local dmg="$OUT_DIR/$name.dmg"
    make_dmg "$stage" "$APP_DISPLAY_NAME $ver" "$dmg" || die '生成或校验 DMG 失败'
    ok "产出 $name.dmg（未公证）" >&2
    echo "$dmg"
  else
    local tgz="$OUT_DIR/$name.tar.gz"
    rm -f "$tgz"
    tar -czf "$tgz" -C "$OUT_DIR/.stage" "$name" || die '打包 tar.gz 失败'
    ok "产出 $name.tar.gz" >&2
    echo "$tgz"

    if [ "$os" = "linux" ] && have dpkg-deb; then
      local deb="$OUT_DIR/$name.deb"
      if make_deb "$stage" "$bin" "$ver" "$deb"; then
        ok "产出 $name.deb" >&2
        echo "$deb"
      else
        warn '生成 deb 失败，仅保留 tar.gz' >&2
      fi
    fi
  fi
  rm -rf "$OUT_DIR/.stage"
}

publish_release() { # publish_release <tag> <notes> <assets...>
  local tag="$1"; shift
  local notes="$1"; shift
  local assets=("$@")
  mkdir -p "$OUT_DIR"
  printf '%s\n' "$notes" > "$OUT_DIR/release-notes.md"

  # gh 存在但没登录时不要硬走 gh 分支：下面还有 REST + token 的兜底路径。
  if have gh && gh auth status >/dev/null 2>&1; then
    if ! gh release view "$tag" >/dev/null 2>&1; then
      step "创建 GitHub Release $tag"
      local args=(release create "$tag" --title "GarminWong $tag" --notes-file "$OUT_DIR/release-notes.md")
      [[ "$tag" == *-* ]] && args+=(--prerelease)
      gh "${args[@]}" || die '创建 Release 失败'
      ok 'Release 已创建'
    else
      ok "Release $tag 已存在，直接上传附件"
    fi
    if [ ${#assets[@]} -gt 0 ]; then
      step "上传 ${#assets[@]} 个安装包"
      gh release upload "$tag" "${assets[@]}" --clobber || die '上传附件失败'
      ok '附件已上传'
    fi
    return 0
  fi

  local token="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
  if [ -z "$token" ]; then
    warn '未安装 gh 且没有 GITHUB_TOKEN，跳过 Release；说明已写入 dist/release-notes.md'
    return 0
  fi
  local remote repo
  remote="$(git remote get-url origin 2>/dev/null || true)"
  [ -n "$remote" ] || { warn '没有 origin 远端，跳过 Release'; return 0; }
  repo="$(printf '%s' "$remote" | sed -E 's#^.*github\.com[:/](.+)$#\1#; s#\.git$##')"

  step "通过 REST 创建/更新 GitHub Release $tag"
  local release_id
  release_id="$(curl -fsS -H "Authorization: Bearer $token" -H 'Accept: application/vnd.github+json' \
    "https://api.github.com/repos/$repo/releases/tags/$tag" | sed -n 's/^  "id": \([0-9]*\),$/\1/p' | head -n1)"
  if [ -z "$release_id" ]; then
    local prerelease=false
    [[ "$tag" == *-* ]] && prerelease=true
    release_id="$(curl -fsS -X POST -H "Authorization: Bearer $token" -H 'Accept: application/vnd.github+json' \
      -H 'Content-Type: application/json' \
      -d "$(printf '{"tag_name":"%s","name":"GarminWong %s","body":%s,"draft":false,"prerelease":%s}' \
             "$tag" "$tag" "$(printf '%s' "$notes" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))')" "$prerelease")" \
      "https://api.github.com/repos/$repo/releases" | sed -n 's/^  "id": \([0-9]*\),$/\1/p' | head -n1)"
    ok 'Release 已创建'
  fi
  [ -n "$release_id" ] || { warn '创建 Release 失败'; return 0; }
  local a
  for a in "${assets[@]}"; do
    curl -fsS -X POST -H "Authorization: Bearer $token" -H 'Content-Type: application/octet-stream' \
      --data-binary "@$a" \
      "https://uploads.github.com/repos/$repo/releases/$release_id/assets?name=$(basename "$a")" >/dev/null
    ok "已上传 $(basename "$a")"
  done
}

can_publish() {
  if [ -n "${GITHUB_TOKEN:-}${GH_TOKEN:-}" ]; then return 0; fi
  have gh || return 1
  gh auth status >/dev/null 2>&1
}

# ---------------------------------------------------------------- 主流程
have git || die '找不到 git'

if [ "$NOTES_ONLY" = "1" ]; then
  to_ref="HEAD"
  from=""
  tags=()
  while IFS= read -r line; do [ -n "$line" ] && tags+=("$line"); done < <(git tag --list 'v*.*.*' --sort=-version:refname)
  if [ -n "$VERSION" ]; then
    v="$VERSION"; [[ "$v" == v* ]] || v="v$v"
    to_ref="$v"
    # 指定版本时，起点取该 tag 的「上一个」tag（列表按版本倒序，索引 +1 更旧）
    for i in "${!tags[@]}"; do
      if [ "${tags[$i]}" = "$v" ]; then
        if [ $((i + 1)) -lt ${#tags[@]} ]; then from="${tags[$((i + 1))]}"; fi
        break
      fi
    done
  else
    cur="$(git describe --tags --exact-match HEAD 2>/dev/null || true)"
    if [ -n "$cur" ]; then
      [ ${#tags[@]} -gt 1 ] && from="${tags[1]}"
    elif [ ${#tags[@]} -gt 0 ]; then
      from="${tags[0]}"
    fi
  fi
  release_notes "$from" "$to_ref"
  exit 0
fi

if [ "$BUILD_ONLY" = "1" ]; then
  ver="$(cargo_version)"
  target="$(host_target)"
  mkdir -p "$OUT_DIR"
  build_app "$target"
  make_package "$target" "$ver" | while read -r f; do [ -n "$f" ] && echo "$(cd "$(dirname "$f")" && pwd)/$(basename "$f")"; done
  exit 0
fi

step '检查工作区'
git config user.name >/dev/null 2>&1 || die 'git 未配置提交身份'
git remote | grep -q origin || die '没有 origin 远端，无法推送标签'
branch="$(gitq rev-parse --abbrev-ref HEAD)"
if [ -n "$(gitq status --porcelain)" ] && [ "$FORCE" -eq 0 ]; then
  die "工作区不干净，请先提交改动（或用 --force 忽略）"
fi
capture git fetch --tags origin

if [ -z "$VERSION" ]; then
  latest="$(latest_tag)"
  ver="$(next_version "$latest")"
  ok "自动版本：v$ver"
else
  ver="$VERSION"
  ver="${ver#v}"
  [[ "$ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]] || die "版本格式错误: $VERSION"
fi
tag="v$ver"

if [ -n "$(git tag --list "$tag")" ]; then
  ok "本地已有标签 $tag"
fi
if [ -n "$(git ls-remote --tags origin "refs/tags/$tag")" ]; then
  die "标签 $tag 已在远端存在，换个版本号"
fi

prev_tag="$(latest_tag)"
notes="$(release_notes "$prev_tag" HEAD)"

step "同步 app/Cargo.toml 版本"
old_ver="$(cargo_version)"
if [ "$old_ver" != "$ver" ]; then
  set_cargo_version "$ver"
  git add "$APP_DIR/Cargo.toml"
  if [ -f "$APP_DIR/Cargo.lock" ]; then
    ( cd "$APP_DIR" && cargo metadata --offline --format-version 1 >/dev/null ) || warn 'Cargo.lock 刷新失败'
    git add "$APP_DIR/Cargo.lock"
  fi
  git commit -m "chore(release): bump version to $ver" || ok '没有需要提交的改动'
  ok "版本号 $old_ver -> $ver"
fi

step "打标签 $tag"
git tag -a "$tag" -m "Release $tag"

step "推送提交与标签"
git push origin "$branch"
git push origin "$tag"
ok "已推送 $tag"

assets=()
if [ "$NO_BUILD" = "1" ]; then
  ok '--no-build：各平台安装包由 GitHub Actions 构建并上传'
elif [ "$FORCE_BUILD" -eq 0 ] && ! can_publish; then
  warn '本机没有可用的 GitHub 凭据，跳过本地构建'
else
  target="$(host_target)"
  build_app "$target"
  packages="$(make_package "$target" "$ver")"
  while IFS= read -r f; do [ -n "$f" ] && assets+=("$f"); done <<< "$packages"
fi

if [ ${#assets[@]} -gt 0 ]; then
  publish_release "$tag" "$notes" "${assets[@]}"
else
  publish_release "$tag" "$notes"
fi

step '发布完成'
say "  Release : $REPO_URL/releases/tag/$tag"
