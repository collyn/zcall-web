<p align="center"><img src="extension/icons/icon-128.png" width="96" alt=""></p>

<h1 align="center">ZCall Web</h1>

<p align="center">Gọi thoại, gọi video và lưu tin nhắn cho <b>Zalo Web</b> (chat.zalo.me) — những thứ bản web không có.</p>

<p align="center">Chrome · Edge · Brave · Firefox &nbsp;|&nbsp; Linux · macOS · Windows &nbsp;|&nbsp; <a href="LICENSE">BSD-3-Clause</a></p>

<p align="center">
  <a href="https://chromewebstore.google.com/detail/zcall-web/pipkijbndmlmgifpomegefhflkfbbapb"><img src="https://img.shields.io/badge/Chrome_Web_Store-C%C3%A0i_%C4%91%E1%BA%B7t-4285F4?style=for-the-badge&logo=chromewebstore&logoColor=white" alt="Cài từ Chrome Web Store"></a>
  &nbsp;
  <a href="https://github.com/collyn/zcall-web/releases/download/v0.1.3/zcall-web-extension-v0.1.3-firefox.xpi"><img src="https://img.shields.io/badge/Firefox_Add--on-C%C3%A0i_%C4%91%E1%BA%B7t-FF7139?style=for-the-badge&logo=firefoxbrowser&logoColor=white" alt="Cài add-on cho Firefox"></a>
</p>

---

ZCall Web gồm hai phần:

- **Extension trình duyệt** — thêm nút gọi vào giao diện chat.zalo.me, mở cửa sổ cuộc gọi, chép tin nhắn về máy và cho xem lại.
- **zcall-web** — một chương trình nhỏ viết bằng Rust lo phần âm thanh / hình ảnh mà trình duyệt không tự làm được (Zalo truyền cuộc gọi bằng UDP tới máy chủ riêng). Trình duyệt tự bật nó khi cần và nó tự thoát.

