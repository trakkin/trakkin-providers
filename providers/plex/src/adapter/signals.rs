use std::time::Duration;

use serde_json::Value;
use trakkin_provider_sdk::library::*;

use super::{PlexAdapter, errors::source_failure};
use crate::mapping;

impl PlexAdapter {
    pub(super) async fn signals(&self, source: Key) -> Result<SignalStream> {
        let connection = self.connection().await?;
        Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        if connection.user_id.is_none() {
            return Err(Failure::unsupported());
        }
        let adapter = self.clone();
        Ok(Box::pin(futures_util::stream::unfold(
            (adapter, source, None),
            |(adapter, source, last)| async move {
                let mut last = last;
                loop {
                    if last.is_some() {
                        tokio::time::sleep(Duration::from_secs(45)).await;
                    }
                    let since = trakkin_provider_sdk::Timestamp {
                        seconds: trakkin_provider_sdk::common::now_milliseconds()
                            .div_euclid(1000)
                            .saturating_sub(120),
                        nanos: 0,
                    };
                    match adapter
                        .history(source.clone(), None, 100, Some(since))
                        .await
                    {
                        Ok(page) => {
                            let newest = page
                                .events
                                .last()
                                .and_then(|event| event.id.as_ref())
                                .cloned()
                                .unwrap_or_default();
                            if last.as_ref() == Some(&newest) {
                                continue;
                            }
                            let signal = Signal {
                                source: Some(source.clone()),
                                items: page
                                    .events
                                    .iter()
                                    .filter_map(|event| event.item.clone())
                                    .collect::<std::collections::BTreeSet<_>>()
                                    .into_iter()
                                    .collect(),
                                events: page.events,
                                rescan: last.is_none() || page.cursor.is_some(),
                                cursor: None,
                            };
                            last = Some(newest);
                            return Some((Ok(signal), (adapter, source, last)));
                        }
                        Err(error) => return Some((Err(error), (adapter, source, last))),
                    }
                }
            },
        )))
    }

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
