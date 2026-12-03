use std::{collections::HashSet, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error as WsError, Message},
};
use uuid::Uuid;

use crate::error::AppError;

use super::{SttConfig, SttProvider, TranscriptEvent};

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub const ALIYUN_QWEN3_ASR_PROVIDER: &str = "aliyun-qwen3-asr";
pub const ALIYUN_QWEN3_ASR_REGION_CHINA_MAINLAND: &str = "china-mainland";
pub const ALIYUN_QWEN3_ASR_REGION_INTERNATIONAL: &str = "international";
pub const ALIYUN_QWEN3_ASR_CHINA_URL: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3-asr-flash-realtime";
pub const ALIYUN_QWEN3_ASR_INTERNATIONAL_URL: &str =
    "wss://dashscope-intl.aliyuncs.com/api-ws/v1/realtime?model=qwen3-asr-flash-realtime";
const AUDIO_CHUNK_BYTES: usize = 3200;
const AUDIO_CHUNK_DURATION: Duration = Duration::from_millis(100);
const INITIAL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
const FINISH_RESPONSE_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const EARLY_CLOSE_MESSAGE: &str =
    "Aliyun Qwen3 ASR closed before completing the transcription";

enum ServerEvent {
    Transcript(TranscriptEvent),
    SessionCreated,
    SessionUpdated,
    SessionFinished,
    Ignored,
}

pub struct AliyunQwen3AsrProvider {
    ws: Option<WsStream>,
    pending_audio: Vec<u8>,
    completed_item_ids: HashSet<String>,
    received_final: bool,
    url_override: Option<String>,
    submitted_bytes: u64,
    sample_rate: u32,
    region: String,
}

impl Default for AliyunQwen3AsrProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl AliyunQwen3AsrProvider {
    pub fn new() -> Self {
        Self {
            ws: None,
            pending_audio: Vec::with_capacity(AUDIO_CHUNK_BYTES),
            completed_item_ids: HashSet::new(),
            received_final: false,
            url_override: None,
            submitted_bytes: 0,
            sample_rate: 16_000,
            region: ALIYUN_QWEN3_ASR_REGION_CHINA_MAINLAND.into(),
        }
    }

    #[cfg(test)]
    fn with_url(url: String) -> Self {
        let mut provider = Self::new();
        provider.url_override = Some(url);
        provider
    }

    fn build_request(
        &self,
        api_key: &str,
        region: Option<&str>,
    ) -> Result<http::Request<()>, AppError> {
        let url = self
            .url_override
            .as_deref()
            .unwrap_or_else(|| qwen_realtime_url(region));
        let uri = url
            .parse::<http::Uri>()
            .map_err(|error| AppError::Config(error.to_string()))?;
        let host = uri
            .authority()
            .map(http::uri::Authority::as_str)
            .ok_or_else(|| AppError::Config("Aliyun Qwen3 ASR endpoint has no host".to_string()))?;
        http::Request::builder()
            .uri(uri.clone())
            .header("Authorization", format!("Bearer {api_key}"))
            .header("User-Agent", "OpenTypeless/1")
            .header("Host", host)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .body(())
            .map_err(|error| AppError::Config(error.to_string()))
    }

    async fn send_json(ws: &mut WsStream, value: serde_json::Value) -> Result<(), AppError> {
        ws.send(Message::Text(value.to_string()))
            .await
            .map_err(|error| AppError::Network(error.to_string()))
    }

    async fn send_session_update(&mut self, config: &SttConfig) -> Result<(), AppError> {
        let mut session = serde_json::json!({
            "input_audio_format": "pcm",
            "sample_rate": config.sample_rate,
            "turn_detection": {
                "type": "server_vad",
                "threshold": 0.0,
                "silence_duration_ms": 400
            }
        });
        if let Some(language) = qwen_language(config.language.as_deref()) {
            session["input_audio_transcription"] = serde_json::json!({ "language": language });
        }

        let ws = self
            .ws
            .as_mut()
            .ok_or_else(|| AppError::Network("Aliyun Qwen3 ASR is not connected".to_string()))?;
        Self::send_json(
            ws,
            serde_json::json!({
                "event_id": event_id(),
                "type": "session.update",
                "session": session,
            }),
        )
        .await
    }

