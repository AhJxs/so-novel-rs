//! HTML 转换工具: 清属性 / 删标签。选择器 + @js 后处理在 [`super::selector`]。

use std::sync::LazyLock;

use regex::{Captures, Regex};
use scraper::{Html, Node, Selector};

/// 清除所有元素的属性。Java `JsoupUtils.clearAllAttributes`。
/// 用途: 正文 HTML 在写入模板前, 去掉所有 class/style/id 等属性,
/// 避免被书源植入的 CSS 隐藏正文。
///
/// 实现: 正则去掉开标签里的属性段, 保留 `<tag>` 与 `<tag/>`。
/// 不走 DOM API 是因为 scraper 会重新包出 `<html><body>`。
///
/// # Examples
///
/// ```ignore
/// use so_novel_rs::parser::dom::clear_all_attributes;
/// let cleaned = clear_all_attributes(r#"<div class="hide"><p>正文</p></div>"#);
/// ```
///
/// # Panics
///
/// 若 `OPEN_TAG` 静态正则字面量改坏 (group 数量不再为 2) 会在 closure 内
/// panic; 这意味着 regex 修改者在第一处替换处就能定位。
pub fn clear_all_attributes(html: &str) -> String {
    /// 编译期确定的正则：用 match + panic 避免 `clippy::expect_used`。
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

    static OPEN_TAG: LazyLock<Regex> = LazyLock::new(|| {
        // 匹配 <tag ...> 或 <tag .../>; 标签名不含 `/`, 且不在 `<!`、`</` 开头处启动。
        compile_static_re(r"<([A-Za-z][A-Za-z0-9]*)\b[^>]*?(/?)>")
    });

    OPEN_TAG
        .replace_all(html, |caps: &Captures<'_>| {
            // OPEN_TAG 固定两个 group；改 regex 时必须同步保留 group 数量，
            // 否则 get() 返回 None 会在这里立刻 panic 定位。
            #[allow(clippy::panic, reason = "regex match success guarantees group exists; panic = programmer error on regex change")]
            let name = caps
                .get(1)
                .map_or_else(|| panic!("OPEN_TAG group 1 (tag name) missing — 修改 regex 时必须保留"), |m| m.as_str());
            #[allow(clippy::panic, reason = "regex match success guarantees group exists; panic = programmer error on regex change")]
            let slash = caps.get(2).map_or_else(
                || panic!("OPEN_TAG group 2 (self-close slash) missing — 修改 regex 时必须保留"),
                |m| m.as_str(),
            );
            format!("<{name}{slash}>")
        })
        .into_owned()
}

/// 移除匹配 css 选择器的标签。Java `JsoupUtils.removeTags`。
/// 用于 chapter.filterTag 配置, 例如把广告 div 整段删掉。
///
/// 实现: 解析一次 fragment，把选中节点从 DOM 里 detach，再序列化 fragment 根的子节点。
/// 相比"序列化后对原始串 replace"，能正确处理无引号属性、实体与嵌套同名节点，
/// 也不会把整个页面重包成 `<html><body>`。
///
/// # Examples
///
/// ```ignore
/// use so_novel_rs::parser::dom::remove_tags;
/// let out = remove_tags("<p>x</p><script>bad()</script>", "script");
/// ```
pub fn remove_tags(html: &str, css_query: &str) -> String {
    if html.is_empty() || css_query.trim().is_empty() {
        return html.to_string();
    }

    // 多个选择器以 `,` 分隔 (scraper 也支持 group selector, 但拆分后更稳)。
    let selectors: Vec<Selector> = css_query
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| Selector::parse(s).ok())
        .collect();
    if selectors.is_empty() {
        return html.to_string();
    }

    let mut doc = Html::parse_fragment(html);

    let mut victims: Vec<_> = Vec::new();
    for sel in &selectors {
        victims.extend(doc.select(sel).map(|el| el.id()));
    }
    if victims.is_empty() {
        return html.to_string();
    }
    for id in victims {
        if let Some(mut node) = doc.tree.get_mut(id) {
            node.detach();
        }
    }

    let mut out = String::with_capacity(html.len());
    for child in doc.tree.root().children() {
        match child.value() {
            Node::Text(text) => push_escaped_text(&mut out, text),
            Node::Comment(comment) => {
                out.push_str("<!--");
                out.push_str(comment);
                out.push_str("-->");
            }
            Node::Element(_) => {
                if let Some(el) = scraper::ElementRef::wrap(child) {
                    out.push_str(&el.html());
                }
            }
            _ => {}
        }
    }
    out
}

/// 把文本节点按 HTML 规则转义后写入输出缓冲。
fn push_escaped_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn clear_attributes_strips_class_and_style() {
        let html = r#"<div class="hide" style="display:none"><p class="x">正文</p></div>"#;
        let cleaned = clear_all_attributes(html);
        assert!(!cleaned.contains("class="), "still has class: {cleaned}");
        assert!(!cleaned.contains("style="), "still has style: {cleaned}");
        assert!(cleaned.contains("正文"));
        assert!(cleaned.contains("<div>"));
        assert!(cleaned.contains("<p>"));
    }

    #[test]
    fn remove_tags_drops_matching_elements() {
        let html = r#"<p>正文1</p><script>bad()</script><p>正文2</p><div class="ad">广告</div>"#;
        let out = remove_tags(html, "script, .ad");
        assert!(out.contains("正文1"));
        assert!(out.contains("正文2"));
        assert!(!out.contains("bad()"), "script not removed: {out}");
        assert!(!out.contains("广告"), "ad not removed: {out}");
    }

    #[test]
    fn remove_tags_with_empty_query_is_noop() {
        let html = "<p>x</p>";
        assert_eq!(remove_tags(html, ""), html);
    }

    #[test]
    fn remove_tags_nested_same_name_removes_all() {
        let html = "<div><div>inner</div></div><p>keep</p>";
        let out = remove_tags(html, "div");
        assert!(out.contains("keep"), "p lost: {out}");
        assert!(!out.contains("inner"), "inner div not removed: {out}");
    }

    #[test]
    fn remove_tags_deeply_nested_mixed_names() {
        let html = "<div><p><div>deep</div></p></div>";
        let out = remove_tags(html, "div");
        assert!(!out.contains("deep"), "deep div not removed: {out}");
    }

    #[test]
    fn remove_tags_identical_siblings() {
        let html = "<div>ad</div><div>ad</div><p>正文</p>";
        let out = remove_tags(html, "div");
        assert!(out.contains("正文"), "content lost: {out}");
        assert!(!out.contains("ad"), "ad not removed: {out}");
    }

    #[test]
    fn remove_tags_handles_unquoted_attributes() {
        let html = r"<div class=ad>ad</div><p class=keep>正文</p>";
        let out = remove_tags(html, ".ad");
        assert!(!out.contains("ad</div>"), "ad not removed: {out}");
        assert!(out.contains("正文"), "content lost: {out}");
    }

    #[test]
    fn remove_tags_preserves_surrounding_whitespace() {
        let html = "<p>a</p> <p>b</p>";
        let out = remove_tags(html, "div");
        assert_eq!(out, html);
    }

    #[test]
    fn remove_tags_no_match_returns_original() {
        let html = "<p>only</p>";
        let out = remove_tags(html, "div.nonexistent");
        assert_eq!(out, html);
    }
}
