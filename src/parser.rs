//! Feed parsing and sanitization adapter: RSS / Atom / RDF / JSON Feed -> internal Article model.

use crate::model::{Article, SourceConfig};
use crate::model::category;
use crate::source::{classify_keywords, is_cs2_related};
use chrono::{Local, NaiveDateTime, TimeZone};
use encoding_rs::{Encoding, GBK, UTF_8};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const MAX_TITLE_CHARS: usize = 300;
const MAX_SUMMARY_CHARS: usize = 280;

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("响应内容为空")]
    EmptyBody,
    #[error("响应不是有效的 RSS/Atom/XML 订阅源（可能是 HTML 页面或反爬验证）")]
    NotAFeed,
    #[error("订阅源解析失败: {0}")]
    FeedParse(String),
}

/// Decode response bytes honoring Content-Type charset header or XML prolog encoding declaration.
pub fn decode_body(bytes: &[u8], content_type: Option<&str>) -> String {
    let mut label: Option<String> = None;
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if let Some(idx) = lower.find("charset=") {
            let rest = &lower[idx + 8..];
            let end = rest
                .find(|c: char| c == ';' || c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            let trimmed = rest[..end].trim_matches(['"', '\'']);
            if !trimmed.is_empty() {
                label = Some(trimmed.to_string());
            }
        }
    }
    let label_owned = label.or_else(|| detect_xml_encoding(bytes));
    let label_owned = label_owned.map(|s| s.to_ascii_lowercase());
    let enc: &'static Encoding = match label_owned.as_deref() {
        Some(l) => Encoding::for_label(l.as_bytes()).unwrap_or(UTF_8),
        None => UTF_8,
    };
    // UTF-16 BOM handling
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(bytes);
        return cow.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(bytes);
        return cow.into_owned();
    }
    let _ = GBK;
    let (cow, _, _) = enc.decode(bytes);
    cow.into_owned()
}

fn detect_xml_encoding(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(512)];
    let head_str = std::str::from_utf8(head).ok()?;
    if !head_str
        .trim_start_matches('\u{FEFF}')
        .trim_start()
        .starts_with("<?xml")
    {
        return None;
    }
    let lower = head_str.to_ascii_lowercase();
    let idx = lower.find("encoding=")?;
    let rest = &lower[idx + 9..];
    let rest = rest.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &rest[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

/// Convert HTML or plain text into clean, bounded plain text without scripts, styles, or tags.
pub fn clean_html_text(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(4096));
    let mut chars = input.chars().peekable();
    let mut skip_until: Option<String> = None;
    let mut tag_buf = String::new();
    let mut in_tag = false;

    while let Some(c) = chars.next() {
        if let Some(end_tag) = &skip_until {
            if c == '<' {
                tag_buf.clear();
                tag_buf.push(c);
                while let Some(&nc) = chars.peek() {
                    tag_buf.push(nc);
                    chars.next();
                    if nc == '>' {
                        break;
                    }
                }
                let lower = tag_buf.to_ascii_lowercase();
                if lower.starts_with(&format!("</{}", end_tag)) {
                    skip_until = None;
                }
            }
            continue;
        }

        if in_tag {
            tag_buf.push(c);
            if c == '>' {
                in_tag = false;
                let tag_content = tag_buf.trim_matches(['<', '>']).trim().to_ascii_lowercase();
                let name: String = tag_content
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|ch| ch.is_alphanumeric())
                    .collect();
                if matches!(
                    name.as_str(),
                    "script" | "style" | "noscript" | "svg" | "iframe" | "object"
                ) {
                    if !tag_content.starts_with('/') {
                        skip_until = Some(name.clone());
                    }
                }
                if matches!(
                    name.as_str(),
                    "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "blockquote"
                ) {
                    out.push(' ');
                }
                tag_buf.clear();
            }
            continue;
        }

        if c == '<' {
            // Only treat as tag if next non-whitespace char is a letter, '!', or '/'
            let next_non_ws = chars.clone().find(|ch| !ch.is_whitespace());
            if matches!(next_non_ws, Some(n) if n.is_ascii_alphabetic() || n == '/' || n == '!') {
                in_tag = true;
                tag_buf.clear();
                tag_buf.push(c);
                continue;
            }
        }

        if c == '&' {
            let mut entity = String::new();
            while let Some(&nc) = chars.peek() {
                if nc == ';' || entity.len() >= 12 {
                    break;
                }
                entity.push(nc);
                chars.next();
                if nc.is_whitespace() || nc == '<' || nc == '&' {
                    break;
                }
            }
            if chars.peek() == Some(&';') {
                chars.next();
                let decoded = match decode_entity(&entity) {
                    Some(d) => d,
                    None => {
                        out.push('&');
                        out.push_str(&entity);
                        out.push(';');
                        continue;
                    }
                };
                for dc in decoded.chars() {
                    if out.chars().count() < max_chars.saturating_add(64) {
                        out.push(dc);
                    }
                }
                continue;
            } else {
                out.push('&');
                out.push_str(&entity);
                continue;
            }
        }

        out.push(c);
        if out.chars().count() >= max_chars.saturating_add(64) {
            break;
        }
    }

    // Collapse all whitespace runs to single space and trim
    let mut normalized = String::with_capacity(out.len());
    let mut last_ws = true;
    for ch in out.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                normalized.push(' ');
                last_ws = true;
            }
        } else {
            normalized.push(ch);
            last_ws = false;
        }
    }
    let trimmed = normalized.trim();
    if trimmed.chars().count() > max_chars {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => return Some("&".into()),
        "lt" => return Some("<".into()),
        "gt" => return Some(">".into()),
        "quot" => return Some("\"".into()),
        "apos" | "#39" => return Some("'".into()),
        "nbsp" => return Some(" ".into()),
        "hellip" => return Some("…".into()),
        "mdash" => return Some("—".into()),
        "ndash" => return Some("–".into()),
        _ => {}
    }
    let num_str = entity.strip_prefix('#')?;
    let code = if let Some(hex) = num_str.strip_prefix(['x', 'X']) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        num_str.parse::<u32>().ok()?
    };
    char::from_u32(code).map(|c| c.to_string())
}