    async fn append_audio(&mut self, audio: &[u8]) -> Result<(), AppError> {
        let ws = self
            .ws
            .as_mut()
            .ok_or_else(|| AppError::Network("Aliyun Qwen3 ASR is not connected".to_string()))?;
        Self::send_json(
            ws,
            serde_json::json!({
                "event_id": event_id(),
                "type": "input_audio_buffer.append",
                "audio": STANDARD.encode(audio),
            }),
        )
        .await?;
        self.submitted_bytes += audio.len() as u64;
        Ok(())
    }

    fn record_audio_usage(&mut self) {
        let bytes = std::mem::take(&mut self.submitted_bytes);
        let audio_ms = bytes.saturating_mul(1_000) / (2 * u64::from(self.sample_rate));
        crate::usage::record_asr(&self.region, audio_ms);
    }

    async fn flush_pending_audio(&mut self) -> Result<(), AppError> {
        if self.pending_audio.is_empty() {
            return Ok(());
        }
        let audio = std::mem::take(&mut self.pending_audio);
        self.append_audio(&audio).await
    }

    async fn wait_for_session_event(
        &mut self,
        expected: fn(&ServerEvent) -> bool,
    ) -> Result<(), AppError> {
        let ws = self
            .ws
            .as_mut()
            .ok_or_else(|| AppError::Network("Aliyun Qwen3 ASR is not connected".to_string()))?;
        loop {
            let next = tokio::time::timeout(INITIAL_RESPONSE_TIMEOUT, ws.next())
                .await
                .map_err(|_| {
                    AppError::Network("Aliyun Qwen3 ASR session setup timed out".to_string())
                })?;
            match next {
                Some(Ok(Message::Text(text))) => {
                    let event = parse_server_message(&text)?;
                    if let ServerEvent::Transcript(TranscriptEvent::Error { message }) = &event {
                        return Err(AppError::Config(message.clone()));
                    }
                    if expected(&event) {
                        return Ok(());
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(AppError::Network(
                        "Aliyun Qwen3 ASR WebSocket closed during session setup".to_string(),
                    ));
                }
                Some(Err(error)) => return Err(AppError::Network(error.to_string())),
                _ => {}
            }
        }
    }
}

pub fn qwen_realtime_url(region: Option<&str>) -> &'static str {
    match region {
        Some(ALIYUN_QWEN3_ASR_REGION_INTERNATIONAL) => ALIYUN_QWEN3_ASR_INTERNATIONAL_URL,
        _ => ALIYUN_QWEN3_ASR_CHINA_URL,
    }
}

fn event_id() -> String {
    format!("event_{}", Uuid::new_v4())
}

fn qwen_language(language: Option<&str>) -> Option<&str> {
    let language = language?.trim();
    match language {
        "zh" | "yue" | "en" | "ja" | "de" | "ko" | "ru" | "fr" | "pt" | "ar" | "it" | "es"
        | "hi" | "id" | "th" | "tr" | "uk" | "vi" | "cs" | "da" | "fil" | "fi" | "is" | "ms"
        | "no" | "pl" | "sv" => Some(language),
        _ => None,
    }
}

fn parse_server_message(text: &str) -> Result<ServerEvent, AppError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| AppError::Config(error.to_string()))?;
    match value["type"].as_str().unwrap_or_default() {
        "session.created" => Ok(ServerEvent::SessionCreated),
        "session.updated" => Ok(ServerEvent::SessionUpdated),
        "session.finished" => Ok(ServerEvent::SessionFinished),
        "input_audio_buffer.speech_started" => {
            Ok(ServerEvent::Transcript(TranscriptEvent::SpeechStarted))
        }
        "input_audio_buffer.speech_stopped" => {
            Ok(ServerEvent::Transcript(TranscriptEvent::SpeechEnded))
        }
        "conversation.item.input_audio_transcription.text" => {
            let text = format!(
                "{}{}",
                value["text"].as_str().unwrap_or_default(),
                value["stash"].as_str().unwrap_or_default()
            );
            if text.trim().is_empty() {
                Ok(ServerEvent::Ignored)
            } else {
                Ok(ServerEvent::Transcript(TranscriptEvent::Partial { text }))
            }
        }
        "conversation.item.input_audio_transcription.completed" => {
            let text = value["transcript"].as_str().unwrap_or_default().to_string();
            if text.trim().is_empty() {
                Ok(ServerEvent::Ignored)
            } else {
                Ok(ServerEvent::Transcript(TranscriptEvent::Final {
                    text,
                    confidence: 1.0,
                }))
            }
        }
        "conversation.item.input_audio_transcription.failed" | "error" => {
            let message = value["error"]["message"]
                .as_str()
                .or_else(|| value["message"].as_str())
                .unwrap_or("Unknown Aliyun Qwen3 ASR error")
                .to_string();
            Ok(ServerEvent::Transcript(TranscriptEvent::Error { message }))
        }
        _ => Ok(ServerEvent::Ignored),
    }
}

