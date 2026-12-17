# Snapstrata 发布脚本
#
# 为什么需要它：Tauri 的 updater 不要求 NSIS —— 它只检查下载的文件是不是 PE
# 可执行文件（tauri-plugin-updater 的 extract_exe 用 infer::app::is_exe 判断），
# 然后 ShellExecuteW 运行它并传 `/S /UPDATE`。所以自绘安装器可以直接作为更新
# 产物，不需要为了自动更新再塞一个系统原生样式的 NSIS 安装包。
#
# 这个脚本做四件事：
#   1. 构建主程序（--no-bundle，不碰 NSIS）
#   2. 用自绘安装器把主程序打成一个 exe
#   3. 用 minisign 给这个 exe 签名
#   4. 生成 latest.json
#
# 用法：
#   .\release.ps1 -Version 0.2.0
#
# 产物在 installer/dist/ 下，三个文件一起传到 GitHub Release。

param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [string]$Notes = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$keyPath = "$env:USERPROFILE\.tauri\chronos.key"
if (-not (Test-Path $keyPath)) {
    throw "找不到签名私钥：$keyPath`n丢失它就无法签发更新包，所有已安装的客户端都将无法升级。"
}

# ── 0. 版本号一致性 ────────────────────────────────────────────────
# The version lives in three places and the updater compares the *built* one
# against latest.json. A mismatch ships an update that installs and still
# reports the old number — which is exactly what v0.2.0 did.
Write-Host "[0/4] 检查版本号…" -ForegroundColor Cyan
$cargoVer = (Select-String -Path "src-tauri\Cargo.toml" -Pattern '^version = "(.+)"' |
    Select-Object -First 1).Matches.Groups[1].Value
$pkgVer = (Get-Content "package.json" -Raw | ConvertFrom-Json).version
$confVer = (Get-Content "src-tauri\tauri.conf.json" -Raw | ConvertFrom-Json).version

$mismatch = @()
if ($cargoVer -ne $Version) { $mismatch += "Cargo.toml=$cargoVer" }
if ($pkgVer -ne $Version) { $mismatch += "package.json=$pkgVer" }
if ($confVer -ne $Version) { $mismatch += "tauri.conf.json=$confVer" }
if ($mismatch.Count -gt 0) {
    throw "版本号不一致，应为 $Version：$($mismatch -join ', ')"
}
Write-Host "     三处版本号一致：$Version"

# ── 1. 主程序 ──────────────────────────────────────────────────────
Write-Host "[1/4] 构建主程序…" -ForegroundColor Cyan
npx tauri build --no-bundle
if ($LASTEXITCODE -ne 0) { throw "主程序构建失败" }

$appExe = "src-tauri\target\release\chronos.exe"
if (-not (Test-Path $appExe)) { throw "找不到 $appExe" }

# The exe's own version resource must agree too: the About card reads it.
$builtVer = (Get-Item $appExe).VersionInfo.FileVersion
if ($builtVer -and -not $builtVer.StartsWith($Version)) {
    throw "构建出的 exe 版本是 $builtVer，不是 $Version"
}

# ── 2. 打包成自绘安装器 ────────────────────────────────────────────
Write-Host "[2/4] 打包安装器…" -ForegroundColor Cyan
Push-Location installer
New-Item -ItemType Directory -Force -Path payload | Out-Null
Copy-Item "..\$appExe" "payload\snapstrata.exe" -Force
cargo run --release --quiet --bin pack -- payload payload.zst
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "payload 打包失败" }

cargo build --release --bin snapstrata-setup
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "安装器构建失败" }

$shell = [System.IO.File]::ReadAllBytes("target\release\snapstrata-setup.exe")
$payload = [System.IO.File]::ReadAllBytes("payload.zst")
New-Item -ItemType Directory -Force -Path dist | Out-Null
$out = "dist\Snapstrata-Setup.exe"
$fs = [System.IO.File]::Create($out)
$fs.Write($shell, 0, $shell.Length)
$fs.Write($payload, 0, $payload.Length)
$magic = [System.Text.Encoding]::ASCII.GetBytes("SNAPPAY1")
$fs.Write($magic, 0, $magic.Length)
$lenBytes = [BitConverter]::GetBytes([int64]$payload.Length)
$fs.Write($lenBytes, 0, $lenBytes.Length)
$fs.Close()
Pop-Location
Write-Host "     $out ($([math]::Round((Get-Item "installer\$out").Length / 1MB, 1)) MB)"

# ── 3. 签名 ────────────────────────────────────────────────────────
Write-Host "[3/4] 签名…" -ForegroundColor Cyan
# `-f` takes a *path*; the TAURI_SIGNING_PRIVATE_KEY env var takes the key's
# base64 *contents*, so passing a path there fails with "Invalid symbol 58"
# (the ':' in "C:\..."). `--app-version` binds the version into the signature's
# trusted comment, which the updater checks when requireSignedVersion is on.
npx tauri signer sign -f $keyPath -p "" --app-version $Version "installer\$out"
if ($LASTEXITCODE -ne 0) { throw "签名失败" }

$sigPath = "installer\$out.sig"
if (-not (Test-Path $sigPath)) { throw "签名文件未生成：$sigPath" }
$signature = (Get-Content $sigPath -Raw).Trim()

# ── 4. latest.json ─────────────────────────────────────────────────
Write-Host "[4/4] 生成 latest.json…" -ForegroundColor Cyan
$downloadUrl = "https://github.com/Seramys/snapstrata/releases/download/v$Version/Snapstrata-Setup.exe"
$manifest = [ordered]@{
    version   = $Version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
        "windows-x86_64" = [ordered]@{
            signature = $signature
            url       = $downloadUrl
        }
    }
}
$json = $manifest | ConvertTo-Json -Depth 6
$json | Set-Content "installer\dist\latest.json" -Encoding UTF8

Write-Host ""
Write-Host "完成。上传这三个文件到 Release v$Version：" -ForegroundColor Green
Write-Host "  installer\dist\Snapstrata-Setup.exe"
Write-Host "  installer\dist\Snapstrata-Setup.exe.sig"
Write-Host "  installer\dist\latest.json"
