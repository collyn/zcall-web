#!/bin/sh
# Install zcall-web (the helper program of the ZCall Web extension) on Linux or macOS:
#
#   curl -fsSL https://raw.githubusercontent.com/collyn/zcall-web/main/install.sh | sh
#
# Downloads the latest release for this machine from GitHub, checks it against the
# release's SHA256SUMS, puts it in ~/.local/bin and registers it with your browsers
# (zcall-web --install). Nothing outside your home folder is touched; no sudo.
#
# Options (environment): ZCALL_WEB_VERSION=v0.1.2 for a given release,
#                        ZCALL_WEB_DIR=/some/dir to install somewhere else.
# Uninstall: ~/.local/bin/zcall-web --uninstall && rm ~/.local/bin/zcall-web
set -eu

REPO="collyn/zcall-web"

say() { printf '%s\n' "$*"; }
die() { printf 'zcall-web: %s\n' "$*" >&2; exit 1; }

fetch() { # url dest
  if command -v curl >/dev/null 2>&1; then curl -fsSL --proto '=https' -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then wget -q --https-only -O "$2" "$1"
  else die "cần curl hoặc wget"; fi
}

latest_tag() { # the /releases/latest page redirects to /releases/tag/<tag>
  if command -v curl >/dev/null 2>&1; then
    url=$(curl -fsSLI --proto '=https' -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest")
  else
    url=$(wget -q --https-only --max-redirect=5 -S -O /dev/null "https://github.com/$REPO/releases/latest" 2>&1 | sed -n 's/^ *Location: *//p' | tail -1)
  fi
  tag=${url##*/tag/}
  case "$tag" in v[0-9]*) printf '%s' "$tag" ;; *) die "không tìm được bản phát hành mới nhất" ;; esac
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

main() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Linux) os=linux ;;
    Darwin)
      os=macos
      # a shell under Rosetta reports x86_64 on Apple silicon
      [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ] && arch=arm64 ;;
    *) die "hệ điều hành $os chưa được hỗ trợ (Windows: dùng install.ps1)" ;;
  esac
  case "$arch" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) die "kiến trúc $arch chưa có bản dựng sẵn — tự build: https://github.com/$REPO#cài-đặt" ;;
  esac

  tag=${ZCALL_WEB_VERSION:-$(latest_tag)}
  file="zcall-web-$tag-$os-$arch"
  dir=${ZCALL_WEB_DIR:-$HOME/.local/bin}
  base="https://github.com/$REPO/releases/download/$tag"

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  say "Tải $file …"
  fetch "$base/$file" "$tmp/zcall-web"
  fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"
  want=$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
  [ -n "$want" ] || die "SHA256SUMS không có $file"
  [ "$(sha256 "$tmp/zcall-web")" = "$want" ] || die "SHA256 không khớp — file tải về bị hỏng hoặc bị sửa, đã huỷ"
  say "SHA256 khớp."

  mkdir -p "$dir"
  chmod +x "$tmp/zcall-web"
  [ "$os" = macos ] && xattr -d com.apple.quarantine "$tmp/zcall-web" 2>/dev/null || true
  mv -f "$tmp/zcall-web" "$dir/zcall-web"
  say "Đã đặt vào $dir/zcall-web"

  "$dir/zcall-web" --install
  say ""
  say "Xong. Tải lại extension ZCall Web (hoặc khởi động lại trình duyệt) rồi mở trang Tuỳ chọn của nó để kiểm tra."
}

main "$@"