fn completed_item_id(message: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(message).ok()?;
    (value["type"].as_str() == Some("conversation.item.input_audio_transcription.completed"))
        .then(|| value["item_id"].as_str().unwrap_or_default().to_string())
        .filter(|item_id| !item_id.is_empty())
}

fn map_connect_error(error: WsError) -> AppError {
    match error {
        WsError::Http(response) if response.status() == 401 || response.status() == 403 => {
            AppError::Auth("Aliyun Qwen3 ASR authentication failed. Make sure the API key was created in the selected Beijing or Singapore region and has realtime ASR access.".to_string())
        }
        WsError::Http(response) => AppError::Api {
            status: response.status().as_u16(),
            body: response.status().to_string(),
        },
        other => AppError::Network(other.to_string()),
    }
}

impl Drop for AliyunQwen3AsrProvider {
    fn drop(&mut self) {
        self.record_audio_usage();
    }
}

#[async_trait]
impl SttProvider for AliyunQwen3AsrProvider {
    async fn connect(&mut self, config: &SttConfig) -> Result<(), AppError> {
        if config.api_key.trim().is_empty() {
            return Err(AppError::Auth(
                "Aliyun Qwen3 ASR API key is empty".to_string(),
            ));
        }

        self.record_audio_usage();
        self.sample_rate = config.sample_rate.max(1);
        self.region = config
            .provider_region
            .as_deref()
            .unwrap_or(ALIYUN_QWEN3_ASR_REGION_CHINA_MAINLAND)
            .to_owned();
        let request =
            self.build_request(config.api_key.trim(), config.provider_region.as_deref())?;
        let (ws, _) = connect_async(request).await.map_err(map_connect_error)?;
        self.ws = Some(ws);
        self.pending_audio.clear();
        self.completed_item_ids.clear();
        self.received_final = false;
        self.wait_for_session_event(|event| matches!(event, ServerEvent::SessionCreated))
            .await?;
        self.send_session_update(config).await?;
        self.wait_for_session_event(|event| matches!(event, ServerEvent::SessionUpdated))
            .await?;
        tracing::info!("Aliyun Qwen3 ASR WebSocket connected");
        Ok(())
    }

    async fn send_audio(&mut self, chunk: &[u8]) -> Result<(), AppError> {
        self.pending_audio.extend_from_slice(chunk);
        while self.pending_audio.len() >= AUDIO_CHUNK_BYTES {
            let audio: Vec<u8> = self.pending_audio.drain(..AUDIO_CHUNK_BYTES).collect();
            self.append_audio(&audio).await?;
        }
        Ok(())
    }

    async fn recv_transcript(&mut self) -> Result<Option<TranscriptEvent>, AppError> {
        let ws = match &mut self.ws {
            Some(ws) => ws,
            None => return Ok(None),
        };
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let item_id = completed_item_id(&text);
                match parse_server_message(&text)? {
                    ServerEvent::Transcript(TranscriptEvent::Final { text, confidence }) => {
                        if let Some(item_id) = item_id {
                            if !self.completed_item_ids.insert(item_id) {
                                return Ok(None);
                            }
                        }
                        self.received_final = true;
                        Ok(Some(TranscriptEvent::Final { text, confidence }))
                    }
                    ServerEvent::Transcript(event) => Ok(Some(event)),
                    _ => Ok(None),
                }
            }
            Some(Ok(Message::Close(_))) | None => {
                Err(AppError::Network(EARLY_CLOSE_MESSAGE.into()))
            }
            Some(Err(error)) => Err(AppError::Network(error.to_string())),
            _ => Ok(None),
        }
    }

    async fn disconnect(&mut self) -> Result<Option<String>, AppError> {
        self.finish_session(false).await
    }

    async fn recognize_saved_pcm(
        &mut self,
        config: &SttConfig,
        pcm: &[u8],
    ) -> Result<Option<String>, AppError> {
        let mut chunks = pcm.chunks(AUDIO_CHUNK_BYTES);
        let timeout = AUDIO_CHUNK_DURATION * chunks.len() as u32 + Duration::from_secs(30);
        tokio::time::timeout(timeout, async {
            self.connect(config).await?;
            let mut ticker = tokio::time::interval(AUDIO_CHUNK_DURATION);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut segments = Vec::new();
            // Finalized segments may arrive before the saved recording has finished playing.
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let Some(chunk) = chunks.next() else { break };
                        self.send_audio(chunk).await?;
                    }
                    event = self.recv_transcript() => match event? {
                        Some(TranscriptEvent::Final { text, .. }) => segments.push(text),
                        Some(TranscriptEvent::Error { message }) => return Err(AppError::Config(message)),
                        _ => {}
                    }
                }
            }
            if let Some(tail) = self.finish_session(true).await? {
                segments.push(tail);
            }
            Ok((!segments.is_empty()).then(|| segments.join(" ")))
        })
        .await
        .map_err(|_| AppError::Timeout(timeout))?
    }

    fn name(&self) -> &str {
        "Aliyun Qwen3 Realtime ASR"
    }
}

