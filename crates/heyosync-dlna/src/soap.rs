//! UPnP AVTransport:1 与 RenderingControl:1 SOAP 播放控制客户端

use crate::didl::{build_didl_lite, xml_escape};
use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

const AV_TRANSPORT_NS: &str = "urn:schemas-upnp-org:service:AVTransport:1";
const RENDERING_CTRL_NS: &str = "urn:schemas-upnp-org:service:RenderingControl:1";

#[derive(Debug, Error)]
pub enum DlnaError {
    #[error("网络请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("电视返回 SOAP 错误（HTTP {status}）: {body}")]
    SoapFault { status: u16, body: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlnaPositionInfo {
    pub rel_time_sec: u64,
    pub duration_sec: u64,
    pub transport_state: String,
    pub volume: Option<u8>,
}

#[derive(Clone)]
pub struct DlnaClient {
    http: reqwest::Client,
}

impl Default for DlnaClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DlnaClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .no_proxy()
            .build()
            .expect("build local dlna http client");
        Self { http }
    }

    async fn soap_call(
        &self,
        control_url: &str,
        service_ns: &str,
        action: &str,
        inner_args: &str,
    ) -> Result<String, DlnaError> {
        let envelope = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:{action} xmlns:u=\"{service_ns}\">{inner_args}</u:{action}></s:Body>\
             </s:Envelope>"
        );

        let resp = self
            .http
            .post(control_url)
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPACTION", format!("\"{service_ns}#{action}\""))
            .body(envelope)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(DlnaError::SoapFault {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(text)
    }

    /// 推送视频地址并立即开始播放
    pub async fn play_media(
        &self,
        av_url: &str,
        media_url: &str,
        title: &str,
        mime: &str,
        size_bytes: u64,
        subtitle: Option<(&str, &str)>,
    ) -> Result<(), DlnaError> {
        let didl = build_didl_lite(title, media_url, mime, size_bytes, subtitle);
        let args = format!(
            "<InstanceID>0</InstanceID>\
             <CurrentURI>{}</CurrentURI>\
             <CurrentURIMetaData>{}</CurrentURIMetaData>",
            xml_escape(media_url),
            xml_escape(&didl)
        );
        self.soap_call(av_url, AV_TRANSPORT_NS, "SetAVTransportURI", &args)
            .await?;
        self.play(av_url).await
    }

    pub async fn play(&self, av_url: &str) -> Result<(), DlnaError> {
        self.soap_call(
            av_url,
            AV_TRANSPORT_NS,
            "Play",
            "<InstanceID>0</InstanceID><Speed>1</Speed>",
        )
        .await?;
        Ok(())
    }

    pub async fn pause(&self, av_url: &str) -> Result<(), DlnaError> {
        self.soap_call(
            av_url,
            AV_TRANSPORT_NS,
            "Pause",
            "<InstanceID>0</InstanceID>",
        )
        .await?;
        Ok(())
    }

    pub async fn stop(&self, av_url: &str) -> Result<(), DlnaError> {
        self.soap_call(
            av_url,
            AV_TRANSPORT_NS,
            "Stop",
            "<InstanceID>0</InstanceID>",
        )
        .await?;
        Ok(())
    }

    pub async fn seek_seconds(&self, av_url: &str, seconds: u64) -> Result<(), DlnaError> {
        let target = format_hms(seconds);
        let args = format!(
            "<InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>{target}</Target>"
        );
        self.soap_call(av_url, AV_TRANSPORT_NS, "Seek", &args)
            .await?;
        Ok(())
    }

    pub async fn set_volume(&self, rc_url: &str, volume: u8) -> Result<(), DlnaError> {
        let v = volume.min(100);
        let args = format!(
            "<InstanceID>0</InstanceID><Channel>Master</Channel><DesiredVolume>{v}</DesiredVolume>"
        );
        self.soap_call(rc_url, RENDERING_CTRL_NS, "SetVolume", &args)
            .await?;
        Ok(())
    }

    pub async fn get_volume(&self, rc_url: &str) -> Result<u8, DlnaError> {
        let xml = self
            .soap_call(
                rc_url,
                RENDERING_CTRL_NS,
                "GetVolume",
                "<InstanceID>0</InstanceID><Channel>Master</Channel>",
            )
            .await?;
        let v = extract_xml_tag(&xml, "currentvolume")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(50);
        Ok(v)
    }

    pub async fn get_position_info(
        &self,
        av_url: &str,
        rc_url: Option<&str>,
    ) -> Result<DlnaPositionInfo, DlnaError> {
        let pos_xml = self
            .soap_call(
                av_url,
                AV_TRANSPORT_NS,
                "GetPositionInfo",
                "<InstanceID>0</InstanceID>",
            )
            .await?;
        let tr_xml = self
            .soap_call(
                av_url,
                AV_TRANSPORT_NS,
                "GetTransportInfo",
                "<InstanceID>0</InstanceID>",
            )
            .await
            .unwrap_or_default();

        let rel_time_sec = extract_xml_tag(&pos_xml, "reltime")
            .and_then(|s| parse_hms(&s))
            .unwrap_or(0);
        let duration_sec = extract_xml_tag(&pos_xml, "trackduration")
            .and_then(|s| parse_hms(&s))
            .unwrap_or(0);
        let transport_state = extract_xml_tag(&tr_xml, "currenttransportstate")
            .unwrap_or_else(|| "UNKNOWN".to_string());

        let volume = match rc_url {
            Some(u) => self.get_volume(u).await.ok(),
            None => None,
        };

        Ok(DlnaPositionInfo {
            rel_time_sec,
            duration_sec,
            transport_state,
            volume,
        })
    }
}

pub fn format_hms(total_sec: u64) -> String {
    let h = total_sec / 3600;
    let m = (total_sec % 3600) / 60;
    let s = total_sec % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

pub fn parse_hms(s: &str) -> Option<u64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h: u64 = parts[0].parse().ok()?;
    let m: u64 = parts[1].parse().ok()?;
    let sec_str = parts[2].split('.').next().unwrap_or("0");
    let sec: u64 = sec_str.parse().ok()?;
    Some(h * 3600 + m * 60 + sec)
}

fn extract_xml_tag(xml: &str, tag_lower: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut cur = String::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                cur = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
            }
            Ok(Event::Text(e)) if cur == tag_lower => {
                return e.unescape().ok().map(|s| s.into_owned());
            }
            Ok(Event::End(_)) => cur.clear(),
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hms_format_and_parse_roundtrip() {
        assert_eq!(format_hms(3252), "00:54:12");
        assert_eq!(parse_hms("02:46:18.000"), Some(9978));
    }
}
