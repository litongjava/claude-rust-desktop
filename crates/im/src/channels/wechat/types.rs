//! Wire types for Tencent WeChat iLink HTTP APIs.

use serde::{Deserialize, Deserializer, Serialize};

/// Deserialize a JSON value that may arrive as either an unsigned integer or a string
/// (iLink emits 64-bit `message_id` / `msg_id` / `svr_id` as bare integers).
pub fn deserialize_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StrOrInt {
        Str(String),
        U64(u64),
        I64(i64),
    }

    let opt = Option::<StrOrInt>::deserialize(deserializer)?;
    Ok(opt.map(|v| match v {
        StrOrInt::Str(s) => s,
        StrOrInt::U64(n) => n.to_string(),
        StrOrInt::I64(n) => n.to_string(),
    }))
}

/// Persisted credentials for a logged-in WeChat iLink bot account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeChatAccount {
    pub account_id: String,
    pub bot_token: String,
    pub base_url: String,
    #[serde(default)]
    pub ilink_user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseInfo {
    pub channel_version: String,
    pub bot_agent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetQrCodeResponse {
    pub qrcode: String,
    pub qrcode_img_content: String,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetQrStatusResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub bot_token: Option<String>,
    #[serde(default)]
    pub ilink_bot_id: Option<String>,
    #[serde(default)]
    pub baseurl: Option<String>,
    #[serde(default)]
    pub ilink_user_id: Option<String>,
    #[serde(default)]
    pub redirect_host: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetUpdatesResponse {
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
    #[serde(default)]
    pub msgs: Vec<WeixinMessage>,
    #[serde(default)]
    pub get_updates_buf: Option<String>,
    #[serde(default)]
    pub longpolling_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiStatusResponse {
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetConfigResponse {
    #[serde(default)]
    pub typing_ticket: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetUploadUrlResponse {
    #[serde(default)]
    pub upload_param: Option<String>,
    #[serde(default)]
    pub thumb_upload_param: Option<String>,
    #[serde(default)]
    pub upload_full_url: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub errmsg: Option<String>,
}

/// Inbound/outbound WeChat iLink message envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeixinMessage {
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub message_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub msg_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub svr_id: Option<String>,
    #[serde(default)]
    pub from_user_id: String,
    #[serde(default)]
    pub to_user_id: String,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    /// `1` = USER, `2` = BOT (echoes must be filtered out).
    #[serde(default)]
    pub message_type: i32,
    #[serde(default)]
    pub message_state: i32,
    #[serde(default)]
    pub create_time_ms: Option<i64>,
    #[serde(default)]
    pub seq: Option<i64>,
    #[serde(default)]
    pub context_token: Option<String>,
    #[serde(default)]
    pub item_list: Vec<MessageItem>,
}

/// Message item types:
/// - `1` = TEXT
/// - `2` = IMAGE
/// - `3` = VOICE
/// - `4` = FILE
/// - `5` = VIDEO
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageItem {
    #[serde(rename = "type")]
    pub item_type: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_item: Option<TextItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_item: Option<ImageItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_item: Option<VoiceItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_item: Option<FileItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_item: Option<VideoItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_msg: Option<RefMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextItem {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdnMedia {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_query_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aes_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_type: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_size: Option<u64>,
    /// Present on inbound images; MUST NOT be sent on outbound images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aeskey: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_type: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefMessage {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub svr_id: Option<String>,
    #[serde(default)]
    pub message_item: Option<Box<RefMessageItem>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefMessageItem {
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub msg_id: Option<String>,
    #[serde(default)]
    pub text_item: Option<TextItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_64bit_integer_and_string_ids() {
        let json = r#"{
            "message_id": 9007199254740993123,
            "svr_id": "1234567890123456789",
            "from_user_id": "u1",
            "to_user_id": "b1",
            "message_type": 1,
            "item_list": [{"type": 1, "text_item": {"text": "hi"}}]
        }"#;
        let msg: WeixinMessage = serde_json::from_str(json).unwrap();
        assert_eq!(msg.message_id.as_deref(), Some("9007199254740993123"));
        assert_eq!(msg.svr_id.as_deref(), Some("1234567890123456789"));
    }
}
