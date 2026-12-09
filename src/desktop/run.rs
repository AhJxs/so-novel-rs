use std::borrow::Cow;

use anyhow::Result;
#[cfg(target_os = "linux")]
use gpui_kit::WindowDecorations;
use gpui_kit::assets::Assets;
use gpui_kit::component::TitleBar;
use gpui_kit::{
    App, AppContext, AssetSource, Bounds, KeyBinding, QuitMode, SharedString,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
#[cfg(target_os = "macos")]
use gpui_kit::{Menu, MenuItem};

use super::actions::Quit;
use super::model::AppModel;
use super::{RootView, drain_loop, register_key_bindings, themes};
// 把 `AppConfig.language`（应用语言）映射到 `gpui_kit::component` 接受的 locale 字符串。
//
// **只**对应"应用 UI 语言"（`Language`），跟"书源语言"（`LangType`）无关。
use crate::i18n;

// 组件默认图标集（`Assets`）只含 106 个常用 Lucide 图标，工具箱用到的这几个不在其中；
// 单独嵌入，避免为 4 个图标引入完整的 1830 个 SVG 目录。
gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [SlidersHorizontal, ArrowRightLeft, FileOutput, Languages]
);

/// 应用资源源：先查工具箱额外图标，再回落组件默认图标集。
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        ExtraIcons
            .load(path)?
            .map_or_else(|| Assets.load(path), |bytes| Ok(Some(bytes)))
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = ExtraIcons.list(path)?;
        paths.extend(Assets.list(path)?);
        Ok(paths)
    }
}

/// 启动 GPUI 应用。`main.rs` 在无参数分支调用。
///
/// 启动顺序：`component::init` → 创建 `Entity<AppModel>` → 注册快捷键 →
/// 启动 drain 循环 → 加载 themes → `set_locale` → 开窗。
///
/// `title: None` — OS 任务栏标题仍由 `RootView` 内的 `TitleBar` 渲染。
/// `appears_transparent: true` — 让 OS 不画原生 chrome（触发 `hide_title_bar = true`，
/// Windows 平台据此响应 `WM_NCHITTEST`，3 个按钮才有点击处理）。
///
/// 注意：不要同时设 `window_decorations: Some(WindowDecorations::Client)` —— 与
/// `appears_transparent: true` 组合会破坏 Windows 平台的事件处理。
///
/// # Panics
///
/// `cx.open_window` 失败时（仅在 `WindowOptions` 非法或 GPU 已满载时）弹错误对话框后
/// 退出应用, 不会 panic; 显式处理是为了避免用户看到空白窗口以为还在加载。
///
/// # Errors
///
/// GPUI 应用初始化 / 窗口创建失败时返回错误（启动期致命错误已在内部弹框并退出）。
pub fn run() -> Result<()> {
    // This single-window application has no background/tray mode. On macOS,
    // GPUI's default leaves the process running after the last window closes.
    let app = gpui_kit::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .with_assets(AppAssets);
    app.run(move |cx: &mut App| {
        // rust-i18n 扩展注册 —— **必须在 `component::init` 之前**, 且只调一次。
        // 方向: 组件查 key 时先查我们的 `app.yml`, 查不到再回落组件内置 `ui.yml`（反向不成立）。
        // `extend!` 收 ident, 所以必须先 `use ... as gpui_component`。
        {
            use gpui_kit::component as gpui_component;
            rust_i18n::extend!(gpui_component);
        }

        // 必须在第一个窗口前调用。
        gpui_kit::component::init(cx);

        // Keep quit handling at application scope: no focused view is required.
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);

        // 1. 创建 AppModel。启动期致命错误 → 弹原生对话框后退出 GPUI 循环, 不开窗口。
        let (model, wakeup_rx) = match AppModel::new_with_wakeup() {
            Ok((m, rx)) => (cx.new(|_cx| m), rx),
            Err(e) => {
                tracing::error!("AppModel 初始化失败: {e:#}");
                rfd::MessageDialog::new()
                    .set_title(rust_i18n::t!("App.startup_failed.title").to_string())
                    .set_description(
                        rust_i18n::t!(
                            "App.startup_failed.init_description",
                            err = format!("{e:#}")
                        )
                        .to_string(),
                    )
                    .set_level(rfd::MessageLevel::Error)
                    .show();
                cx.quit();
                return;
            }
        };

        register_key_bindings(cx);
        // 阅读器快捷键跟着阅读器的 key context 走，和主界面绑定分开注册。
        crate::desktop::reader::actions::register_key_bindings(cx);

        drain_loop::spawn_drain_loop(&model, wakeup_rx, cx);

        // 4. 加载 themes/*.json 到 ThemeRegistry（on_load 里 apply + refresh）。
        let (app_paths, theme_pref, font_size) = {
            let s = model.read(cx);
            (
                s.paths.clone(),
                s.config.global.theme_pref.clone(),
                s.config.global.font_size,
            )
        };
        themes::init(cx, &app_paths, &theme_pref, font_size);

        // 5. 把 `AppConfig.language` 同步给 gpui_kit::component, 必须在开窗**前**调,
        //    否则首帧用错 fallback locale。
        gpui_kit::component::set_locale(i18n::locale_for(model.read(cx).config.global.language));

        #[cfg(target_os = "macos")]
        cx.set_menus([Menu::new("So Novel").items([MenuItem::action(
            rust_i18n::t!("AppMenu.quit").to_string(),
            Quit,
        )])]);

        let window_size = size(px(1200.0), px(800.0));
        let min_size = size(px(900.0), px(600.0));
        #[allow(unused_mut)] // mut 仅 Linux cfg 块使用
        let mut opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                window_size,
                cx,
            ))),
            window_min_size: Some(min_size),
            window_background: WindowBackgroundAppearance::Opaque,
            titlebar: Some(TitleBar::title_bar_options()),
            ..Default::default()
        };
        // Linux WM 不会因 appears_transparent 自动隐藏原生标题栏，需要 Client
        // decorations 抑制；Windows 上此组合会破坏事件。同时切 Transparent 背景，
        // 让 GPU shader 渲染的 CSD 圆角 alpha 能穿透。
        #[cfg(target_os = "linux")]
        {
            opts.window_decorations = Some(WindowDecorations::Client);
        }

        // 7. 开窗：应用内容 view 直接返回 `RootView`, **不要**自己再包一层 `Root`
        //    （会嵌套 Root / 覆盖层挂错层）。
        // 0.13 起 `open_window` 返回 `Task<Result<..>>`（窗口在后续事件循环轮次打开）。
        // 任务必须被驱动：这里 spawn 后 await，失败时仍保留原生错误框 + 退出。
        let open = gpui_kit::open_window(opts, cx, move |window, cx| {
            cx.new(|cx| RootView::new(model.clone(), window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(e) = open.await {
                tracing::error!("open_window 失败: {e:#}");
                cx.update(|cx| {
                    rfd::MessageDialog::new()
                        .set_title(rust_i18n::t!("App.startup_failed.title").to_string())
                        .set_description(
                            rust_i18n::t!(
                                "App.startup_failed.window_description",
                                err = format!("{e:#}")
                            )
                            .to_string(),
                        )
                        .set_level(rfd::MessageLevel::Error)
                        .show();
                    cx.quit();
                });
            }
        })
        .detach();
    });

    Ok(())
}
