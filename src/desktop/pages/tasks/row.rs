//! 单条任务行渲染（卡片式：序号 / 标题行 / 进度条 / 失败折叠 / 动作按钮）。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window, div,
};
use rust_i18n::t;

use super::TasksPage;
use super::summary::TaskSummary;
use crate::desktop::components::{StatusBadge, StatusKind, truncate};
use crate::utils::system::{open_path, reveal_in_folder};

pub(super) fn render(task: &TaskSummary, page: &Entity<TasksPage>, cx: &App) -> impl IntoElement {
    let running = task.is_running();
    let succeeded = matches!(task.finished, Some(Ok(_)));
    let failed = task.is_failed();
    let cancelled = task.is_cancelled();

    let title = truncate(task.book_name(), 50);

    let total = task.total_chapters;
    let completed = task.completed;
    let failed_count = task.failed;
    // 全局序号（1-based，跨分页连续）+ 开始时间。
    let seq = task.index + 1;
    let started_display = crate::utils::formatting::format_local_unix_secs(
        task.started_at_unix,
        "Tasks.card.meta.time_unknown",
        "Tasks.card.meta.time_unknown",
        "Tasks.card.meta.time_unknown",
    );

    let progress_pct = if total > 0 {
        let total_u32 = u32::try_from(total).unwrap_or(0);
        (f64::from(completed) / f64::from(total_u32)).clamp(0.0, 1.0) * 100.0_f64
    } else {
        0.0_f64
    };
    let progress_pct = progress_pct as f32;

    let status = if running {
        StatusKind::Info
    } else if succeeded {
        StatusKind::Success
    } else if failed {
        StatusKind::Error
    } else if cancelled {
        StatusKind::Neutral
    } else {
        StatusKind::Info
    };
    let status_key = if running {
        "Tasks.card.status.running"
    } else if succeeded {
        "Tasks.card.status.completed"
    } else if failed {
        "Tasks.card.status.failed"
    } else if cancelled {
        "Tasks.card.status.cancelled"
    } else {
        "Tasks.card.status.unknown"
    };
    let status_label: SharedString = t!(status_key).into();

    // 作者：优先详情拉的 book_meta.author，否则 origin.author；空走 fallback。
    let author_display: SharedString = {
        let from_book = task.book_meta.as_ref().map(|b| b.author.as_str());
        let raw = from_book.filter(|s| !s.trim().is_empty()).or_else(|| {
            task.origin
                .author
                .as_deref()
                .filter(|s| !s.trim().is_empty())
        });
        raw.map_or_else(
            || t!("Tasks.fallback_unknown_author").into(),
            |s| SharedString::from(truncate(s, 30)),
        )
    };
    // 书源名：直接用结果自带的 source_name（数据，不译），空走 fallback。
    let source_name_display: SharedString = if task.origin.source_name.trim().is_empty() {
        t!("Tasks.fallback_unknown_book").into()
    } else {
        SharedString::from(truncate(&task.origin.source_name, 20))
    };

    // 书名行：书名 · 作者 · 书源名（作者 / 书源名 muted、xs）。
    let title_line = h_flex()
        .gap_2()
        .items_baseline()
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{author_display} · {source_name_display}")),
        );

    // 进度条上的章节信息：N/M 章 · 失败 n（走 t! 占位符，避免切语言乱序）。
    let chapters_text = if failed_count > 0 {
        format!(
            "{} · {}",
            t!(
                "Tasks.card.meta.chapters",
                completed = &completed.to_string(),
                total = &total.to_string()
            ),
            t!("Tasks.card.meta.failed", n = &failed_count.to_string()),
        )
    } else {
        t!(
            "Tasks.card.meta.chapters",
            completed = &completed.to_string(),
            total = &total.to_string()
        )
        .to_string()
    };

    // 输出路径（成功才有）
    let output_path = match &task.finished {
        Some(Ok(p)) => Some(p.clone()),
        _ => None,
    };

    // 删除按钮要 clone 的：task id + 书名 + page。
    let task_id = task.id;
    let book_name_for_delete = task.book_name().to_string();
    let page_for_delete = page.clone();

    h_flex()
        .px_2()
        .py_2()
        .gap_2()
        .rounded(cx.theme().radius)
        .items_start()
        // ---- 序号列（跨分页连续：1-based，48px 装 "#100"）----
        .child(
            div()
                .w_12()
                .flex_shrink_0()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("#{seq}")),
        )
        // 右侧主体：标题行 / 进度条 / 失败折叠 / 动作按钮
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(title_line)
                        .child(
                            StatusBadge::new(status, status_label)
                                .animated(("task-status", task.id)),
                        ),
                )
                // 进度条 + 章节信息：进度条始终显示（失败 / 取消保留当前进度），
                // 章节信息在左、开始时间在右，进度条在下方整行。
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .items_baseline()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(chapters_text),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!(
                                            "{} {}",
                                            t!("Tasks.card.meta.started"),
                                            started_display
                                        )),
                                ),
                        )
                        .child(
                            Progress::new("task-progress")
                                .value(progress_pct)
                                .w_full()
                                .bg(cx.theme().success),
                        )
                        // 失败章节不用行内 Accordion 折叠 —— `List` 要求行等高 + overflow_hidden，
                        // 展开会被裁掉；改走「失败明细」按钮弹 Dialog（见 `TasksPage::show_failures`）。
                        .child(
                            h_flex()
                                .pt_1()
                                .gap_2()
                                .justify_end()
                                .when(running, |this| {
                                    let page_for_cancel = page.clone();
                                    let task_id = task.id;
                                    let cancelling = task.cancelling;
                                    let label = if cancelling {
                                        t!("Tasks.card.action.cancelling")
                                    } else {
                                        t!("Tasks.card.action.cancel")
                                    };
                                    this.child(
                                        Button::new(("task-cancel", task_id))
                                            .small()
                                            .outline()
                                            .icon(Icon::new(IconName::Close))
                                            .label(label)
                                            .disabled(cancelling)
                                            .on_click(move |_, _window, cx| {
                                                page_for_cancel.update(cx, |p, cx| {
                                                    p.cancel(task_id, cx);
                                                });
                                            }),
                                    )
                                })
                                // 重试（仅失败 / 取消）
                                .when(failed || cancelled, |this| {
                                    let page_for_retry = page.clone();
                                    let task_id = task.id;
                                    this.child(
                                        Button::new(("task-retry", task_id))
                                            .small()
                                            .outline()
                                            .icon(Icon::new(IconName::Loader))
                                            .label(t!("Tasks.card.action.retry"))
                                            .on_click(move |_, _window, cx| {
                                                page_for_retry.update(cx, |p, cx| {
                                                    p.retry(task_id, cx);
                                                });
                                            }),
                                    )
                                })
                                // 失败明细（有失败章节时）→ 弹只读 Dialog。
                                .when(!task.failures.is_empty(), |this| {
                                    let page_for_fails = page.clone();
                                    let task_id = task.id;
                                    let failures = task.failures.clone();
                                    let book_name = task.book_name().to_string();
                                    let fail_count = failures.len();
                                    this.child(
                                        Button::new(("task-fails", task_id))
                                            .small()
                                            .outline()
                                            .icon(Icon::new(IconName::TriangleAlert))
                                            .label(t!(
                                                "Tasks.card.action.failures",
                                                n = &fail_count.to_string()
                                            ))
                                            .on_click(move |_, window: &mut Window, cx| {
                                                // 每次点击重新 clone 给 update 闭包。
                                                let failures = failures.clone();
                                                let book_name = book_name.clone();
                                                page_for_fails.update(cx, |_p, cx| {
                                                    TasksPage::show_failures(
                                                        failures, book_name, window, cx,
                                                    );
                                                });
                                            }),
                                    )
                                })
                                .when_some(output_path, |this, path| {
                                    let path_open = path.clone();
                                    let path_reveal = path;
                                    let task_id = task.id;
                                    this.child(
                                        Button::new(("task-open", task_id))
                                            .small()
                                            .outline()
                                            .icon(Icon::new(IconName::ExternalLink))
                                            .label(t!("Tasks.card.action.open"))
                                            .on_click(move |_, _window, _cx| {
                                                if let Err(e) = open_path(&path_open) {
                                                    tracing::warn!("open_path failed: {e:#}");
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new(("task-reveal", task_id))
                                            .small()
                                            .outline()
                                            .icon(Icon::new(IconName::Folder))
                                            .label(t!("Tasks.card.action.reveal"))
                                            .on_click(move |_, _window, _cx| {
                                                if let Err(e) = reveal_in_folder(&path_reveal) {
                                                    tracing::warn!(
                                                        "reveal_in_folder failed: {e:#}"
                                                    );
                                                }
                                            }),
                                    )
                                })
                                // 删除（仅已结束）→ 弹 confirm Dialog 二次确认。
                                .when(!running, |this| {
                                    this.child(
                                        Button::new(("task-delete", task_id))
                                            .small()
                                            .danger()
                                            .icon(Icon::new(IconName::Delete))
                                            .label(t!("Tasks.card.action.delete"))
                                            .on_click(move |_, window: &mut Window, cx| {
                                                // `prompt_delete` 要 `&mut Window`，而 page.update 闭包里
                                                // 只有 `Context<TasksPage>`，故 window 从 on_click 传入。
                                                page_for_delete.update(cx, |p, cx| {
                                                    p.prompt_delete(
                                                        task_id,
                                                        book_name_for_delete.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                }),
                        ),
                ),
        )
}