/// Pick a safe http/https permalink for an entry, rejecting javascript:, data:, file: etc.
pub fn safe_http_url(candidate: &str, base_uri: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok().or_else(|| {
        url::Url::parse(base_uri)
            .ok()
            .and_then(|b| b.join(trimmed).ok())
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    Some(parsed.to_string())
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse timestamps of various real-world formats into Unix seconds (UTC).
pub fn parse_flexible_timestamp(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Numeric epoch seconds or milliseconds (e.g. 1798333995200 from Huanqiu)
    if s.chars().all(|c| c.is_ascii_digit()) {
        if s.len() >= 12 {
            let ms: i64 = s.parse().ok()?;
            return Some(ms / 1000);
        }
        if s.len() == 10 {
            return s.parse::<i64>().ok();
        }
    }

    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }

    // RFC 2822 / RFC 822 (e.g. "Sun, 27 Dec 2026 09:43:00 GMT" or "EST" / "+0800")
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_str(s, "%d %b %Y %H:%M:%S %Z") {
        return Some(dt.timestamp());
    }

    let formats_with_tz = [
        "%Y-%m-%d %H:%M:%S %z",
        "%Y-%m-%d %H:%M:%S%z",
        "%a, %d %b %Y %H:%M:%S %z",
        "%a, %d %b %Y %H:%M %z",
        "%d %b %Y %H:%M:%S %z",
        "%Y-%m-%dT%H:%M:%S%z",
    ];
    let cleaned = s.replace("  ", " ");
    for fmt in formats_with_tz {
        if let Ok(dt) = chrono::DateTime::parse_from_str(&cleaned, fmt) {
            return Some(dt.timestamp());
        }
    }

    // Naive local formats assume +08:00 (China Standard Time) as most sources with naive dates are CN
    let naive_formats = [
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d",
        "%Y/%m/%d",
    ];
    let cst = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    for fmt in naive_formats {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&cleaned, fmt) {
            return cst
                .from_local_datetime(&ndt)
                .single()
                .map(|dt| dt.timestamp());
        }
        if let Ok(nd) = chrono::NaiveDate::parse_from_str(&cleaned, fmt) {
            let ndt = nd.and_hms_opt(12, 0, 0)?;
            return cst
                .from_local_datetime(&ndt)
                .single()
                .map(|dt| dt.timestamp());
        }
    }
    // Finally try jiff's zoned/timestamp parsers for unusual ISO variants
    if let Ok(ts) = s.parse::<jiff::Timestamp>() {
        return Some(ts.as_second());
    }
    let _ = Local::now();
    None
}

/// Parse an RSS/Atom feed body into normalized internal Articles.
pub fn parse_feed(
    source: &SourceConfig,
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<Vec<Article>, ParseError> {
    if bytes.is_empty() {
        return Err(ParseError::EmptyBody);
    }
    let text = decode_body(bytes, content_type);
    let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
    let lower_head: String = trimmed
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    // Accept XML feeds and JSON feeds; reject HTML pages (e.g. Cloudflare challenge or portal homepage).
    let is_xml_like = lower_head.starts_with("<?xml")
        || lower_head.starts_with("<rss")
        || lower_head.starts_with("<feed")
        || lower_head.starts_with("<rdf")
        || (lower_head.starts_with('<')
            && !lower_head.starts_with("<!doctype html")
            && !lower_head.starts_with("<html"));
    let is_json_like = trimmed.starts_with('{');
    if !is_xml_like && !is_json_like {
        return Err(ParseError::NotAFeed);
    }
    if lower_head.contains("<html") || lower_head.contains("<!doctype html") {
        return Err(ParseError::NotAFeed);
    }

    let base_url = source.url.clone();
    let parser = feed_rs::parser::Builder::new()
        .base_uri(Some(base_url.as_str()))
        .id_generator(|links, title, _uri| {
            let l = links.first().map(|l| l.href.as_str()).unwrap_or("");
            let t = title.as_ref().map(|t| t.content.as_str()).unwrap_or("");
            sha256_hex(&format!("{l}|{t}"))
        })
        .timestamp_parser(|raw| {
            parse_flexible_timestamp(raw)
                .and_then(|secs| jiff::Timestamp::from_second(secs).ok())
                .map(|ts| ts.to_zoned_datetime(jiff::tz::TimeZone::UTC))
        })
        .build();

    let feed = parser
        .parse(trimmed.as_bytes())
        .map_err(|e| ParseError::FeedParse(e.to_string()))?;

    if feed.entries.is_empty() {
        return Err(ParseError::FeedParse("订阅源中没有条目".to_string()));
    }

    let now_ts = chrono::Utc::now().timestamp();
    let explicit_guids = extract_entry_guids(trimmed.as_bytes());
    let mut seen_in_batch: HashMap<String, ()> = HashMap::new();
    let mut articles = Vec::with_capacity(feed.entries.len());

    for entry in feed.entries {
        // 1. Prefer an explicit guid/id from source, otherwise deterministic link+title hash
        let raw_title_for_guid = entry
            .title
            .as_ref()
            .map(|t| clean_html_text(&t.content, MAX_TITLE_CHARS))
            .unwrap_or_default();
        let explicit_guid = lookup_guid_map(&explicit_guids, &entry, &raw_title_for_guid);
        let link = choose_entry_link(&entry, &source.url);
        if link.is_none() && entry.title.is_none() {
            continue;
        }
        let url = link.unwrap_or_default();
        let raw_title = entry
            .title
            .as_ref()
            .map(|t| t.content.clone())
            .unwrap_or_default();
        let title = clean_html_text(&raw_title, MAX_TITLE_CHARS);
        if title.is_empty() {
            continue;
        }

        let raw_summary = entry
            .summary
            .as_ref()
            .map(|s| s.content.clone())
            .or_else(|| entry.content.as_ref().and_then(|c| c.body.clone()))
            .unwrap_or_default();
        let summary = clean_html_text(&raw_summary, MAX_SUMMARY_CHARS);

        let ts_opt = entry
            .published
            .or(entry.updated)
            .map(|z| z.timestamp().as_second());
        let published_estimated = match ts_opt {
            None => true,
            Some(raw) => raw > now_ts + 3600 || raw < 946_684_800,
        };
        let published_at = match ts_opt {
            Some(raw) if raw <= now_ts + 3600 && raw >= 946_684_800 => raw,
            _ => now_ts,
        };

        // For mixed feeds configured with filter_cs2_only, skip non-CS2 entries entirely.
        if source.filter_cs2_only && !is_cs2_related(&title, &summary) {
            continue;
        }
        let category = if source.category == category::CS2 || (source.is_cs2 && !source.filter_cs2_only) {
            category::CS2.to_string()
        } else {
            classify_keywords(&title, &summary, &source.category)
        };
        let guid = if !explicit_guid.trim().is_empty() {
            explicit_guid.trim().to_string()
        } else if !url.is_empty() {
            url.clone()
        } else {
            format!(
                "title-hash:{}",
                sha256_hex(&format!("{title}|{published_at}"))
            )
        };

        let dedup_key = compute_dedup_key(&url, &title, &source.name, published_at);
        let dedup_batch_key = format!("{}\0{}", source.id, guid);
        if seen_in_batch.insert(dedup_batch_key, ()).is_some() {
            continue;
        }

        articles.push(Article {
            id: String::new(), // computed by storage pipeline hash
            source_id: source.id.clone(),
            source_name: source.name.clone(),
            guid,
            title,
            url,
            summary,
            category,
            published_at,
            fetched_at: now_ts,
            dedup_key,
            published_estimated,
        });
    }

    articles.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    Ok(articles)
}

/// Pre-parse raw XML to map (normalized_link, clean_title) -> explicit source GUID or Atom id.
/// Only inspects direct children of <item> or <entry> so channel-level <title>/<id> never leak in.
fn extract_entry_guids(xml: &[u8]) -> Vec<(String, String, String)> {
    use quick_xml::Reader;
    use quick_xml::events::{BytesStart, Event};

    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);

    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut depth_in_entry: Option<usize> = None;
    let mut cur_depth = 0usize;
    let mut cur_guid = String::new();
    let mut cur_link = String::new();
    let mut cur_title = String::new();
    let mut cur_id = String::new();
    let mut text_target = 0u8; // 1=guid, 2=title, 3=link, 4=id

    fn local_name(e: &BytesStart<'_>) -> String {
        e.local_name().into_inner().to_ascii_lowercase()
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                cur_depth += 1;
                let lname = local_name(e);
                if (lname == "item" || lname == "entry") && depth_in_entry.is_none() {
                    depth_in_entry = Some(cur_depth);
                    cur_guid.clear();
                    cur_link.clear();
                    cur_title.clear();
                    cur_id.clear();
                } else if depth_in_entry.is_some() {
                    let parent_depth = cur_depth.saturating_sub(1);
                    let direct_child = depth_in_entry == Some(parent_depth);
                    match lname.as_str() {
                        "guid" if direct_child => text_target = 1,
                        "title" if direct_child => text_target = 2,
                        "link" if direct_child => {
                            text_target = 3;
                            for attr in e.attributes().flatten() {
                                if attr.key.local_name().into_inner() == "href" {
                                    cur_link = attr
                                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                        .map(|v| v.into_owned())
                                        .unwrap_or_else(|_| attr.value.to_string());
                                }
                            }
                        }
                        "id" if direct_child => text_target = 4,
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if depth_in_entry.is_some() {
                    let lname = local_name(e);
                    if lname == "link" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().into_inner() == "href" {
                                cur_link = attr
                                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                    .map(|v| v.into_owned())
                                    .unwrap_or_else(|_| attr.value.to_string());
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(ref t)) => {
                if depth_in_entry.is_some() && text_target != 0 {
                    let s = quick_xml::escape::unescape(t.as_ref())
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| t.as_ref().to_string());
                    match text_target {
                        1 => cur_guid.push_str(&s),
                        2 => cur_title.push_str(&s),
                        3 if cur_link.is_empty() => cur_link.push_str(&s),
                        4 => cur_id.push_str(&s),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let lname = e.local_name().into_inner().to_ascii_lowercase();
                if matches!(lname.as_str(), "guid" | "title" | "link" | "id") {
                    text_target = 0;
                }
                if let Some(ed) = depth_in_entry {
                    if cur_depth == ed && (lname == "item" || lname == "entry") {
                        let key_link = normalize_url(&cur_link);
                        let key_title = clean_html_text(&cur_title, MAX_TITLE_CHARS);
                        let guid = {
                            let g = cur_guid.trim();
                            if !g.is_empty() {
                                g.to_string()
                            } else {
                                cur_id.trim().to_string()
                            }
                        };
                        if !guid.is_empty() {
                            out.push((key_link, key_title, guid));
                        }
                        depth_in_entry = None;
                        text_target = 0;
                    }
                }
                cur_depth = cur_depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn lookup_guid_map(
    map: &[(String, String, String)],
    entry: &feed_rs::model::Entry,
    clean_title: &str,
) -> String {
    let entry_urls: Vec<String> = entry.links.iter().map(|l| normalize_url(&l.href)).collect();
    for (link_key, title_key, guid) in map {
        if !link_key.is_empty()
            && entry_urls.iter().any(|u| u == link_key)
            && (title_key == clean_title || title_key.is_empty() || clean_title.is_empty())
        {
            return guid.clone();
        }
    }
    for (_, title_key, guid) in map {
        if !title_key.is_empty() && title_key == clean_title {
            return guid.clone();
        }
    }
    String::new()
}

fn choose_entry_link(entry: &feed_rs::model::Entry, base_url: &str) -> Option<String> {
    // Prefer alternate (or unqualified rel) links that are html-ish, fallback to any link
    let ordered: Vec<&feed_rs::model::Link> = entry
        .links
        .iter()
        .filter(|l| l.rel.is_none() || l.rel.as_deref() == Some("alternate"))
        .chain(
            entry
                .links
                .iter()
                .filter(|l| l.rel.is_some() && l.rel.as_deref() != Some("alternate")),
        )
        .collect();
    for l in ordered {
        if let Some(u) = safe_http_url(&l.href, base_url) {
            return Some(u);
        }
    }
    None
}

/// Normalize URL by stripping tracking parameters and fragments for deduplication.
pub fn normalize_url(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(mut u) = url::Url::parse(raw) {
        u.set_fragment(None);
        let kept: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| {
                let kl = k.to_ascii_lowercase();
                !(kl.starts_with("utm_")
                    || matches!(
                        kl.as_str(),
                        "spm" | "from" | "source" | "ref" | "ref_src" | "cmpid"
                    ))
            })
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if kept.is_empty() {
            u.set_query(None);
        } else {
            u.query_pairs_mut()
                .clear()
                .extend_pairs(kept.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        let mut s = u.to_string();
        if u.path() == "/" && u.query().is_none() {
            // keep trailing slash consistent
        } else if s.ends_with('/') && !raw.trim_end_matches('/').ends_with('/') {
            s.pop();
        }
        s
    } else {
        raw.trim().to_string()
    }
}

pub fn normalize_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect::<String>()
}

/// Compute dedup key: normalized link if present, otherwise title + source + time bucket.
pub fn compute_dedup_key(url: &str, title: &str, source_name: &str, published_at: i64) -> String {
    let norm_url = normalize_url(url);
    if !norm_url.is_empty() {
        return format!("url:{}", sha256_hex(&norm_url));
    }
    let bucket = published_at / 3600;
    format!(
        "meta:{}",
        sha256_hex(&format!(
            "{}|{}|{}",
            normalize_title(title),
            source_name,
            bucket
        ))
    )
}

/// Compute article primary id: (source_id, guid) hash.
pub fn compute_article_id(source_id: &str, guid: &str, url: &str) -> String {
    let key = if guid.is_empty() {
        format!("{url}")
    } else {
        guid.to_string()
    };
    format!("art:{}", sha256_hex(&format!("{source_id}\u{1f}{key}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_source() -> SourceConfig {
        SourceConfig {
            id: "s1".into(),
            name: "测试源".into(),
            url: "https://example.com/feed.xml".into(),
            category: "科技".into(),
            enabled: true,
            priority: 50,
            refresh_interval_secs: 600,
            interest_weight: 1.0,
            is_cs2: false,
            filter_cs2_only: false,
            etag: None,
            last_modified: None,
            last_fetched_at: None,
            last_success_at: None,
            last_error: None,
            consecutive_failures: 0,
        }
    }

    #[test]
    fn rejects_html_challenge_pages() {
        let html = b"<!DOCTYPE html><html><head><title>Access Denied</title></head><body>captcha</body></html>";
        let err = parse_feed(&test_source(), html, Some("text/html")).unwrap_err();
        assert!(matches!(err, ParseError::NotAFeed));
    }

    #[test]
    fn strips_scripts_styles_tags_and_entities() {
        let dirty = "<div>Hello <b>world</b><script>alert('xss')</script><style>body{color:red}</style> &amp; 中国 &nbsp; &#20013;国</div>";
        let clean = clean_html_text(dirty, 200);
        assert!(!clean.contains("alert"), "script leaked: {clean}");
        assert!(!clean.contains("color:"), "style leaked: {clean}");
        assert!(clean.contains("Hello world"));
        assert!(clean.contains("& 中国 中国"));
    }

    #[test]
    fn truncates_by_unicode_chars_without_panicking() {
        let s = "中".repeat(500);
        let out = clean_html_text(&s, 100);
        assert_eq!(out.chars().count(), 100);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn rejects_javascript_urls() {
        assert!(safe_http_url("javascript:alert(1)", "https://example.com").is_none());
        assert!(safe_http_url("data:text/html,<script>", "https://example.com").is_none());
        assert!(safe_http_url("/relative/news.html", "https://example.com/feed").is_some());
    }

    #[test]
    fn parses_rss_and_dedups_on_repeated_parse() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Test</title><link>https://example.com</link>
        <item><guid>guid-1</guid><title>第一条 新闻</title><link>https://example.com/a?utm_source=rss</link><description><![CDATA[<p>摘要 <script>bad()</script>正文</p>]]></description><pubDate>Sun, 27 Dec 2026 09:00:00 GMT</pubDate></item>
        <item><title>第二条 无guid</title><link>https://example.com/b</link></item>
        <item><title><script>x</script>第二条 无guid</title><link>https://example.com/b</link></item>
        </channel></rss>"#;
        let a1 = parse_feed(&test_source(), xml.as_bytes(), Some("application/xml")).unwrap();
        let a2 = parse_feed(&test_source(), xml.as_bytes(), Some("application/xml")).unwrap();
        assert_eq!(a1.len(), 2, "expected duplicate-in-batch to be removed");
        assert_eq!(a1[0].guid, a2[0].guid, "GUIDs must be deterministic");
        assert!(!a1[0].summary.contains("script"));
        assert!(a1.iter().any(|a| a.title.contains("第一条")));
    }

    #[test]
    fn parses_gb2312_encoded_xml() {
        let prefix =
            b"<?xml version=\"1.0\" encoding=\"gb2312\"?><rss version=\"2.0\"><channel><title>";
        let (title_cow, _, _) = encoding_rs::GBK.encode("测试标题");
        let title = title_cow.into_owned();
        let enc_bytes = [
            prefix.as_slice(),
            title.as_slice(),
            b"</title></channel></rss>".as_slice(),
        ]
        .concat();
        // Directly test clean_html_text + GBK decode via decode_body
        let decoded = decode_body(&enc_bytes, Some("text/xml; charset=gb2312"));
        assert!(decoded.contains("测试标题"), "decoded was: {decoded}");
    }

    #[test]
    fn parses_gmt_rfc2822_dates() {
        let now = chrono::Utc::now().timestamp();
        let got = parse_flexible_timestamp("Sun, 27 Dec 2026 09:43:00 GMT");
        println!("parsed GMT -> {:?} (now={now})", got);
        assert_eq!(got, Some(1798364580));
    }

    #[test]
    fn parses_millisecond_epoch_and_cn_datetime() {
        assert_eq!(parse_flexible_timestamp("1798333995200"), Some(1798333995));
        assert_eq!(parse_flexible_timestamp("1798333995"), Some(1798333995));
        assert!(parse_flexible_timestamp("2026-12-27 17:12:13  +0800").is_some());
        assert!(parse_flexible_timestamp("2026-12-27 17:12:13").is_some());
    }

    #[test]
    fn normalize_url_strips_tracking_params() {
        let u1 =
            normalize_url("https://example.com/news/123?utm_source=feed&utm_medium=rss&x=1#top");
        let u2 = normalize_url("https://example.com/news/123?x=1");
        assert_eq!(u1, u2);
    }

    #[test]
    fn cs2_source_and_filter_cs2_only_are_respected() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Mixed Esports</title>
<item><title>Spirit drop zont1x again, CS2 core changes</title><link>https://example.com/cs1</link><guid>cs1</guid><pubDate>Sat, 26 Dec 2026 07:18:18 +0000</pubDate><description>CS2 roster move</description></item>
<item><title>LCK finds Dplus KIA operator in breach over unpaid wages</title><link>https://example.com/lol1</link><guid>lol1</guid><pubDate>Sat, 26 Dec 2026 07:00:00 +0000</pubDate><description>League of Legends</description></item>
</channel></rss>"#;

        // Dedicated CS2 source keeps all its items in CS2.
        let mut ded_src = test_source();
        ded_src.category = "CS2".into();
        ded_src.is_cs2 = true;
        let items = parse_feed(&ded_src, xml.as_bytes(), Some("application/rss+xml")).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.category == "CS2"));

        // Mixed esports source without filter categorizes CS2 -> CS2 and LCK -> 电竞.
        let mut mix_src = test_source();
        mix_src.category = "电竞".into();
        let items = parse_feed(&mix_src, xml.as_bytes(), Some("application/rss+xml")).unwrap();
        let cs_cat: Vec<&str> = items.iter().map(|i| i.category.as_str()).collect();
        assert!(cs_cat.contains(&"CS2") && cs_cat.contains(&"电竞"), "got {cs_cat:?}");

        // filter_cs2_only keeps only CS2 items.
        let mut filt_src = mix_src.clone();
        filt_src.filter_cs2_only = true;
        let items = parse_feed(&filt_src, xml.as_bytes(), Some("application/rss+xml")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].category, "CS2");
        assert!(items[0].title.contains("Spirit"));
    }
}