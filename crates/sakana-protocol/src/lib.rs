//! sakana-protocol —— Core ↔ Module 协议。
//!
//! 本 crate 只包含平台中立的数据类型、trait 定义与诊断日志 sink
//! (std-only)，不含任何平台或 UI 框架代码。

mod action;
mod context;
mod error;
mod hotkey;
mod item;
mod launcher_module;
pub mod log;
mod module;
mod outcome;
mod presentation;
mod settings;
mod wake_widget;

pub use action::{ActionDescriptor, ActionId, Shortcut};
pub use context::{
    LogLevel, ModuleContext, ModuleEvent, ModuleEventSend, ModuleEventSink, ModuleLog,
    ModuleLogger, ModuleSettings, ModuleStorage, StorageScope, UsageRead, UsageReader, UsageStat,
};
pub use error::ModuleError;
pub use hotkey::{Hotkey, HotkeyParseError, Key, Modifiers};
pub use item::{ItemId, ModuleItem};
pub use launcher_module::{
    ActivationFuture, LauncherDescriptor, LauncherModule, QueryContext, QueryFilter, QueryFuture,
    QueryResponse, QueryResult,
};
pub use module::{Module, ModuleDescriptor, ModuleId};
pub use outcome::{
    ModuleOutcome, OutcomeStatus, PostCloseAction, PromptRequest, SessionDisposition,
    UsageRecordRequest,
};
pub use presentation::{
    IconImage, ResultAccessory, ResultBadge, ResultIcon, ResultPresentation, ResultPreview,
};
pub use settings::{
    ApplyPolicy, SettingKey, SettingKind, SettingOption, SettingSpec, SettingValue,
    SettingsChangeSet, SettingsSchema,
};
pub use wake_widget::{WakeWidget, WakeWidgetItem, WakeWidgetProvider};
