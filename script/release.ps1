#!/usr/bin/env pwsh
# GarminWong 桌面客户端发布脚本（Windows 版）
#
# 产出：garminwong-<ver>-windows-x86_64.zip
#   内容：garminwong.exe（GUI 子系统，双击不弹控制台窗口）、README.txt、icon.ico
#
# 用法：
#   pwsh -NoProfile -File script/release.ps1 -BuildOnly -OutDir dist
#
param(
  [switch]$BuildOnly,
  [string]$OutDir = "dist",
  [string]$Target = "x86_64-pc-windows-msvc"
)

$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $RepoRoot
$AppDir = Join-Path $RepoRoot "app"
$BinName = "garminwong"

function Get-CargoVersion {
  $line = Select-String -Path (Join-Path $AppDir "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
  if (-not $line) { throw "无法从 app/Cargo.toml 读取版本号" }
  return $line.Matches[0].Groups[1].Value
}

function Write-Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

if (-not $BuildOnly) {
  Write-Host "本脚本只负责构建 Windows 安装包，请用 script/release.sh 打标签。"
  exit 0
}

$version = Get-CargoVersion
Write-Step "构建 $Target (v$version)"

Push-Location $AppDir
try {
  cargo build --release --locked --target $Target
  if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（退出码 $LASTEXITCODE）" }
} finally {
  Pop-Location
}

$exe = Join-Path $AppDir "target/$Target/release/$BinName.exe"
if (-not (Test-Path $exe)) { throw "找不到构建产物: $exe" }

$name = "$BinName-$version-windows-x86_64"
$stage = Join-Path $OutDir ".stage/$name"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item $exe (Join-Path $stage "$BinName.exe")
if (Test-Path (Join-Path $AppDir "README.md")) {
  Copy-Item (Join-Path $AppDir "README.md") (Join-Path $stage "README.txt")
}
if (Test-Path (Join-Path $AppDir "assets/icon.ico")) {
  Copy-Item (Join-Path $AppDir "assets/icon.ico") (Join-Path $stage "icon.ico")
}
if (Test-Path (Join-Path $RepoRoot "LICENSE")) {
  Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $stage "LICENSE")
}

# 校验 PE 子系统：必须是 GUI(2)，否则双击会闪出控制台窗口。
$fs = [System.IO.File]::OpenRead($exe)
$br = New-Object System.IO.BinaryReader($fs)
$fs.Position = 0x3C
$peOff = $br.ReadInt32()
$fs.Position = $peOff + 4 + 20 + 68
$subsystem = $br.ReadUInt16()
$br.Close(); $fs.Close()
if ($subsystem -ne 2) { throw "PE subsystem=$subsystem，预期 2(WINDOWS_GUI)，说明还会弹控制台" }
Write-Host "   exe: $([math]::Round((Get-Item $exe).Length / 1MB, 2)) MB, subsystem=GUI"

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$zip = Join-Path $OutDir "$name.zip"
Remove-Item -Force $zip -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -Force
Remove-Item -Recurse -Force (Join-Path $OutDir ".stage") -ErrorAction SilentlyContinue

Write-Host "   产出 $name.zip"
Write-Output (Join-Path $RepoRoot $zip)
