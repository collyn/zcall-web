# Install zcall-web (the helper program of the ZCall Web extension) on Windows:
#
#   irm https://raw.githubusercontent.com/collyn/zcall-web/main/install.ps1 | iex
#
# Downloads the latest release from GitHub, checks it against the release's SHA256SUMS,
# puts it in %LOCALAPPDATA%\Programs\zcall-web and registers it with your browsers
# (zcall-web --install, per-user registry keys). No administrator rights needed.
#
# Options (environment): $env:ZCALL_WEB_VERSION = 'v0.1.2' for a given release.
# Uninstall: & "$env:LOCALAPPDATA\Programs\zcall-web\zcall-web.exe" --uninstall, then delete that folder.

function Install-ZcallWeb {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  $repo = 'collyn/zcall-web'
  $tag = $env:ZCALL_WEB_VERSION
  if (-not $tag) {
    $tag = (Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$repo/releases/latest").tag_name
  }
  if ($tag -notmatch '^v\d') { throw "zcall-web: không tìm được bản phát hành mới nhất" }

  $file = "zcall-web-$tag-windows-x86_64.exe"   # also runs on Windows on ARM (x64 emulation)
  $base = "https://github.com/$repo/releases/download/$tag"
  $dir = Join-Path $env:LOCALAPPDATA 'Programs\zcall-web'
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("zcall-web-" + [Guid]::NewGuid())
  New-Item -ItemType Directory -Force $tmp | Out-Null
  try {
    Write-Host "Tải $file …"
    Invoke-WebRequest -UseBasicParsing "$base/$file" -OutFile "$tmp\zcall-web.exe"
    Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
    $want = Get-Content "$tmp\SHA256SUMS" |
      ForEach-Object { $p = $_ -split '\s+\*?'; if ($p[1] -eq $file) { $p[0] } } |
      Select-Object -First 1
    if (-not $want) { throw "zcall-web: SHA256SUMS không có $file" }
    $got = (Get-FileHash -Algorithm SHA256 "$tmp\zcall-web.exe").Hash
    if ($got -ne $want) { throw "zcall-web: SHA256 không khớp — file tải về bị hỏng hoặc bị sửa, đã huỷ" }
    Write-Host "SHA256 khớp."

    New-Item -ItemType Directory -Force $dir | Out-Null
    Move-Item -Force "$tmp\zcall-web.exe" "$dir\zcall-web.exe"
    Write-Host "Đã đặt vào $dir\zcall-web.exe"

    & "$dir\zcall-web.exe" --install
    if ($LASTEXITCODE -ne 0) { throw "zcall-web --install lỗi ($LASTEXITCODE)" }
    Write-Host ""
    Write-Host "Xong. Tải lại extension ZCall Web (hoặc khởi động lại trình duyệt) rồi mở trang Tuỳ chọn của nó để kiểm tra."
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
}

Install-ZcallWeb
