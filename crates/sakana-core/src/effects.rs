/// Core 输出的平台无关效果，由编排层执行。
/// Core 零 I/O、零 UI 框架依赖、零平台 API 依赖。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreEffect {
    ShowLauncher,
    HideLauncher,
    FocusInput,
    /// 隐藏启动器并把焦点交还前一个前台应用后，触发粘贴（macOS Cmd+V）。
    PasteToPreviousApp,
    QuitApplication,
}