impl AliyunQwen3AsrProvider {
    async fn finish_session(
        &mut self,
        require_confirmation: bool,
    ) -> Result<Option<String>, AppError> {
        self.flush_pending_audio().await?;
        let had_audio = self.submitted_bytes > 0;
        self.record_audio_usage();
        let Some(mut ws) = self.ws.take() else {
            return Ok(None);
        };
        Self::send_json(
            &mut ws,
            serde_json::json!({
                "event_id": event_id(),
                "type": "session.finish",
            }),
        )
        .await?;

        let deadline = tokio::time::Instant::now() + FINISH_RESPONSE_TIMEOUT;
        let mut final_texts = Vec::new();
        let mut incomplete = Some(AppError::Timeout(FINISH_RESPONSE_TIMEOUT));
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, ws.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    let item_id = completed_item_id(&text);
                    match parse_server_message(&text)? {
                        ServerEvent::SessionFinished => {
                            incomplete = None;
                            break;
                        }
                        ServerEvent::Transcript(TranscriptEvent::Final { text, .. }) => {
                            let is_new = item_id
                                .map(|item_id| self.completed_item_ids.insert(item_id))
                                .unwrap_or(true);
                            if is_new {
                                final_texts.push(text);
                            }
                        }
                        ServerEvent::Transcript(TranscriptEvent::Error { message }) => {
                            return Err(AppError::Config(message));
                        }
                        _ => {}
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {
                    incomplete = Some(AppError::Network(EARLY_CLOSE_MESSAGE.into()));
                    break;
                }
                Err(_) => break,
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(error))) => return Err(AppError::Network(error.to_string())),
            }
        }
        let _ = ws.close(None).await;
        if require_confirmation || (had_audio && !self.received_final && final_texts.is_empty()) {
            if let Some(error) = incomplete {
                return Err(error);
            }
        }
        tracing::info!("Aliyun Qwen3 ASR disconnected");
        Ok((!final_texts.is_empty()).then(|| final_texts.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn test_config(language: Option<&str>) -> SttConfig {
        SttConfig {
            api_key: "test-key".to_string(),
            language: language.map(str::to_string),
            smart_format: true,
            sample_rate: 16_000,
            resource_id: None,
            operation_id: None,
            managed_audio: None,
            provider_region: None,
        }
    }

    async fn save_failed_recording(size: usize) -> (crate::storage::HistoryStore, i64) {
        use crate::storage::{HistoryEntry, HistoryRetentionPolicy, HistoryStore};

        let store = HistoryStore::new(":memory:".into()).unwrap();
        let entry: HistoryEntry = serde_json::from_value(serde_json::json!({
            "id": 0,
            "created_at": "2026-12-03T20:46:51",
            "context_profile_id": "general.native",
            "context_label": "Test",
            "context_icon_key": "general",
            "context_family": "general",
            "browser_access_status": "not_applicable",
            "provider_kind": "local",
            "raw_text": "",
            "polished_text": "",
            "active_scene_prompt_truncated": false,
            "output_status": "recognition_failed",
            "output_error": "stt_connection_failed",
        }))
        .unwrap();
        let mut archive = crate::audio::archive::ArchiveBuffer::default();
        archive.append(&vec![0; size]);
        let id = store
            .add_with_audio(
                entry,
                &HistoryRetentionPolicy::default(),
                archive.take_wav(),
            )
            .await
            .unwrap()
            .unwrap();
        (store, id)
    }

    #[test]
    fn builds_authorized_beijing_realtime_request() {
        let provider = AliyunQwen3AsrProvider::new();
        let request = provider
            .build_request("test-key", Some(ALIYUN_QWEN3_ASR_REGION_CHINA_MAINLAND))
            .unwrap();

        assert_eq!(request.uri(), ALIYUN_QWEN3_ASR_CHINA_URL);
        assert_eq!(request.headers()["authorization"], "Bearer test-key");
        assert_eq!(request.headers()["user-agent"], "OpenTypeless/1");
        assert_eq!(request.headers()["host"], "dashscope.aliyuncs.com");
    }

    #[test]
    fn builds_authorized_international_realtime_request() {
        let provider = AliyunQwen3AsrProvider::new();
        let request = provider
            .build_request("test-key", Some(ALIYUN_QWEN3_ASR_REGION_INTERNATIONAL))
            .unwrap();

        assert_eq!(request.uri(), ALIYUN_QWEN3_ASR_INTERNATIONAL_URL);
        assert_eq!(request.headers()["authorization"], "Bearer test-key");
        assert_eq!(request.headers()["host"], "dashscope-intl.aliyuncs.com");
    }

    #[test]
    fn missing_or_unknown_region_falls_back_to_beijing() {
        assert_eq!(qwen_realtime_url(None), ALIYUN_QWEN3_ASR_CHINA_URL);
        assert_eq!(
            qwen_realtime_url(Some("not-a-region")),
            ALIYUN_QWEN3_ASR_CHINA_URL
        );
    }

    #[test]
    fn maps_supported_languages_and_falls_back_to_auto_detect() {
        assert_eq!(qwen_language(Some("zh")), Some("zh"));
        assert_eq!(qwen_language(Some("nl")), None);
        assert_eq!(qwen_language(None), None);
    }

    #[test]
    fn parses_partial_using_confirmed_text_and_stash() {
        let event = parse_server_message(
            r#"{"type":"conversation.item.input_audio_transcription.text","text":"hello ","stash":"world"}"#,
        )
        .unwrap();

        match event {
            ServerEvent::Transcript(TranscriptEvent::Partial { text }) => {
                assert_eq!(text, "hello world");
            }
            _ => panic!("expected partial transcript"),
        }
    }

    #[test]
    fn parses_completed_transcript_and_error() {
        let completed = parse_server_message(
            r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"hello world"}"#,
        )
        .unwrap();
        let error =
            parse_server_message(r#"{"type":"error","error":{"message":"bad key"}}"#).unwrap();

        assert!(matches!(
            completed,
            ServerEvent::Transcript(TranscriptEvent::Final { text, .. }) if text == "hello world"
        ));
        assert!(matches!(
            error,
            ServerEvent::Transcript(TranscriptEvent::Error { message }) if message == "bad key"
        ));
    }

    #[tokio::test]
    async fn reports_an_early_socket_close_when_audio_went_upstream_without_a_final() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"type":"session.created"}"#.into()))
                .await
                .unwrap();
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(r#"{"type":"session.updated"}"#.into()))
                .await
                .unwrap();
            let audio = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(audio.contains("input_audio_buffer.append"));
            let finish = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(finish.contains("session.finish"));
            ws.close(None).await.unwrap();
        });
        let mut provider = AliyunQwen3AsrProvider::with_url(format!("ws://{address}"));
        provider.connect(&test_config(Some("zh"))).await.unwrap();
        provider.send_audio(&[0; 3200]).await.unwrap();
        let error = provider.disconnect().await.unwrap_err();
        assert_eq!(error.to_user_error().code, "stt_connection_failed");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn saved_audio_replay_keeps_confirmed_segments_before_and_after_finish() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"type":"session.created"}"#.into()))
                .await
                .unwrap();
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(r#"{"type":"session.updated"}"#.into()))
                .await
                .unwrap();
            let early = Message::Text(r#"{"type":"conversation.item.input_audio_transcription.completed","item_id":"a","transcript":"第一段"}"#.into());
            for size in [AUDIO_CHUNK_BYTES, 320] {
                let frame = ws.next().await.unwrap().unwrap().into_text().unwrap();
                let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
                assert_eq!(frame["type"], "input_audio_buffer.append");
                assert_eq!(
                    STANDARD
                        .decode(frame["audio"].as_str().unwrap())
                        .unwrap()
                        .len(),
                    size
                );
                if size == AUDIO_CHUNK_BYTES {
                    ws.send(early.clone()).await.unwrap();
                }
            }
            let finish = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(finish.contains("session.finish"));
            ws.send(early).await.unwrap();
            ws.send(Message::Text(r#"{"type":"conversation.item.input_audio_transcription.completed","item_id":"b","transcript":"second segment"}"#.into())).await.unwrap();
            ws.send(Message::Text(r#"{"type":"session.finished"}"#.into()))
                .await
                .unwrap();
        });
        let mut provider = AliyunQwen3AsrProvider::with_url(format!("ws://{address}"));
        let (history, id) = save_failed_recording(AUDIO_CHUNK_BYTES + 320).await;
        let saved = history.read_audio(id).await.unwrap().unwrap();
        let pcm = crate::audio::archive::decode_archive_wav(&saved).unwrap();
        let recovered = provider
            .recognize_saved_pcm(&test_config(None), pcm)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered, "第一段 second segment");
        assert!(history.complete_recovered(id, &recovered).await.unwrap());
        let row = history.get(id).await.unwrap().unwrap();
        assert_eq!(row.raw_text, recovered);
        assert!(row.output_status.is_none());
        assert_eq!(history.read_audio(id).await.unwrap(), Some(saved));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn saved_audio_retry_fails_if_the_socket_closes_before_confirmation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"type":"session.created"}"#.into()))
                .await
                .unwrap();
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(r#"{"type":"session.updated"}"#.into()))
                .await
                .unwrap();
            ws.next().await.unwrap().unwrap();
            let finish = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(finish.contains("session.finish"));
            ws.send(Message::Text(r#"{"type":"conversation.item.input_audio_transcription.completed","item_id":"a","transcript":"only an early segment"}"#.into())).await.unwrap();
            ws.close(None).await.unwrap();
        });
        let mut provider = AliyunQwen3AsrProvider::with_url(format!("ws://{address}"));
        let (history, id) = save_failed_recording(AUDIO_CHUNK_BYTES).await;
        let saved = history.read_audio(id).await.unwrap().unwrap();
        let pcm = crate::audio::archive::decode_archive_wav(&saved).unwrap();
        let error = provider
            .recognize_saved_pcm(&test_config(None), pcm)
            .await
            .unwrap_err();
        assert_eq!(error.to_user_error().code, "stt_connection_failed");
        let row = history.get(id).await.unwrap().unwrap();
        assert_eq!(row.output_status.as_deref(), Some("recognition_failed"));
        assert_eq!(history.read_audio(id).await.unwrap(), Some(saved));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn streams_100ms_audio_and_drains_the_final_transcript() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(
                serde_json::json!({ "type": "session.created" }).to_string(),
            ))
            .await
            .unwrap();

            let update = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&update).unwrap()["type"],
                "session.update"
            );
            ws.send(Message::Text(
                serde_json::json!({ "type": "session.updated" }).to_string(),
            ))
            .await
            .unwrap();

            let append = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let append: serde_json::Value = serde_json::from_str(&append).unwrap();
            assert_eq!(append["type"], "input_audio_buffer.append");
            assert_eq!(
                STANDARD
                    .decode(append["audio"].as_str().unwrap())
                    .unwrap()
                    .len(),
                3200
            );
            ws.send(Message::Text(
                serde_json::json!({
                    "type": "conversation.item.input_audio_transcription.text",
                    "text": "hello ",
                    "stash": "world"
                })
                .to_string(),
            ))
            .await
            .unwrap();

            let finish = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&finish).unwrap()["type"],
                "session.finish"
            );
            ws.send(Message::Text(
                serde_json::json!({
                    "type": "conversation.item.input_audio_transcription.completed",
                    "item_id": "item-1",
                    "transcript": "hello world"
                })
                .to_string(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(
                serde_json::json!({ "type": "session.finished" }).to_string(),
            ))
            .await
            .unwrap();
        });

        let mut provider = AliyunQwen3AsrProvider::with_url(format!("ws://{address}"));
        provider.connect(&test_config(Some("zh"))).await.unwrap();
        for _ in 0..5 {
            provider.send_audio(&vec![1; 640]).await.unwrap();
        }
        assert!(matches!(
            provider.recv_transcript().await.unwrap(),
            Some(TranscriptEvent::Partial { text }) if text == "hello world"
        ));
        assert_eq!(
            provider.disconnect().await.unwrap().as_deref(),
            Some("hello world")
        );
        server.await.unwrap();
    }

    #[test]
    fn maps_unauthorized_websocket_upgrade_to_auth_error() {
        let response = http::Response::builder().status(401).body(None).unwrap();
        assert!(matches!(
            map_connect_error(WsError::Http(response)),
            AppError::Auth(_)
        ));
    }
}
