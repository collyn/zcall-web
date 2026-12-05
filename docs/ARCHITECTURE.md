# Kiến trúc

```
chat.zalo.me (tab)
  page-hook.js  [MAIN world]   bắt sự kiện cuộc gọi của trang; gọi API cuộc gọi bằng phiên của trang;
                               đọc + giải mã tin nhắn từ IndexedDB của Zalo Web cho kho lưu trữ
  content.js    [isolated]     cầu nối page-hook ↔ extension; nút gọi / lịch sử trên thanh tiêu đề;
                               nút "Gọi lại" trên tin nhắn cuộc gọi
        │ runtime messages
background.js + sync.js        nhận sự kiện, mở cửa sổ gọi, chuyển lệnh API tới tab Zalo;
                               đồng bộ kho tin nhắn mỗi 2 phút (alarms)
        │
call.html / group.html         một cuộc gọi 1-1 / nhóm: trạng thái, thiết bị, giao diện
media.js                       mic → Opus, camera / màn hình → H.264 (WebCodecs); giải mã, phát, vẽ
history.html                   xem / tìm kho tin nhắn
popup.html / options.html      trạng thái, bật lưu tin nhắn, cài đặt, sao lưu
        │ runtime.connectNative("zalo_web_call") — JSON có tiền tố độ dài, qua stdin / stdout
zcall-web (Rust)               trình duyệt tự khởi chạy, tự thoát khi cổng đóng
  media                        UDP tới máy chủ cuộc gọi của Zalo, SRTP, đóng gói / ráp RTP, RTCP
  store/                       SQLite + thư mục media, tải ảnh / file từ CDN Zalo, sao lưu .zip
```

## Phân việc

| Thành phần | Làm gì | Vì sao ở đây |
|---|---|---|
| page-hook | API cuộc gọi, sự kiện cuộc gọi, giải mã tin nhắn | cần phiên đăng nhập và các module của chính trang Zalo |
| content.js | cầu nối, nút trên giao diện Zalo | chỉ content script vừa thấy DOM vừa gọi được API extension |
| background / sync | điều phối, kiểm tra mọi tin nhắn, đồng bộ định kỳ | sống độc lập với tab và cửa sổ |
| call / group + media | trạng thái cuộc gọi, mic / loa / camera, mã hoá âm thanh / hình | trình duyệt có sẵn khử vang, bộ mã hoá phần cứng, quyền thiết bị |
| zcall-web | UDP, SRTP, RTCP, nhịp gửi; SQLite, tải file | trình duyệt không gửi được UDP và không ghi được file tuỳ ý |

## Native Messaging

