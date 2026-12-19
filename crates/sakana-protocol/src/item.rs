use crate::module::ModuleId;
use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// Item ID。保留至今的原因:PresentationInvalidated 事件寻址、
/// Core 在 ResultState 内的行标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(pub u64);

/// ModuleItem —— owned opaque handle。
///
/// v0.2:`payload` 是 `Arc<dyn Any + Send + Sync>`。Core 只保存、传递它,
/// **从不调用 `downcast_ref`**——只有创建它的 Module 知道 `T` 是什么。
/// item 的生命周期由 Rust ownership 表达:Core 还显示这个结果,payload 就活着;
/// 不需要全局 `HashMap<ItemId, Entry>` 查表,没有清理时机问题,没有 UI 线程锁。
#[derive(Clone)]
pub struct ModuleItem {
    id: ItemId,
    score: i32,
    owner: Option<ModuleId>,
    payload: Arc<dyn Any + Send + Sync>,
}

impl ModuleItem {
    pub fn new<T>(id: ItemId, payload: T) -> Self
    where
        T: Any + Send + Sync + 'static,
    {
        Self {
            id,
            score: 0,
            owner: None,
            payload: Arc::new(payload),
        }
    }

    /// 附带归一化相关度得分（用于跨模块全局混搜时的确定性合并排序）。
    pub fn with_score(mut self, score: i32) -> Self {
        self.score = score;
        self
    }

    pub fn score(&self) -> i32 {
        self.score
    }

    /// 由 Core 在接收 `QueryCompleted` 时标记该条目的真实归属模块（用于全局混搜时的路由）。
    pub fn with_owner(mut self, owner: ModuleId) -> Self {
        self.owner = Some(owner);
        self
    }

    pub fn owner(&self) -> Option<&ModuleId> {
        self.owner.as_ref()
    }

    pub fn id(&self) -> ItemId {
        self.id
    }

    /// 仅供创建本 item 的 Module 使用。Core 调用它是架构违规。
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }
}

impl fmt::Debug for ModuleItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModuleItem")
            .field("id", &self.id)
            .field("score", &self.score)
            .field("owner", &self.owner)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_accessors_downcast_and_debug() {
        let item = ModuleItem::new(ItemId(7), "payload".to_string())
            .with_score(42)
            .with_owner(ModuleId::from_static("app"));
        assert_eq!(item.id(), ItemId(7));
        assert_eq!(item.score(), 42);
        assert_eq!(item.owner().map(ModuleId::as_str), Some("app"));
        assert_eq!(
            item.downcast_ref::<String>().map(String::as_str),
            Some("payload")
        );
        assert!(item.downcast_ref::<u32>().is_none());
        let dbg = format!("{item:?}");
        assert!(dbg.contains("ModuleItem") && dbg.contains("42"));
    }
}
