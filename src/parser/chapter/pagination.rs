//! 单章分页正文抓取: `fetch_paginated_content` 循环抓 + 拼 + 判定终止。入口 [`super::parse::parse_chapter`]。

use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use reqwest::Client;
use scraper::{ElementRef, Html};

use super::parse::{ChapterError, fetch_with_cf_fallback};
use crate::http::absolute_url;
use crate::models::{ContentType, Rule, RuleChapter};
use crate::parser::dom::select_and_invoke_js;

/// 循环抓分页正文 + 拼接 + 终止判定。
///
/// 防御性上限 50 页: 单章超过 50 页基本是反爬死循环。
pub(super) async fn fetch_paginated_content(
    client: &Client,
    rule: &Rule,
    start_url: &str,
    cf_bypass_base: Option<&str>,
) -> Result<String, ChapterError> {
    let chapter_rule = rule
        .chapter
        .as_ref()
        .ok_or(ChapterError::ChapterRuleMissing)?;

    let mut buf = String::new();
    let mut current_url = start_url.to_string();
    let mut pages = 0usize;
    let started = Instant::now();

    let mut visited = std::collections::HashSet::new();
    let mut stopped = false;
    for _ in 0..MAX_PAGES {
        if !visited.insert(current_url.clone()) {
            tracing::warn!(url = %current_url, "分页 URL 重复出现，停止抓取以避免死循环");
            stopped = true;
            break;
        }
        let html =
            fetch_with_cf_fallback(client, &current_url, chapter_rule.timeout, cf_bypass_base)
                .await?;
        // ⚠️ scraper 的 Html 内含 Rc，不是 Send，不能跨 await 持有：把"解析 + 选 + 拼"
        // 全塞进 sync 子作用域，只带 String / NextStep 出 await 边界。
        let (content, next_step) = {
            let document = Html::parse_document(&html);

            let content =
                select_and_invoke_js(&document, &chapter_rule.content, ContentType::Html)?;
            if content.is_empty() {
                return Err(ChapterError::EmptyContent(format!(
                    "{} returned empty at {current_url}",
                    chapter_rule.content
                )));
            }

            let next_sel = if chapter_rule.next_page.is_empty() {
                None
            } else {
                crate::parser::cache::cached_selector(&chapter_rule.next_page).ok()
            };
            let next_els: Vec<ElementRef<'_>> = next_sel
                .as_ref()
                .map_or_else(Vec::new, |s| document.select(s).collect());

            let candidate_next =
                resolve_next_url(&document, &next_els, chapter_rule, &current_url)?;
            let step = if is_last_page(candidate_next.as_deref(), &next_els, chapter_rule) {
                NextStep::Stop
            } else {
                match candidate_next {
                    Some(next_url) if next_url != current_url => NextStep::Goto(next_url),
                    _ => NextStep::Stop,
                }
            };
            (content, step)
        };

        buf.push_str(&content);
        pages += 1;

        match next_step {
            NextStep::Stop => {
                stopped = true;
                break;
            }
            NextStep::Goto(next_url) => current_url = next_url,
        }
    }

    if !stopped {
        tracing::warn!(
            pages = pages,
            limit = MAX_PAGES,
            "分页抓取达到上限，正文可能不完整"
        );
    }

    tracing::debug!(
        pages = pages,
        bytes = buf.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "分页正文抓取完成"
    );
    Ok(buf)
}

/// 分页正文抓取的下一步动作: 把 Html 析出 await 之外用的辅助 enum。
enum NextStep {
    Stop,
    Goto(String),
}

/// 在已解析的页面里找下一页 URL。
///
/// 优先级: `nextPageInJs` (从某段 script 内部用 JS 抽 URL, 如 96读书) →
/// `chapter.nextPage` 选元素的 `href`。
pub(super) fn resolve_next_url(
    document: &Html,
    next_els: &[ElementRef<'_>],
    chapter_rule: &RuleChapter,
    current_url: &str,
) -> Result<Option<String>, ChapterError> {
    if !chapter_rule.next_page_in_js.is_empty() {
        let v = select_and_invoke_js(document, &chapter_rule.next_page_in_js, ContentType::Html)?;
        let v = v.trim().to_string();
        if v.is_empty() {
            return Ok(None);
        }
        return Ok(absolute_url(current_url, &v));
    }
    let Some(first) = next_els.first() else {
        return Ok(None);
    };
    let href = first.value().attr("href").unwrap_or_default();
    Ok(absolute_url(current_url, href))
}

/// 终止判定。两层:
/// 1. `chapter.next_chapter_link` 正则命中 → 终止 (说明已经跳到下一章);
/// 2. 兜底: URL 不再像 `*[-_]数字.html`, 且按钮文本含 `下一章/没有了/>>/书末页`。
pub(super) fn is_last_page(
    candidate: Option<&str>,
    next_els: &[ElementRef<'_>],
    chapter_rule: &RuleChapter,
) -> bool {
    let Some(next_url) = candidate else {
        return true;
    };

    if !chapter_rule.next_chapter_link.is_empty()
        && let Ok(re) = crate::parser::cache::cached_regex(&chapter_rule.next_chapter_link)
        && re.is_match(next_url)
    {
        return true;
    }

    // 通用兜底：URL 不再像 *_数字.html 形式，且按钮文本含"下一章"等关键字
    let url_is_pagination = PAGINATION_URL_RE.is_match(next_url);
    let texts: String = next_els
        .iter()
        .map(|e| e.text().collect::<Vec<_>>().join(""))
        .collect::<Vec<_>>()
        .join(" ");
    let mentions_next_chapter = NEXT_CHAPTER_TEXT_RE.is_match(&texts);

    !url_is_pagination && mentions_next_chapter
}

/// 编译期确定的正则：用 match 走 panic 路径以避免 `clippy::expect_used`，
/// 与项目里其它 `LazyLock` 静态正则统一风格。
#[allow(
    clippy::panic,
    reason = "static regex literal must compile; failure = programmer error"
)]
fn compile_static_re(pattern: &'static str) -> Regex {
    match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => panic!("static regex `{pattern}` should compile: {e}"),
    }
}

