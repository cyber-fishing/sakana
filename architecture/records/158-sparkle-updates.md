# §158 Sparkle 安全更新与 v0.9.0 发布链路

## 决定

macOS 正式 app bundle 使用固定版本 **Sparkle 2.11.0** 提供检查更新、用户确认、下载、校验、安装与重启。更新 feed 固定为：

`https://github.com/cyber-fishing/sakana/releases/latest/download/appcast.xml`

设置中心增加：

- `core.auto_update_check`：默认开启，每天检查一次；
- “立即检查更新”：调用 Sparkle 标准原生 UI，明确报告检查结果；
- 当前版本展示。

自动检查不等于静默安装：`automaticallyDownloadsUpdates = NO`，发现更新后由用户确认。Linux 与非正式 bundle 使用显式不可用行为，不影响无头测试。

## 信任根与供应链

- Sparkle 二进制发行包由 `scripts/fetch-sparkle.sh` 固定版本并校验 SHA256。
- `Sparkle.framework` 放入 `Contents/Frameworks`；正式 bundle 只保留相对 `@rpath`。
- `SUPublicEDKey` 是应用内唯一更新签名公钥；私钥只放 GitHub Actions secret `SPARKLE_EDDSA_PRIVATE_KEY`。
- Release 使用官方 `generate_appcast --ed-key-file -`，私钥经 stdin 传入，不写仓库、不进命令行参数或日志。
- appcast 指向版本化 DMG URL，包含文件长度与 `sparkle:edSignature`。SHA256SUMS 仍是下载完整性辅助信息，不替代 EdDSA 信任根。
- DMG、ZIP、SHA256SUMS 先发布，appcast 最后上传，避免 feed 先于更新包可见。
- 公钥仍为占位符时，正式打包脚本直接失败；不得发布无法对应私钥的更新配置。

## 边界

- Core 只拥有自动检查布尔设置与持久化，不依赖平台或 Sparkle。
- `sakana-macos` 是唯一包含 Sparkle FFI 的 crate；Objective-C 控制器仅在主线程创建和调用。
- `sakana-ui` 只发送 `SettingsAction::CheckForUpdates`，不直接访问 Sparkle。
- composition root 在事件循环就绪后同步初始设置，并在成功提交设置后同步新值。
- Sparkle 自动调度、版本比较、签名验证和安装生命周期由成熟实现负责，不自行替换正在运行的二进制。

## 验证

Linux 运行完整 workspace 门禁与设置动作无头测试。macOS CI 额外编译 Objective-C 桥、获取固定 framework、执行 bundle 打包和 CLI smoke。Release 的 `generate_appcast` 会检查 app 内公钥与签名私钥是否匹配。真实下载安装与重启仍需 macOS 环境验证，Linux 验证不能替代该结论。
