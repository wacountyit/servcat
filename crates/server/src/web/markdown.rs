//! The small Markdown subset admins can use in checklist and field help
//! text: paragraphs (single newlines kept as line breaks), `-`/`*` bullet
//! and `1.` numbered lists, `**bold**`, `` `code` ``, and `[links](url)` to
//! http(s), mailto, or same-site paths. Everything is HTML-escaped first,
//! so no admin-typed markup ever reaches the page; this is deliberately not
//! a general Markdown implementation (or a dependency) for that reason.

pub fn to_html(source: &str) -> String {
    let mut out = String::new();
    let normalized = source.replace("\r\n", "\n");
    for block in normalized
        .split("\n\n")
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        let lines: Vec<&str> = block.lines().map(str::trim).collect();
        if lines.iter().all(|l| bullet_item(l).is_some()) {
            list(&mut out, "ul", lines.iter().filter_map(|l| bullet_item(l)));
        } else if lines.iter().all(|l| numbered_item(l).is_some()) {
            list(
                &mut out,
                "ol",
                lines.iter().filter_map(|l| numbered_item(l)),
            );
        } else {
            out.push_str("<p>");
            out.push_str(
                &lines
                    .iter()
                    .map(|l| inline(l))
                    .collect::<Vec<_>>()
                    .join("<br>"),
            );
            out.push_str("</p>");
        }
    }
    out
}

fn list<'a>(out: &mut String, tag: &str, items: impl Iterator<Item = &'a str>) {
    out.push_str(&format!("<{tag}>"));
    for item in items {
        out.push_str(&format!("<li>{}</li>", inline(item)));
    }
    out.push_str(&format!("</{tag}>"));
}

fn bullet_item(line: &str) -> Option<&str> {
    line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
}

fn numbered_item(line: &str) -> Option<&str> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    line[digits..].strip_prefix(". ")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn safe_url(url: &str) -> bool {
    url.starts_with("https://")
        || url.starts_with("http://")
        || url.starts_with("mailto:")
        || (url.starts_with('/') && !url.starts_with("//"))
}

/// Applies inline formatting to one already-trimmed line. Markers are
/// matched on the raw text and every piece is escaped on its own, so a
/// marker can never produce an unescaped `<` or attribute break-out.
fn inline(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**")
        {
            out.push_str(&format!("<strong>{}</strong>", inline(&after[..end])));
            rest = &after[end + 2..];
            continue;
        }
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
        {
            out.push_str(&format!("<code>{}</code>", escape(&after[..end])));
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix('[')
            && let Some(text_end) = after.find("](")
            && let Some(url_len) = after[text_end + 2..].find(')')
        {
            let text = &after[..text_end];
            let url = &after[text_end + 2..text_end + 2 + url_len];
            if safe_url(url) {
                let external = !url.starts_with('/');
                out.push_str(&format!(
                    "<a href=\"{}\"{}>{}</a>",
                    escape(url),
                    if external {
                        " target=\"_blank\" rel=\"noopener noreferrer\""
                    } else {
                        ""
                    },
                    inline(text)
                ));
                rest = &after[text_end + 3 + url_len..];
                continue;
            }
        }
        let next = rest
            .char_indices()
            .skip(1)
            .find(|(_, c)| matches!(c, '*' | '`' | '['))
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        out.push_str(&escape(&rest[..next]));
        rest = &rest[next..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_lists_and_inline_formatting() {
        assert_eq!(
            to_html(
                "**Windows:** open `Settings`\nthen restart\n\n- one\n- two\n\n1. first\n2. second"
            ),
            "<p><strong>Windows:</strong> open <code>Settings</code><br>then restart</p>\
             <ul><li>one</li><li>two</li></ul><ol><li>first</li><li>second</li></ol>"
        );
    }

    #[test]
    fn markup_is_always_escaped() {
        assert_eq!(
            to_html("<script>alert(1)</script> **<b>x</b>**"),
            "<p>&lt;script&gt;alert(1)&lt;/script&gt; <strong>&lt;b&gt;x&lt;/b&gt;</strong></p>"
        );
    }

    #[test]
    fn only_safe_links_become_anchors() {
        assert_eq!(
            to_html("[Reset](https://example.com/reset?a=1&b=\"2\")"),
            "<p><a href=\"https://example.com/reset?a=1&amp;b=&quot;2&quot;\" target=\"_blank\" \
             rel=\"noopener noreferrer\">Reset</a></p>"
        );
        assert_eq!(
            to_html("[x](/catalog)"),
            "<p><a href=\"/catalog\">x</a></p>"
        );
        assert_eq!(
            to_html("[x](javascript:alert(1))"),
            "<p>[x](javascript:alert(1))</p>"
        );
    }

    #[test]
    fn unmatched_markers_are_left_as_text() {
        assert_eq!(to_html("2 * 3 and `x"), "<p>2 * 3 and `x</p>");
        assert_eq!(to_html("café **déjà"), "<p>café **déjà</p>");
    }
}