> [!IMPORTANT]
> Dự án độc lập, **không liên kết, không được VNG xác nhận hay tài trợ**. Extension dùng API không chính thức của Zalo bằng chính phiên đăng nhập của bạn: Zalo có thể thay đổi làm nó ngừng chạy, và tài khoản có thể bị hạn chế. Xem [Tuyên bố miễn trừ](#tuyên-bố-miễn-trừ).

## Cài đặt

Cần hai thứ: chương trình **zcall-web** trên máy và **extension** trong trình duyệt.

### 1. zcall-web — một lệnh

**Linux / macOS** (Terminal):

```bash
curl -fsSL https://raw.githubusercontent.com/collyn/zcall-web/main/install.sh | sh
```

**Windows** (PowerShell — bấm Start, gõ PowerShell):

```powershell
irm https://raw.githubusercontent.com/collyn/zcall-web/main/install.ps1 | iex
```

Lệnh tải bản mới nhất đúng cho máy bạn từ [trang phát hành](https://github.com/collyn/zcall-web/releases/latest), **kiểm tra SHA256**, đặt vào `~/.local/bin` (Windows: `%LOCALAPPDATA%\Programs\zcall-web`) rồi chạy `zcall-web --install` để đăng ký với các trình duyệt. Không cần sudo / quyền quản trị, không đụng gì ngoài thư mục người dùng. Chạy lại lệnh là cập nhật. Muốn đọc trước khi chạy: [install.sh](install.sh), [install.ps1](install.ps1).

<details>
<summary><b>Cài tay</b> (tải file, tự build, gỡ cài đặt)</summary>

Tải đúng file cho máy từ [bản phát hành mới nhất](https://github.com/collyn/zcall-web/releases/latest):

| Máy | File |
|---|---|
| Linux (Intel / AMD) | `zcall-web-v…-linux-x86_64` |
| Linux (ARM) | `zcall-web-v…-linux-arm64` |
| macOS chip Apple (M1 trở lên) | `zcall-web-v…-macos-arm64` |
| macOS chip Intel | `zcall-web-v…-macos-x86_64` |
| Windows | `zcall-web-v…-windows-x86_64.exe` |

Mọi file trong bản phát hành do GitHub Actions build từ mã nguồn của repo. Kiểm tra được bằng `SHA256SUMS` đi kèm, hoặc `gh attestation verify <file> --repo collyn/zcall-web` (chứng thực nguồn build).

Rồi đặt nó ở chỗ cố định và đăng ký với trình duyệt. Giả sử file đang ở thư mục Tải xuống (chỉ để một bản zcall-web ở đó):

<details>
<summary><b>Linux / macOS</b> (Terminal)</summary>

```bash
mkdir -p ~/.local/bin
mv ~/Downloads/zcall-web-v*-* ~/.local/bin/zcall-web
chmod +x ~/.local/bin/zcall-web
xattr -d com.apple.quarantine ~/.local/bin/zcall-web 2>/dev/null   # chỉ macOS
~/.local/bin/zcall-web --install
```
</details>

<details>
<summary><b>Windows</b> (PowerShell, không cần quyền quản trị)</summary>

```powershell
$dir = "$env:LOCALAPPDATA\Programs\zcall-web"
New-Item -ItemType Directory -Force $dir | Out-Null
Move-Item "$env:USERPROFILE\Downloads\zcall-web-v*-windows-*.exe" "$dir\zcall-web.exe" -Force
& "$dir\zcall-web.exe" --install
```
</details>

Tự build thay vì tải (Rust ≥ 1.88): `cd service && cargo build --release`, rồi dùng `service/target/release/zcall-web` thay cho file tải về.

`--install` ghi đường dẫn của chính file đó cho mọi trình duyệt tìm thấy trên máy (Chrome, Chromium, Edge, Brave, Vivaldi, Opera, Firefox) — chỉ trong thư mục người dùng, không đụng tới hệ thống. Gỡ: `zcall-web --uninstall` rồi xoá file.

| Hệ điều hành | Ghi vào |
|---|---|
| Linux | `~/.config/<trình duyệt>/NativeMessagingHosts/`, `~/.mozilla/native-messaging-hosts/` |
| macOS | `~/Library/Application Support/<trình duyệt>/NativeMessagingHosts/` |
| Windows | `HKCU\Software\<trình duyệt>\NativeMessagingHosts\zalo_web_call` → `%LOCALAPPDATA%\zcall-web\` |
</details>

### 2. Extension

- **Chrome / Edge / Brave / Chromium** (≥ 116): **[cài từ Chrome Web Store](https://chromewebstore.google.com/detail/zcall-web/pipkijbndmlmgifpomegefhflkfbbapb)** → *Thêm vào Chrome* (Edge / Brave: *Get* / *Add to Brave*). Extension tự cập nhật. (Cài tay hoặc từ mã nguồn: giải nén file zip trong bản phát hành vào một thư mục cố định — hoặc dùng thư mục `extension/` — rồi `chrome://extensions` → bật *Developer mode* → *Load unpacked* → chọn thư mục đó.)
- **Firefox** (≥ 130): **[bấm vào đây bằng Firefox để cài](https://github.com/collyn/zcall-web/releases/download/v0.1.3/zcall-web-extension-v0.1.3-firefox.xpi)** (v0.1.3) → *Add*. Hoặc tải file `…-firefox.xpi` rồi mở bằng Firefox (kéo thả vào cửa sổ, hoặc `about:addons` → ⚙ → *Install Add-on From File…*) → *Add*. Bản `.xpi` đã được Mozilla ký (phát hành ngoài AMO), cài vĩnh viễn như add-on bình thường. (Từ mã nguồn: `node tools/build-firefox.mjs` rồi nạp `dist/firefox/manifest.json` ở `about:debugging` — bản này chưa ký nên chỉ chạy tới khi đóng Firefox.)

### 3. Kiểm tra

Mở trang *Tuỳ chọn* của extension: thấy **zcall-web · Sẵn sàng** là xong. Nên bấm *Cấp quyền micro & camera* luôn ở đó. Nếu chưa thấy, tải lại extension rồi bấm *Kiểm tra lại*.

### Lưu ý theo hệ điều hành

- **Linux:** Firefox bản Snap (mặc định trên Ubuntu) chạy được, sẽ hỏi quyền một lần khi khởi chạy zcall-web (nhờ cổng WebExtensions của `xdg-desktop-portal` mà Ubuntu có sẵn). Trình duyệt cài bằng Flatpak và Chromium bản Snap không chạy được Native Messaging — dùng bản `.deb` / `.rpm` / gói của distro. Chia sẻ màn hình trên Wayland cần `xdg-desktop-portal` (GNOME / KDE có sẵn; Sway / Hyprland cần `-wlr` / `-hyprland`).
- **macOS:** chia sẻ màn hình cần cấp quyền *Screen Recording* cho trình duyệt.

## Quyền riêng tư & bảo mật

**Không có máy chủ nào của dự án này. Không thu thập, không thống kê, không gửi dữ liệu của bạn đi đâu cả** — ngoài chính máy chủ của Zalo, đúng những gì Zalo Web vốn đã làm.

| Dữ liệu | Đi đâu |
|---|---|
| Lệnh gọi / nhận / kết thúc cuộc gọi | API của Zalo, gửi **từ chính trang chat.zalo.me** bằng phiên đăng nhập của bạn |
| Âm thanh, hình ảnh, màn hình chia sẻ | Tới máy chủ cuộc gọi trong dữ liệu thiết lập cuộc gọi, mã hoá **SRTP** bằng khoá Zalo cấp — giống Zalo PC / điện thoại. zcall-web chỉ chấp nhận địa chỉ IPv4 công cộng, không bao giờ gửi vào mạng nội bộ |
| Tin nhắn, danh bạ, nhóm | **Chỉ lưu trên máy bạn**, trong thư mục bạn chọn (SQLite). Không đồng bộ lên đâu |
| Ảnh / file / video trong tin nhắn | Tải từ CDN của Zalo (danh sách tên miền cố định trong code) về thư mục lưu trên máy. Ảnh trỏ ra ngoài các tên miền đó không bao giờ được tải, nên người gửi không thể dùng ảnh để dò IP của bạn |

Cụ thể hơn:

- **Không mã từ xa.** Mọi code nằm trong extension và trong zcall-web; không `eval`, không tải script từ mạng. Content Security Policy chặn mọi kết nối của các trang extension ra ngoài tên miền Zalo.
- **Không chép bí mật.** Khi lưu tin nhắn, extension bỏ qua khoá mã hoá đầu cuối, token đăng nhập và các kho khoá của Zalo Web. Khoá SRTP của cuộc gọi chỉ nằm trong bộ nhớ của zcall-web trong lúc gọi.
- **zcall-web không mở cổng, không chạy nền.** Nó chỉ nói chuyện với trình duyệt qua *Native Messaging* (stdin / stdout), và chỉ extension này (theo ID) được phép khởi chạy nó. Cuộc gọi xong hoặc đóng trình duyệt là nó thoát.
- **Trang web không điều khiển được extension.** Tin nhắn từ trang chat.zalo.me đều bị kiểm tra (nguồn gửi, kiểu, UID phải là số, đường dẫn API trong danh sách cho phép). Cuộc gọi chỉ bắt đầu khi *bạn* bấm thật, script trong trang không bấm hộ được. Tên và nội dung tin nhắn của người khác được hiển thị dưới dạng văn bản thuần, không bao giờ chèn thành HTML.
- **File lạ không chạy được.** File người khác gửi mà không phải ảnh / video / tài liệu thông dụng (`.exe`, `.js`, `.lnk`, …) được lưu thành `.bin`.
- **Mã nguồn mở**, đọc được hết: extension là JavaScript thuần không qua build / minify; zcall-web build lại được từ mã nguồn, CI build cả ba hệ điều hành.

Quyền extension xin và lý do:

| Quyền | Để làm gì |
|---|---|
| `https://chat.zalo.me/*` | Thêm nút gọi, nhận sự kiện cuộc gọi đến, đọc tin nhắn để lưu — chỉ trên trang này |
| `nativeMessaging` | Nói chuyện với zcall-web |
| `storage` | Lưu cài đặt (bật lưu tin nhắn, lần đồng bộ cuối) |
| `alarms` | Đồng bộ tin nhắn mỗi vài phút |
| `scripting` | Gắn lại extension vào tab Zalo đang mở sau khi extension được cập nhật, để không phải tải lại trang |

Cần biết: cuộc gọi Zalo **không mã hoá đầu cuối** — đó là thiết kế của Zalo, extension không thay đổi được; cuộc gọi nhóm mà máy chủ không cấp khoá sẽ có cảnh báo đỏ *Không mã hoá*. Các giới hạn khác được ghi rõ trong tài liệu.

Chính sách quyền riêng tư đầy đủ: [PRIVACY.md](PRIVACY.md). Chi tiết kỹ thuật và danh sách các biện pháp bảo vệ: mục *Bảo mật* trong [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Phát hiện lỗ hổng xin báo riêng qua *Security → Report a vulnerability* của repo thay vì mở issue công khai.

## Tính năng

**Cuộc gọi**
- Gọi thoại và gọi video 1-1: gọi đi từ nút trên thanh tiêu đề cuộc trò chuyện, hoặc nút *Gọi lại* trên tin nhắn cuộc gọi.
- Nhận cuộc gọi đến: cửa sổ cuộc gọi tự bật lên khi tab chat.zalo.me đang mở.
- Gọi nhóm: gọi đi, nghe và xem các thành viên.
- Chia sẻ màn hình (1-1 và nhóm), đổi camera / micro / loa trong lúc gọi.
- Tin nhắn cuộc gọi được ghi vào cuộc trò chuyện như trên Zalo PC.

**Lưu tin nhắn** *(tắt mặc định)*
- Chép tin nhắn, danh bạ, nhóm và ảnh / file / video về máy mỗi vài phút — vẫn còn khi Zalo Web đã xoá bớt hoặc khi bạn đăng xuất.
- Thư mục lưu tự chọn; định dạng mở (SQLite + thư mục `media`), đọc được bằng công cụ khác.
- Xem lại và tìm kiếm trong trang *Lịch sử tin nhắn*, mở được từ nút *Lịch sử đã lưu* trên thanh tiêu đề cuộc trò chuyện.
- Sao lưu / khôi phục bằng một file `.zip`.

> Zalo Web chỉ được điện thoại đồng bộ khoảng **14 ngày** gần nhất, nên kho lưu bắt đầu từ lúc bạn bật tính năng. Muốn toàn bộ lịch sử cũ, hãy dùng Zalo PC.

## Sử dụng

1. Mở `https://chat.zalo.me` và đăng nhập.
2. **Gọi:** mở một cuộc trò chuyện → nút điện thoại hoặc máy quay trên thanh tiêu đề. Cuộc gọi đến tự bật cửa sổ khi tab Zalo đang mở.
3. **Lưu tin nhắn:** bật công tắc trong popup của extension (hoặc trang *Tuỳ chọn*). Nút *Lịch sử đã lưu* trên thanh tiêu đề mở lịch sử của cuộc trò chuyện đó.

Gỡ lỗi: cửa sổ cuộc gọi có nút **i** ở góc để xem log từng bước.

## Tình trạng

| Phần | |
|---|---|
| Gọi thoại / video 1-1, đi và đến | ✅ |
| Tin nhắn cuộc gọi, nút *Gọi lại* | ✅ |
| Chia sẻ màn hình, đổi thiết bị khi đang gọi | ✅ |
| Gọi nhóm: gọi đi, nhận cuộc gọi, camera, tiếng và hình thành viên, chia sẻ màn hình | ✅ |
| Lưu tin nhắn, ảnh / file, xem và tìm lịch sử, sao lưu / khôi phục | ✅ |
| Kết nối P2P, tự chỉnh bitrate, dự phòng TCP | ❌ chưa làm |
| Lịch sử cũ hơn 14 ngày | ❌ Zalo không gửi cho phiên web |

## Tài liệu

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — các thành phần, giao thức giữa extension và zcall-web, đồng bộ và lưu trữ, bảo mật.

## Phát triển

```bash
cd service
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Phát hành: đặt cùng một phiên bản trong `extension/manifest.json` và `service/Cargo.toml`, cập nhật link `.xpi` ở nút Firefox đầu trang và ở mục Cài đặt, rồi đẩy tag `v<phiên bản>` (ví dụ `git tag v0.1.0 && git push origin v0.1.0`). GitHub Actions build zcall-web cho 5 nền tảng, đóng gói extension cho Chrome, gửi bản Firefox cho Mozilla ký (kênh *unlisted*, cần secret `AMO_JWT_ISSUER` / `AMO_JWT_SECRET`), tạo `SHA256SUMS` + chứng thực nguồn build, và tạo một bản phát hành **nháp** để bạn xem lại rồi bấm *Publish*.

Extension là JavaScript thuần, sửa xong chỉ cần tải lại extension (và tab chat.zalo.me nếu sửa `page-hook.js` / `content.js`). `service/tests/vectors*.json` được sinh từ cài đặt JavaScript gốc của engine cuộc gọi, để bảo đảm bản Rust cho ra đúng từng byte.

## Tuyên bố miễn trừ

- ZCall Web là dự án độc lập, phi thương mại, **không liên kết, không được VNG Corporation xác nhận hay tài trợ**. "Zalo" là nhãn hiệu của VNG Corporation; tên này chỉ được dùng để mô tả phần mềm hoạt động với dịch vụ nào.
- Kho mã không chứa mã nguồn, hình ảnh hay tài nguyên nào của Zalo. Extension chỉ tương tác với trang chat.zalo.me đang chạy trong trình duyệt của bạn; tài liệu trong `docs/` mô tả giao thức để phục vụ khả năng tương thích.
- Phần mềm dùng API không chính thức và **có thể trái với Điều khoản sử dụng của Zalo**. Bạn tự chịu trách nhiệm khi dùng nó với tài khoản của mình, kể cả việc tài khoản bị hạn chế hoặc khoá.
- Kho tin nhắn chứa dữ liệu cá nhân của những người bạn trò chuyện. Nó chỉ nằm trên máy bạn; hãy giữ nó an toàn và không chia sẻ khi chưa có sự đồng ý của họ.
- Phần mềm được cung cấp **"nguyên trạng"**, không có bất kỳ bảo đảm nào — xem [LICENSE](LICENSE).

## Giấy phép

[BSD-3-Clause](LICENSE).

Một phần code mã hoá / đóng gói gói tin cuộc gọi được port từ [Zalo for Linux](https://github.com/VN-Linux-Family/zalo-for-linux) (BSD-3-Clause, © doandat943 và Việt Nam Linux Family) — xem [NOTICE](NOTICE). Khi phân phối lại, giữ nguyên cả `LICENSE` lẫn `NOTICE`.
