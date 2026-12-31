//! UPnP DIDL-Lite 元数据与视频 MIME 映射

use std::path::Path;

/// 根据视频扩展名推断兼容主流电视的 MIME 类型
pub fn guess_video_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("avi") => "video/x-msvideo",
        Some("webm") => "video/webm",
        Some("flv") => "video/x-flv",
        _ => "video/mp4",
    }
}

pub fn guess_subtitle_mime(path: &Path) -> (&'static str, &'static str) {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ass" | "ssa") => ("text/x-ssa", "ass"),
        Some("vtt") => ("text/vtt", "vtt"),
        _ => ("text/srt", "srt"),
    }
}

/// XML 特殊字符转义，防止文件名中含 `&` / `<` 导致电视解析 SOAP 失败
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 生成符合 DLNA 标准且兼容国产/三星/LG 电视的 DIDL-Lite 元数据 XML
pub fn build_didl_lite(
    title: &str,
    media_url: &str,
    mime: &str,
    size_bytes: u64,
    subtitle: Option<(&str, &str)>,
) -> String {
    let esc_title = xml_escape(title);
    let esc_url = xml_escape(media_url);
    let sub_tag = match subtitle {
        Some((sub_url, sub_ext)) => format!(
            "<sec:CaptionInfoEx sec:type=\"{}\">{}</sec:CaptionInfoEx>",
            xml_escape(sub_ext),
            xml_escape(sub_url)
        ),
        None => String::new(),
    };

    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:sec=\"http://www.sec.co.kr/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{esc_title}</dc:title>\
         <upnp:class>object.item.videoItem.movie</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\" size=\"{size_bytes}\">{esc_url}</res>\
         {sub_tag}\
         </item></DIDL-Lite>"
    )
}