- Tên host: `zalo_web_call`. Đăng ký bằng `zcall-web --install` (`service/src/install.rs`): Linux / macOS ghi manifest vào thư mục `NativeMessagingHosts` của từng trình duyệt trong thư mục người dùng; Windows ghi manifest vào `%LOCALAPPDATA%\zcall-web\` và khoá `HKCU\Software\<trình duyệt>\NativeMessagingHosts\zalo_web_call`.
- Chỉ extension có ID `pipkijbndmlmgifpomegefhflkfbbapb` (Chrome Web Store), `belkcmmemknbhomkipfhjgbkcjlncddm` (Chrome, bản nạp từ mã nguồn, cố định nhờ `key` trong manifest) hoặc `zcall-web@collyn` (Firefox) được khởi chạy host. ID khác: `zcall-web --install --chrome-id <id>`.
- Mỗi `connectNative` = một tiến trình = tối đa một cuộc gọi. Cổng đóng → stdin hết → host kết thúc cuộc gọi rồi thoát. Kho lưu trữ dùng cổng riêng, không cần cuộc gọi.
- Khung: `u32` độ dài + JSON UTF-8. Tin từ host ≤ 1 MB (giới hạn của trình duyệt); media đi dạng base64.

### Cuộc gọi

| Hướng | Tin nhắn | Ghi chú |
|---|---|---|
| → | `{"op":"hello"}` / ← `{"op":"hello","ok":true,"version"}` | |
| → | `{"op":"prepare","role":"caller"\|"callee","callId","localUid","peerUid","sessId","servers":["ip:port",…],"srtpKey"?}` | thử các máy chủ cuộc gọi, chọn cái trả lời nhanh nhất. `srtpKey` = `zrtc_config.srtpKey` nếu Zalo gửi: đó là khoá SRTP của cuộc gọi, không có thì dùng 30 byte đầu của `sessId` |
| ← | `{"op":"prepared","ok","best":{"server","rttMs"},"answered","refused"}` | |
| → | `{"op":"start","server"\|null}` / ← `{"op":"started","server"}` | bắt đầu gửi / nhận media |
| → | `{"op":"stop"}` / ← `{"op":"stopped"}` | |
| → | `{"op":"audio","d":"<Opus 20 ms>"}` / ← `{"op":"audio","seq","d"}` | host lo SRTP, số thứ tự, thời gian |
| → | `{"op":"video","key","d":"<H.264 Annex-B>"}` / ← `{"op":"video","key","ts","d"}` | một khung; host cắt gói / ráp lại |
| ← | `{"op":"keyframe","why"}` / → `{"op":"pli"}` | xin / được xin khung khoá |
| ← | `{"op":"peerMedia","server"}` | gói đầu tiên của bên kia: họ đã bắt máy |
| ← | `{"op":"stats","stats":{…}}` | mỗi 5 s |
| ← | `{"op":"error","for":"<op>","error"}` | |

Gọi nhóm: `prepare` có `"group":true`, `hostCall`, `zrtcConfig`. Thêm:

| Hướng | Tin nhắn | Ghi chú |
|---|---|---|
| ← | `{"op":"plan","width","height","fps","kbps","keyMs","shareKbps"}` | thông số camera cần mã hoá (theo cấu hình cuộc gọi, có giới hạn trên) |
| ← | `prepared` thêm `"layout","encrypted"` | `encrypted: false` → cửa sổ gọi hiện cảnh báo "Không mã hoá" |
| → | `{"op":"audio","d","level"}` | kèm mức âm lượng |
| → | `{"op":"camera","on"}` / `{"op":"tile","ssrc","width"}` / `{"op":"pli","ssrc"}` | báo bật camera; kích thước ô của từng người (chọn chất lượng); xin khung khoá |
| → | `{"op":"shareStart","shareId"}` / `{"op":"shareVideo","key","d"}` / `{"op":"shareStop"}` / ← `{"op":"shareStarted","ok"}` | chia sẻ màn hình |
| ← | `{"op":"audio"\|"video","ssrc",…}` | media của từng thành viên |
| ← | `{"op":"roster","uids"}` / `{"op":"memberLeft","uid"}` / `{"op":"removed","reason"}` | ai đang trong phòng |

### Kho tin nhắn

Các lệnh `store*` chạy trên luồng riêng (không làm trễ cuộc gọi). Lỗi luôn là `{"op":"error","for":"<op>","error"}`.

| Lệnh | Làm gì |
|---|---|
| `storeConfig` | thư mục đang dùng, mặc định, thống kê từng tài khoản |
| `storeSetDir {dir, move}` | đổi thư mục (đường dẫn tuyệt đối; từ chối gốc ổ đĩa, thư mục home và cha của nó) |
| `storePut {account, kind, records}` | ghi một lô bản ghi (`message`, `conversation`, `user`, `group`, `reaction`, `quote`, `member`) trong một transaction |
| `storeCursor {account}` | mốc thời gian mới nhất đã có, để đồng bộ tiếp từ đó |
| `storeFetchMedia {account, limit}` | tải ảnh / file còn thiếu, mới nhất trước |
| `storeConversations`, `storeQuery`, `storeSearch`, `storeUsers` | đọc cho trang lịch sử |
| `storeMediaData {mediaId}` | nội dung một ảnh đã tải (≤ 700 KB; JPEG XL được đổi sang JPEG) |
| `storeBackup {path, account}` / `storeRestore {path, overwrite}` | sao lưu / khôi phục `.zip` |

## Đồng bộ tin nhắn

1. Mỗi 2 phút (hoặc khi bấm *Đồng bộ*), `sync.js` hỏi zcall-web mốc mới nhất (`storeCursor`).
2. Nó nhờ page-hook trong tab chat.zalo.me đọc các bản ghi mới hơn từ IndexedDB của Zalo Web, theo một danh sách kho cố định (tin nhắn, hội thoại, người dùng, nhóm, thành viên, reaction, trích dẫn). Nội dung và tên được giải mã bằng chính hàm của trang. Kho khoá và token không bao giờ được đọc.
3. Bản ghi được gửi sang zcall-web theo lô (`storePut`), rồi zcall-web tải ảnh / file mà tin nhắn trỏ tới (`storeFetchMedia`, tối đa 3 phút mỗi lượt).

Khi extension được tải lại, content script cũ trong tab Zalo mất kết nối; background tự chèn bản mới và thử lại.

## Lưu trữ trên máy

- Tệp cấu hình (khoá `dir`): Linux `~/.config/zalo-web-call/config.json`, macOS `~/Library/Application Support/zalo-web-call/config.json`, Windows `%APPDATA%\zalo-web-call\config.json`.
- Thư mục dữ liệu mặc định: Linux `~/.local/share/zalo-web-call`, macOS `~/Library/Application Support/zalo-web-call/data`, Windows `%LOCALAPPDATA%\zalo-web-call`.
- Mỗi tài khoản: `<dir>/<uid>/store.sqlite` + `<dir>/<uid>/media/<convId>/<mediaId>.<ext>`.
- Bảng chính: `message`, `conversation`, `user`, `grp`, `member`, `reaction`, `quote`, `media`. Mỗi bảng giữ vài cột để tìm kiếm / sắp xếp và cột `raw` là nguyên bản ghi JSON, nên không mất trường nào và đọc được bằng công cụ SQLite bất kỳ.
- SQLite ở chế độ WAL, không giữ kết nối giữa các lệnh: nhiều tiến trình host dùng chung được.

## Trang lịch sử

`history.html` mở cổng Native Messaging riêng và chỉ đọc: danh sách hội thoại, tin nhắn theo trang, tìm kiếm, tên / ảnh thành viên. Ảnh hiển thị từ bản đã tải (`storeMediaData`), không có thì từ CDN của Zalo.

## Bảo mật

Mô hình: tab chat.zalo.me là phiên đăng nhập của chính người dùng. Mọi thứ extension nhận từ trang, từ tin nhắn và từ người gọi được coi là **dữ liệu chưa tin cậy**.

### Mạng

- Extension không có máy chủ riêng, không thống kê, không tải code từ mạng. Kết nối duy nhất của extension là API cuộc gọi của Zalo (từ trong trang) và ảnh từ CDN của Zalo.
- CSP của các trang extension: `script-src 'self'`, `connect-src 'self'`, ảnh chỉ từ `'self'`, `data:`, `blob:` và các tên miền Zalo (`*.zadn.vn`, `*.zdn.vn`, `*.zalo.me`, `*.zaloapp.com`, `*.dlmd.me`, `*.dlfl.vn`). Ảnh đại diện / ảnh trong tin nhắn trỏ ra ngoài danh sách này bị bỏ (`ZwcNative.zaloImage`), nên người gửi không thể dùng ảnh để biết IP của bạn.
- zcall-web chỉ có một client HTTP: tải media qua `https` tới đúng các tên miền trên (không IP, không cổng lạ, không user:pass), phân giải DNS ra địa chỉ riêng / loopback bị từ chối, chuyển hướng tối đa 3 lần và kiểm lại mỗi lần, ≤ 100 MB mỗi tệp.
- UDP chỉ gửi tới máy chủ cuộc gọi có trong `prepare` (≤ 16), phải là **IPv4 công cộng**: loopback, mạng riêng, CGNAT, link-local, multicast, 192.0.0/24, 198.18/15, 240/4 bị từ chối, nên không thể dùng host để gửi gói vào mạng LAN. Gói đến từ địa chỉ khác bị bỏ. Host dùng một socket UDP ngẫu nhiên cho cuộc gọi và không nghe kết nối TCP nào.

### Mã hoá cuộc gọi

Âm thanh / hình đi bằng **SRTP** với khoá do Zalo cấp cho cuộc gọi (trong dữ liệu thiết lập cuộc gọi). Đây là cách Zalo làm: **không phải mã hoá đầu cuối** — máy chủ của Zalo đọc được, và ai biết khoá phiên cũng vậy. Cuộc gọi nhóm mà cấu hình không có khoá thì media không mã hoá; cửa sổ gọi hiện cảnh báo đỏ "Không mã hoá".

### Trang web và extension

- page-hook chỉ gọi đường dẫn `/api/voicecall/[a-z0-9/]+`; background kiểm tra lại và chỉ nhận lệnh API từ trang của chính extension, content script không gửi được.
- Nút gọi trên thanh tiêu đề và nút "Gọi lại" chỉ phản ứng với cú bấm thật (`isTrusted`): script trong trang không tự bắt đầu cuộc gọi được.
- Sự kiện cuộc gọi chỉ nhận từ tab `https://chat.zalo.me/`; cuộc gọi đến cũ hơn 2 phút bị bỏ. Cuộc gọi đến luôn cần bấm *Trả lời*.
- UID phải là số, convId phải khớp `^g?\d{1,25}$`. Tên và nội dung tin nhắn được đưa vào bằng `textContent`; liên kết chỉ nhận `https://`. Không có `innerHTML` với dữ liệu ngoài, không có `web_accessible_resources`.
- Dữ liệu cuộc gọi đến (có khoá phiên) nằm trong `storage.session` (chỉ trong RAM, content script không đọc được) và bị xoá khi cửa sổ gọi đóng.
- Log ở nút *i* chỉ có IP máy chủ, số liệu và mã lỗi, không có khoá phiên / imei.

