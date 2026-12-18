# sakana macOS 架构与打包说明

> 自 `v0.8.0`（§154）起，`sakana` 已从旧版 Windows + GPUI（归档于 `archive/main-gpui`）全面转向 **macOS 优先 + Rune UI** 架构。

## 核心能力映射

| 能力 | 实现位置 | 说明 |
| :--- | :--- | :--- |
| 非抢焦浮窗（`NSPanel`）与磨砂材质 | `sakana-ui`（Rune 原生） | `WindowOptions::launcher_panel()` + `SystemMaterial::Popover` + `WideColorDepth::Compact` |
| 全局热键 / 菜单栏托盘 / 登录项 / 单实例 | `sakana`（Rune `desktop-shell`） | `register_shortcut_named` / `unregister_shortcut`（零重启实时重绑与冲突回滚）/ `Tray`（单色模板图标）/ `login_item` / `single_instance` |
| 唤起强切英文输入法 | `sakana-macos::ime` | Carbon `TISSelectInputSource` 切 ASCII 输入源，隐藏恢复（受 `core.force_english` 控制） |
| 多模态剪贴板监听与大图直落盘 | `sakana-macos::pasteboard` + `sakana-module-clipboard` | `App::on_clipboard_change` + `NSPasteboard` 隐私过滤 + >256 KiB 直落盘 + 短命子进程缩略图 |
| 直接粘贴到前一个前台应用 | `sakana-macos::paste` | 关窗退避 45 ms 后发 `CGEvent` `Cmd+V`（`AXIsProcessTrusted` 守卫，无权限优雅退化为仅复制） |
| `.app` 发现、中文本地化名与 `.icns` 图标 | `sakana-macos::{apps,icns}` | 纯 Rust 解析 `Info.plist` / `zh-Hans.lproj/InfoPlist.strings` / `.icns` PNG 块（64px 磁盘缓存 + 96 槽 LRU） |
| 堆页即时回收 | `sakana-macos::malloc` + `macos/Info.plist` | `MallocLargeCache=0` + `rest_after(2s)` + `on_memory_warning` 收缩缓存 |

## 打包与运行

```sh
./scripts/build-macos.sh     # 产出 dist/sakana.app（含 LSUIElement 与 MallocLargeCache=0）
open dist/sakana.app
```

首次使用「直接粘贴到当前应用」时，需在 macOS「系统设置 → 隐私与安全性 → 辅助功能」中授予 `sakana.app` 权限；未授权时自动退化为仅写入剪贴板，启动阶段绝不预弹权限框。
