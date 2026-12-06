//! Encrypted CDN media upload & download for WeChat iLink.
//!
//! Protocol invariants (from `dsh-wechat/packages/core/src/media.ts`):
//! - `getuploadurl` uses `aeskey` = 32-char lowercase hex, `no_need_thumb: true`.
//! - Upload ciphertext (`application/octet-stream`) to `upload_full_url` or
//!   `{CDN_BASE_URL}/upload?encrypted_query_param=...&filekey=...` with 3 retries on 5xx.
//! - Capture `x-encrypted-param` response header as the download handle (`CDNMedia.encrypt_query_param`).
//! - Set `CDNMedia.aes_key = base64(utf8(hex(key)))` and `encrypt_type = 1`.
//! - Keep outbound item structs minimal:
//!   - Image (type 2): `{ media, mid_size: ciphertext_len }`
//!   - Video (type 5): `{ media, video_size: ciphertext_len }`
//!   - File  (type 4): `{ media, file_name, len: raw_size.to_string() }`

use crate::channel::AttachmentKind;
use crate::channels::wechat::constants::{CDN_BASE_URL, MAX_MEDIA_BYTES, UPLOAD_URL_TIMEOUT};
use crate::channels::wechat::crypto::{
    aes_key_to_hex, decrypt_aes_ecb, encode_outbound_media_aes_key, encrypt_aes_ecb,
    generate_aes_key, padded_size, parse_inbound_aes_key,
};
use crate::channels::wechat::http::{check_api_status, ILinkHttpClient};
use crate::channels::wechat::types::{
    CdnMedia, FileItem, GetUploadUrlResponse, ImageItem, MessageItem, VideoItem, WeChatAccount,
};
use crate::{ImError, ImResult};
use md5::{Digest, Md5};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Media type integer expected by `ilink/bot/getuploadurl`.
fn ilink_media_type(kind: AttachmentKind) -> i32 {
    match kind {
        AttachmentKind::Image => 1,
        AttachmentKind::Video => 2,
        AttachmentKind::File | AttachmentKind::Audio => 3,
    }
}

/// Upload a local file to WeChat CDN and build the corresponding outbound [`MessageItem`].
pub async fn upload_and_build_item(
    http: &ILinkHttpClient,
    account: &WeChatAccount,
    to_user_id: &str,
    path: &Path,
    kind: AttachmentKind,
) -> ImResult<MessageItem> {
    let raw = tokio::fs::read(path).await?;
    let raw_size = raw.len() as u64;
    if raw_size > MAX_MEDIA_BYTES {
        return Err(ImError::Protocol(format!(
            "file exceeds WeChat 100MB limit: {} bytes",
            raw_size
        )));
    }

    let raw_md5 = hex::encode(Md5::digest(&raw));
    let key = generate_aes_key();
    let aes_hex = aes_key_to_hex(&key);
    let ciphertext = encrypt_aes_ecb(&raw, &key);
    let ciphertext_len = ciphertext.len() as u64;
    let filekey = uuid::Uuid::new_v4().simple().to_string();

    let req_body = json!({
        "filekey": filekey,
        "media_type": ilink_media_type(kind),
        "to_user_id": to_user_id,
        "rawsize": raw_size,
        "rawfilemd5": raw_md5,
        "filesize": padded_size(raw.len()),
        "no_need_thumb": true,
        "aeskey": aes_hex,
        "base_info": ILinkHttpClient::base_info(),
    });

    let grant: GetUploadUrlResponse = http
        .post_json(
            &account.base_url,
            "ilink/bot/getuploadurl",
            Some(&account.bot_token),
            &req_body,
            UPLOAD_URL_TIMEOUT,
        )
        .await?;
    check_api_status(
        "getuploadurl",
        grant.ret,
        grant.errcode,
        grant.errmsg.as_deref(),
    )?;

    let upload_url = if let Some(full) = grant.upload_full_url.filter(|s| !s.is_empty()) {
        full
    } else if let Some(param) = grant.upload_param.filter(|s| !s.is_empty()) {
        format!(
            "{CDN_BASE_URL}/upload?encrypted_query_param={}&filekey={}",
            url_encode_param(&param),
            filekey
        )
    } else {
        return Err(ImError::Protocol(
            "getuploadurl returned neither upload_full_url nor upload_param".into(),
        ));
    };

    // Upload encrypted bytes with up to 3 attempts on 5xx; abort immediately on 4xx.
    let mut encrypted_param = None;
    let mut last_err = None;
    for attempt in 1..=3 {
        let res = http
            .raw()
            .post(&upload_url)
            .header("Content-Type", "application/octet-stream")
            .body(ciphertext.clone())
            .send()
            .await;

        match res {
            Ok(resp) if resp.status().is_success() => {
                encrypted_param = resp
                    .headers()
                    .get("x-encrypted-param")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string());
                break;
            }
            Ok(resp) if resp.status().is_client_error() => {
                return Err(ImError::Protocol(format!(
                    "CDN upload rejected with HTTP {}",
                    resp.status().as_u16()
                )));
            }
            Ok(resp) => {
                last_err = Some(format!("CDN upload HTTP {}", resp.status().as_u16()));
            }
            Err(e) => {
                last_err = Some(format!("CDN upload network error: {e}"));
            }
        }
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
        }
    }

    let download_param = encrypted_param.ok_or_else(|| {
        ImError::Protocol(
            last_err
                .unwrap_or_else(|| "CDN upload succeeded without x-encrypted-param header".into()),
        )
    })?;

    let media = CdnMedia {
        encrypt_query_param: Some(download_param),
        aes_key: Some(encode_outbound_media_aes_key(&key)),
        encrypt_type: Some(1),
        full_url: None,
    };

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();

    Ok(match kind {
        AttachmentKind::Image => MessageItem {
            item_type: 2,
            image_item: Some(ImageItem {
                media: Some(media),
                mid_size: Some(ciphertext_len),
                aeskey: None,
            }),
            ..Default::default()
        },
        AttachmentKind::Video => MessageItem {
            item_type: 5,
            video_item: Some(VideoItem {
                media: Some(media),
                video_size: Some(ciphertext_len),
            }),
            ..Default::default()
        },
        AttachmentKind::File | AttachmentKind::Audio => MessageItem {
            item_type: 4,
            file_item: Some(FileItem {
                media: Some(media),
                file_name: Some(filename),
                len: Some(raw_size.to_string()),
            }),
            ..Default::default()
        },
    })
}

