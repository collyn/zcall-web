# Privacy Policy — ZCall Web

*Last updated: 2026-12-03 · [Tiếng Việt bên dưới](#chính-sách-quyền-riêng-tư--zcall-web)*

ZCall Web is a browser extension (with a small local helper program, `zcall-web`) that adds voice / video calls and a local message archive to Zalo Web (chat.zalo.me). It is an independent open-source project, not affiliated with or endorsed by VNG or Zalo.

**This project has no servers. It does not collect, sell, share or transfer any of your data to the developer or to any third party, and it contains no analytics, tracking or advertising.**

## What the extension handles, and where it goes

| Data | Where it goes |
|---|---|
| Call signalling (start / answer / end a call) | Zalo's own API, sent from your chat.zalo.me tab with your existing Zalo session |
| Call audio, video and screen sharing | Zalo's call servers named in the call setup, encrypted with SRTP using keys issued by Zalo (as Zalo's own apps do). Only public IPv4 addresses are accepted |
| Messages, contacts, groups (only if you turn on *Lưu tin nhắn* / message archive) | Stored **only on your computer**, in a folder you choose (SQLite). Never uploaded anywhere |
| Images / files / videos in messages (archive only) | Downloaded from Zalo's CDNs (a fixed list of Zalo domains) into that local folder. Images pointing anywhere else are never loaded |
| Settings (archive on/off, last sync result) | The browser's extension storage on your computer |

The extension does **not** copy Zalo's end-to-end encryption keys, login tokens or other secrets. Call keys exist only in the memory of `zcall-web` during a call.

## Local helper program

`zcall-web` runs on your computer and talks to the browser only through Native Messaging (standard input / output). It opens no listening port, does not run in the background, and only this extension (by ID) is allowed to start it. It connects only to Zalo's servers, as described above.

## Permissions

| Permission | Purpose |
|---|---|
| `https://chat.zalo.me/*` | Add call buttons, receive incoming-call events and read messages for the archive — on this site only |
| `nativeMessaging` | Talk to `zcall-web` |
| `storage` | Keep settings |
| `alarms` | Sync the message archive every few minutes |
| `scripting` | Re-attach to open Zalo tabs after the extension updates |

## Your control

Turning off the archive stops all message copying. Your archive is a folder on your disk: you can move, back up or delete it at any time. Uninstalling the extension and running `zcall-web --uninstall` removes the registration; delete the `zcall-web` program file and the archive folder yourself if you no longer want them.

## Contact

Questions or concerns: open an issue at <https://github.com/collyn/zcall-web/issues>. The full source code is available in the same repository.

---

# Chính sách quyền riêng tư — ZCall Web

*Cập nhật: 03-12-2026*

ZCall Web là extension trình duyệt (kèm chương trình nhỏ `zcall-web` chạy trên máy) thêm gọi thoại / video và kho lưu tin nhắn trên máy cho Zalo Web (chat.zalo.me). Đây là dự án mã nguồn mở độc lập, không liên kết hay được VNG / Zalo bảo trợ.

**Dự án không có máy chủ nào. Không thu thập, không bán, không chia sẻ hay gửi dữ liệu của bạn cho nhà phát triển hay bất kỳ bên thứ ba nào; không có thống kê, theo dõi hay quảng cáo.**

- **Cuộc gọi:** lệnh gọi đi qua API của Zalo từ chính tab chat.zalo.me; âm thanh / hình ảnh đi tới máy chủ cuộc gọi của Zalo, mã hoá SRTP bằng khoá Zalo cấp.
- **Tin nhắn, danh bạ, nhóm, ảnh / file** (chỉ khi bật *Lưu tin nhắn*): chỉ lưu trên máy bạn, trong thư mục bạn chọn; ảnh / file chỉ tải từ tên miền của Zalo.
- **Không chép bí mật:** không chép khoá mã hoá đầu cuối, token đăng nhập hay kho khoá của Zalo Web.
- **zcall-web** không mở cổng, không chạy nền, chỉ extension này được khởi chạy nó, và chỉ kết nối tới máy chủ của Zalo.
- **Quyền kiểm soát:** tắt *Lưu tin nhắn* là dừng chép; thư mục lưu thuộc về bạn — chuyển, sao lưu hay xoá lúc nào cũng được.

Liên hệ: mở issue tại <https://github.com/collyn/zcall-web/issues>.