**Giới hạn đã biết:** page-hook và content.js trao đổi qua `window.postMessage`, nên một script độc hại *đã chạy được trong trang chat.zalo.me* (ví dụ lỗi XSS của Zalo) có thể đọc tin nhắn đã giải mã lúc đồng bộ. Script như vậy vốn đã đọc được mọi tin nhắn bằng chính các hàm của trang, nên extension không mở thêm quyền mới, nhưng không chặn được điều đó. Nút "Gọi lại" được nhận ra theo chữ trên tin nhắn.

### Lưu trữ

- Chỉ ghi trong thư mục dữ liệu đã chọn. Mọi tên thành phần đường dẫn đều được kiểm (uid chỉ số, convId như trên, mediaId chỉ `[A-Za-z0-9_.-]`); đọc file cho trang lịch sử kiểm tra đường dẫn thật nằm trong thư mục tài khoản. Unix: thư mục 0700, tệp 0600.
- Không nhận bản ghi có khoá kiểu `keyPair`, `privKey`, `refreshToken`, `identityKey`, `signedPreKey`, `preKey`, `sessionRecord` ở bất kỳ độ sâu nào.
- File người khác gửi chỉ giữ đuôi nếu là ảnh / video / âm thanh / tài liệu / nén thông dụng; còn lại (`.exe`, `.js`, `.lnk`, `.sh`, …) lưu thành `.bin`, không chạy được bằng một cú nhấp đúp.
- Ảnh JPEG XL lớn hơn 64 megapixel bị từ chối trước khi giải mã; một lệnh bị lỗi bất ngờ chỉ trả lỗi cho lệnh đó, không làm treo các lệnh sau.
- SQL luôn có tham số; tìm kiếm `LIKE` thoát `%` / `_`.
- Khôi phục: mọi mục trong zip phải có dạng `<uid>/store.sqlite*` hoặc `<uid>/media/<tên an toàn>/…`: không đường dẫn tuyệt đối, `..`, `\`, symlink hay mục mã hoá; ≤ 20 GB, ≤ 1 000 000 mục; giải nén vào thư mục tạm rồi mới đưa vào chỗ. File sao lưu nên coi như dữ liệu tin cậy: chỉ khôi phục file của chính bạn.

### zcall-web

- `unsafe` bị cấm (`unsafe_code = "forbid"`).
- Giới hạn đầu vào: tin nhắn từ trình duyệt ≤ 8 MB, Opus ≤ 1275 byte, một khung hình ≤ 1 MB và ≤ 2048 gói, hàng chờ video ≤ 4096 gói, khoá phiên ≤ 512 byte, ≤ 64 thành viên được giữ trạng thái. Thông số mã hoá hình từ cấu hình gọi nhóm bị giới hạn (≤ 1920×1080, ≤ 60 fps, ≤ 8 Mbps).
- `tests/robustness.rs`: hàng trăm nghìn gói ngẫu nhiên (cả gói SRTP hợp lệ chứa rác) không làm host panic.
- `--install` chỉ ghi vào thư mục người dùng (và `HKCU` trên Windows), manifest chỉ cho đúng ID extension.