/// 防御性上限：单章超过 50 页基本是反爬死循环。
const MAX_PAGES: usize = 50;

static PAGINATION_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_static_re(r"(?i)[-_]\d+\.(?:html?|shtml)(?:[?#].*)?$"));
static NEXT_CHAPTER_TEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_static_re(r"(下一章|没有了|>>|书末页)"));

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use scraper::Selector;

    use super::*;
    use crate::config::LangType;
    use crate::db::apply_default_rule;

    fn rule_22biqu_chapter() -> Rule {
        let mut r: Rule = serde_json::from_str(
            r##"{
                "url": "https://www.22biqu.com/",
                "name": "笔趣阁22",
                "chapter": {
                    "title": ".title",
                    "content": "#content",
                    "paragraphTagClosed": true,
                    "filterTxt": "\\(本章完\\)",
                    "filterTag": ""
                }
            }"##,
        )
        .unwrap();
        r.id = 5;
        apply_default_rule(&mut r, LangType::ZhCn);
        r
    }

    #[test]
    fn is_last_page_when_no_candidate() {
        let chapter_rule = rule_22biqu_chapter().chapter.unwrap();
        assert!(is_last_page(None, &[], &chapter_rule));
    }

    #[test]
    fn is_last_page_when_candidate_matches_next_chapter_regex() {
        let mut chapter_rule = rule_22biqu_chapter().chapter.unwrap();
        chapter_rule.next_chapter_link = r"^https://demo\.test/n/\d+\.html$".to_string();
        let candidate = Some("https://demo.test/n/2.html");
        assert!(is_last_page(candidate, &[], &chapter_rule));
    }

    #[test]
    fn not_last_page_when_url_is_pagination() {
        let chapter_rule = rule_22biqu_chapter().chapter.unwrap();
        let candidate = Some("https://demo.test/c_2.html");
        assert!(!is_last_page(candidate, &[], &chapter_rule));
    }

    #[test]
    fn pagination_url_accepts_multi_digit_and_shtml() {
        assert!(PAGINATION_URL_RE.is_match("https://demo.test/c_12.html"));
        assert!(PAGINATION_URL_RE.is_match("https://demo.test/c-2.shtml"));
        assert!(PAGINATION_URL_RE.is_match("https://demo.test/c_3.htm"));
        assert!(PAGINATION_URL_RE.is_match("https://demo.test/n_2.html?x=1"));
    }

    #[test]
    fn last_page_via_generic_text_rule() {
        let chapter_rule = rule_22biqu_chapter().chapter.unwrap();
        let html = r#"<html><body><a href="/n/3.html">下一章</a></body></html>"#;
        let doc = Html::parse_document(html);
        let sel = Selector::parse("a").unwrap();
        let els: Vec<_> = doc.select(&sel).collect();
        let candidate = Some("https://demo.test/n/3.html");
        assert!(is_last_page(candidate, &els, &chapter_rule));
    }

    // ---------- nextPageInJs 模拟 ----------
    // 96读书规则用 XPath `//*[@id="readbg"]/script[4]`，在 script 文本里用 JS
    // `r.match(/nextpage = "(.*?)"/)[1]` 抽下一页 URL；dom 模块已把该 XPath
    // 改写为 `#readbg > script:nth-of-type(4)`。
    #[test]
    fn next_page_in_js_extracts_url_from_script() {
        let html = r#"<html><body>
            <div id="readbg">
                <script>var a = 1;</script>
                <script>var b = 2;</script>
                <script>var c = 3;</script>
                <script>var nextpage = "/n/123/2.html";</script>
            </div>
        </body></html>"#;
        let document = Html::parse_document(html);

        let mut chapter_rule = rule_22biqu_chapter().chapter.unwrap();
        chapter_rule.next_page_in_js =
            r#"//*[@id="readbg"]/script[4]@js:r=r.match(/nextpage = "(.*?)"/)[1];"#.into();

        let candidate = resolve_next_url(
            &document,
            &[],
            &chapter_rule,
            "https://www.96dushu.com/n/123/1.html",
        )
        .unwrap();
        assert_eq!(
            candidate.as_deref(),
            Some("https://www.96dushu.com/n/123/2.html")
        );
    }
}
