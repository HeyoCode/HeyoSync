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
/// - 定长文件（`size_bytes > 0`）：声明 `DLNA.ORG_OP=01;DLNA.ORG_CI=0` 与真实字节长度，启用 HTTP Range 秒拖动；
/// - 实时转码流（`size_bytes == 0`）：声明 `DLNA.ORG_OP=00;DLNA.ORG_CI=1` 且省略 `size` 属性，防止电视并发 Range 探测互杀 FFmpeg 进程。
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
    let (dlna_flags, size_attr) = if size_bytes > 0 {
        (
            "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000",
            format!(" size=\"{size_bytes}\""),
        )
    } else {
        (
            "DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000",
            String::new(),
        )
    };

    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:sec=\"http://www.sec.co.kr/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{esc_title}</dc:title>\
         <upnp:class>object.item.videoItem.movie</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:{dlna_flags}\"{size_attr}>{esc_url}</res>\
         {sub_tag}\
         </item></DIDL-Lite>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn didl_distinguishes_seekable_file_from_live_transcode_stream() {
        let seekable = build_didl_lite(
            "4K Movie",
            "http://192.168.1.10:19850/media/tok/video.mp4",
            "video/mp4",
            36_982_412,
            None,
        );
        assert!(seekable.contains("DLNA.ORG_OP=01;DLNA.ORG_CI=0"));
        assert!(seekable.contains("size=\"36982412\""));

        let live_ts = build_didl_lite(
            "Transcode Stream",
            "http://192.168.1.10:19850/transcode/tok/stream.ts",
            "video/mp2t",
            0,
            None,
        );
        assert!(live_ts.contains("DLNA.ORG_OP=00;DLNA.ORG_CI=1"));
        assert!(!live_ts.contains("size="));
    }
}