/// Download and decrypt an inbound CDN media item to `dest_dir`.
pub async fn download_inbound_media(
    http: &ILinkHttpClient,
    media: &CdnMedia,
    override_hex_key: Option<&str>,
    dest_dir: &Path,
    suggested_name: &str,
) -> ImResult<PathBuf> {
    let url = if let Some(full) = media.full_url.as_deref().filter(|s| !s.is_empty()) {
        full.to_string()
    } else if let Some(param) = media
        .encrypt_query_param
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        format!(
            "{CDN_BASE_URL}/download?encrypted_query_param={}",
            url_encode_param(param)
        )
    } else {
        return Err(ImError::Protocol(
            "inbound media missing both full_url and encrypt_query_param".into(),
        ));
    };

    let mut ciphertext = None;
    let mut last_err = None;
    for attempt in 1..=4 {
        let res = http.raw().get(&url).send().await;
        match res {
            Ok(resp) if resp.status().is_success() => {
                ciphertext = Some(
                    resp.bytes()
                        .await
                        .map_err(|e| ImError::Transport(format!("CDN download body failed: {e}")))?
                        .to_vec(),
                );
                break;
            }
            Ok(resp) if resp.status().as_u16() == 404 || resp.status().is_server_error() => {
                last_err = Some(format!("CDN download HTTP {}", resp.status().as_u16()));
            }
            Ok(resp) => {
                return Err(ImError::Protocol(format!(
                    "CDN download failed with HTTP {}",
                    resp.status().as_u16()
                )));
            }
            Err(e) => {
                last_err = Some(format!("CDN download error: {e}"));
            }
        }
        if attempt < 4 {
            tokio::time::sleep(Duration::from_millis(600 * attempt)).await;
        }
    }

    let bytes = ciphertext.ok_or_else(|| {
        ImError::Transport(last_err.unwrap_or_else(|| "CDN download exhausted retries".into()))
    })?;

    let plaintext = if let Some(key_raw) = override_hex_key
        .filter(|s| !s.is_empty())
        .or_else(|| media.aes_key.as_deref().filter(|s| !s.is_empty()))
    {
        let key = parse_inbound_aes_key(key_raw)?;
        decrypt_aes_ecb(&bytes, &key)?
    } else {
        bytes
    };

    tokio::fs::create_dir_all(dest_dir).await?;
    let safe_name = sanitize_filename(suggested_name);
    let out_path = dest_dir.join(format!("{}-{safe_name}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&out_path, &plaintext).await?;
    Ok(out_path)
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "attachment.bin".to_string()
    } else {
        cleaned
    }
}

fn url_encode_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_image_item_has_only_minimal_fields() {
        let item = MessageItem {
            item_type: 2,
            image_item: Some(ImageItem {
                media: Some(CdnMedia {
                    encrypt_query_param: Some("enc".into()),
                    aes_key: Some("b64".into()),
                    encrypt_type: Some(1),
                    full_url: None,
                }),
                mid_size: Some(32),
                aeskey: None,
            }),
            ..Default::default()
        };
        let v = serde_json::to_value(&item).unwrap();
        assert_eq!(v["type"], 2);
        assert!(v["image_item"].get("aeskey").is_none());
        assert_eq!(v["image_item"]["mid_size"], 32);
        assert_eq!(v["image_item"]["media"]["encrypt_type"], 1);
    }
}
