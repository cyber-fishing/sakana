use std::path::PathBuf;
use std::sync::Arc;

/// Result Presentation：Module 决定展示什么，Core/Rune UI 决定怎么画。
///
/// 文本统一 `Arc<str>`，避免绑定任何 UI 框架的字符串类型。
#[derive(Clone, Debug)]
pub struct ResultPresentation {
    pub title: Arc<str>,
    /// 可选标题命中高亮字节区间（由模块按字面或拼音音节对齐计算，UTF-8 合法边界）。
    pub title_highlights: Vec<(usize, usize)>,
    pub subtitle: Option<Arc<str>>,
    pub icon: Option<ResultIcon>,
    /// 当无光栅图标时展示的克制单色符号/字形（如 `⌘`、`★`、`⎘`）。
    pub glyph: Option<Arc<str>>,
    pub badges: Vec<ResultBadge>,
    pub accessory: Option<ResultAccessory>,
    /// 可选右侧多模态预览（文本全文、图片缩略图、文件列表）；
    /// `None` 时 UI 保持极简单列布局。
    pub preview: Option<ResultPreview>,
}

impl ResultPresentation {
    pub fn new(title: impl Into<Arc<str>>) -> Self {
        Self {
            title: title.into(),
            title_highlights: Vec::new(),
            subtitle: None,
            icon: None,
            glyph: None,
            badges: Vec::new(),
            accessory: None,
            preview: None,
        }
    }
}

/// 协议自有位图（RGBA8 straight alpha），不依赖任何 UI 纹理类型。
#[derive(Clone, Debug)]
pub enum ResultIcon {
    Raster(IconImage),
}

/// 像素契约：RGBA8、row-major、sRGB、straight alpha，`rgba.len() == width * height * 4`。
///
/// UI 按 `Arc` 指针缓存 GPU 纹理，Module 对同一张缓存图标必须复用同一个 `Arc<[u8]>`。
#[derive(Clone, Debug)]
pub struct IconImage {
    pub rgba: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

impl IconImage {
    pub fn new(rgba: Arc<[u8]>, width: u32, height: u32) -> Self {
        debug_assert_eq!(
            rgba.len() as u64,
            width as u64 * height as u64 * 4,
            "rgba.len() == width * height * 4"
        );
        Self {
            rgba,
            width,
            height,
        }
    }
}

/// 多模态右侧预览载荷。仅在模块需要展示富信息（如剪贴板/收藏片段）时附带。
#[derive(Clone, Debug)]
pub enum ResultPreview {
    Text {
        content: Arc<str>,
        metadata: Vec<(Arc<str>, Arc<str>)>,
    },
    Image {
        /// 磁盘上的低分辨率预览图或原图路径（不强迫常驻内存）。
        path: PathBuf,
        /// 已解码好的小尺寸缩略图（如 360px 宽）；为 None 时 UI 按需显示占位元信息。
        thumbnail: Option<IconImage>,
        width: u32,
        height: u32,
        file_size: u64,
        metadata: Vec<(Arc<str>, Arc<str>)>,
    },
    FileList {
        paths: Vec<Arc<str>>,
        metadata: Vec<(Arc<str>, Arc<str>)>,
    },
}

#[derive(Clone, Debug)]
pub struct ResultBadge {
    pub text: Arc<str>,
}

/// 右侧辅助信息。
#[derive(Clone, Debug)]
pub enum ResultAccessory {
    Text(Arc<str>),
    Shortcut(Arc<str>),
}
