use serde_json::Value;
use trakkin_provider_sdk::library::*;

use super::{PlexAdapter, errors::source_failure};
use crate::mapping;

impl PlexAdapter {
    pub(super) async fn webhook(&self, request: CallbackRequest) -> Result<CallbackResponse> {
        let response = |status| CallbackResponse {
            status,
            ..Default::default()
        };
        if request.method != "POST" {
            return Ok(response(405));
        }
        let connection = self.connection().await?;
        let Some(account) = connection.webhook_account else {
            return Ok(response(403));
        };
        let payload = payload(request).await?;
        if payload.pointer("/Server/uuid").and_then(Value::as_str)
            != Some(&connection.server.machine_identifier)
            || payload.pointer("/Account/id").and_then(Value::as_u64) != Some(account)
        {
            return Ok(response(403));
        }
        let event = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            event,
            "media.scrobble" | "media.rate" | "media.stop" | "library.new"
        ) {
            return Ok(response(204));
        }
        let Some(section) = payload
            .pointer("/Metadata/librarySectionID")
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| value.as_u64().map(|id| id.to_string()))
            })
        else {
            return Ok(response(400));
        };
        let source = mapping::source_key(&section);
        Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        let Some(key) = payload
            .pointer("/Metadata/ratingKey")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty()
                    && value.len() < 128
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
        else {
            return Ok(response(400));
        };
        Ok(CallbackResponse {
            signals: vec![Signal {
                source: Some(source),
                items: vec![key.into()],
                rescan: event == "library.new",
                ..Default::default()
            }],
            ..response(204)
        })
    }
}

async fn payload(request: CallbackRequest) -> Result<Value> {
    let content = request
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("content-type"))
        .and_then(|header| std::str::from_utf8(&header.value).ok())
        .unwrap_or_default();
    let bytes = if content.split(';').next() == Some("application/json") {
        request.body
    } else {
        let boundary = multer::parse_boundary(content)
            .map_err(|_| Failure::invalid("invalid webhook content type"))?;
        let mut parts = multer::Multipart::new(
            futures_util::stream::once(async { Ok::<_, std::io::Error>(request.body) }),
            boundary,
        );
        let mut data = None;
        while let Some(field) = parts
            .next_field()
            .await
            .map_err(|_| Failure::invalid("invalid webhook body"))?
        {
            if field.name() == Some("payload") {
                if data.is_some() {
                    return Err(Failure::invalid("duplicate webhook payload"));
                }
                data = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|_| Failure::invalid("invalid webhook payload"))?
                        .to_vec(),
                );
            }
        }
        data.ok_or_else(|| Failure::invalid("no webhook payload"))?
    };
    if bytes.len() > 128 * 1024 {
        return Err(Failure::invalid("webhook payload is too large"));
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::invalid("invalid webhook payload"))
}
