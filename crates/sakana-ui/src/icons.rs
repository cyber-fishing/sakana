//! 统一 24pt 线框图标，不依赖系统字体是否包含技术符号。
use rune::Icon;

macro_rules! outline {
    ($name:ident, $path:literal) => {
        pub static $name: Icon = Icon {
            name: concat!("sakana-", stringify!($name)),
            view: 24.0,
            body: concat!(r#"<path fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d=""#,
                $path, r#""/>"#),
        };
    };
}

outline!(
    SEARCH,
    "M18 10.5a7.5 7.5 0 1 1-15 0a7.5 7.5 0 1 1 15 0M16 16l5 5"
);
outline!(BACK, "M10 5l-7 7 7 7M3 12h18");
outline!(CLOSE, "M6 6l12 12M6 18L18 6");
outline!(APPS, "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z");
outline!(
    SLIDERS,
    "M3 7h4m5 0h9M3 17h9m5 0h4M12 7a2.5 2.5 0 1 1-5 0a2.5 2.5 0 1 1 5 0M17 17a2.5 2.5 0 1 1-5 0a2.5 2.5 0 1 1 5 0"
);
outline!(
    CLIP,
    "M8 5H6a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2M8 2h8v5H8zM8.5 12h7M8.5 16h5"
);
outline!(
    STAR,
    "M12 2l3.1 6.4 7 1-5.1 5 1.2 7-6.2-3.3-6.2 3.3 1.2-7-5.1-5 7-1z"
);
outline!(COMMAND, "M4 5l7 7-7 7M13 19h8");
outline!(
    LINK,
    "M10 14a5 5 0 0 1 0-7l3-3a5 5 0 0 1 7 7l-2 2M14 10a5 5 0 0 1 0 7l-3 3a5 5 0 0 1-7-7l2-2"
);
outline!(FILE, "M5 2h9l5 5v15H5zM14 2v6h5M9 13h6M9 17h4");
outline!(PHOTO, "M3 4h18v16H3zM3 17l6-6 5 5 3-3 4 4M16 8h.5");
outline!(
    CALC,
    "M4 7h6M7 4v6M14 7h6M5 15l4 4M5 19l4-4M14 15h6M14 19h6"
);
