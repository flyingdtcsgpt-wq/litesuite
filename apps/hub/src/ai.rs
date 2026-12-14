//! `lite-hub ai organize` — 녹음을 받아쓰고(선택) 정리해 마크다운으로 적는다.
//!
//! 메모장이 이 명령을 불러 쓴다(통신은 HTTPS를 갖춘 허브가 맡는다). 진행 상황은 표준 출력에
//! `@진행 …` 줄로 알리고, 결과는 `--out` 파일에 쓴다. 설정과 글 짓기는 [`suite_core::ai`]에 있다.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use suite_core::ai::{self, AiSettings, Segment, SummaryKind};
use suite_core::wav;

/// Messages API 버전.
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// 거절되면 서버가 다른 모델로 이어 주는 기능(베타).
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

fn progress(what: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}{what}", ai::PROGRESS);
    let _ = out.flush();
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        // 오류 응답도 본문(오류 종류)을 읽어야 무엇이 잘못됐는지 알려 줄 수 있다
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        // 10분짜리 조각을 올리고 받아쓰기를 기다리는 시간까지
        .timeout_global(Some(Duration::from_secs(20 * 60)))
        .build()
        .into()
}

/// 녹음 하나를 정리해 `out`에 쓴다.
pub fn organize(recording: &Path, out: &Path, notes: Option<&Path>, label: Option<&str>) -> Result<()> {
    let settings = AiSettings::load();
    settings.check()?;
    let label = label.map(str::to_string).unwrap_or_else(|| recording.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    let agent = agent();

    let segments = transcribe(&agent, &settings, recording)?;
    let transcript = ai::transcript_lines(&segments);

    let mut by = format!("받아쓰기 {}", settings.transcribe.model.trim());
    let summary = if settings.summarize.kind == SummaryKind::Off || transcript.trim().is_empty() {
        None
    } else {
        progress("정리");
        let notes = match notes {
            Some(p) => std::fs::read_to_string(p).with_context(|| format!("메모 읽기 실패: {}", p.display()))?,
            None => String::new(),
        };
        by.push_str(&format!(" · 정리 {}", settings.summarize.model.trim()));
        // 정리가 안 되어도 받아쓴 글은 남긴다
        Some(summarize(&agent, &settings, &label, &notes, &transcript).unwrap_or_else(|e| format!("_정리하지 못했습니다: {e:#}_")))
    };
    let text = ai::result_markdown(&label, summary.as_deref(), &transcript, &by);
    suite_core::fsutil::atomic_write(out, text.as_bytes())?;
    progress("끝");
    Ok(())
}

// ───────────────────────── 받아쓰기 ─────────────────────────

/// 보낼 조각: 파일 이름, 형식, 내용, 녹음에서 시작하는 시각.
struct Piece {
    name: String,
    mime: &'static str,
    bytes: Vec<u8>,
    offset: f64,
}

fn transcribe(agent: &ureq::Agent, settings: &AiSettings, recording: &Path) -> Result<Vec<Segment>> {
    let mut segments = vec![];
    match wav::Reader::open(recording) {
        Ok(mut reader) => {
            // WAV: 16kHz 모노로 줄여 10분 안쪽 조각으로 나눈다(말이 끊기는 곳에서)
            let spec = reader.spec();
            let rate = spec.rate.max(1);
            let total = spec.frames;
            let count = (spec.secs() / ai::CHUNK_SECS).ceil().max(1.0) as usize;
            let (mut pos, mut index) = (0u64, 0usize);
            while pos < total {
                index += 1;
                progress(&format!("받아쓰기 {index}/{}", count.max(index)));
                let samples = reader.read(pos, (ai::CHUNK_SECS * rate as f64) as usize)?;
                if samples.is_empty() {
                    break;
                }
                let last = pos + samples.len() as u64 >= total;
                let cut = if last { samples.len() } else { ai::quiet_cut(&samples, rate, 30.0).max(rate as usize) };
                let voice = if rate == wav::RATE { samples[..cut].to_vec() } else { wav::resample(&samples[..cut], rate, wav::RATE) };
                let pcm: Vec<i16> = voice.iter().map(|s| wav::to_i16(*s)).collect();
                let piece = Piece { name: "recording.wav".into(), mime: "audio/wav", bytes: wav::encode(wav::RATE, &pcm), offset: pos as f64 / rate as f64 };
                segments.extend(transcribe_piece(agent, settings, &piece)?);
                pos += cut as u64;
            }
        }
        Err(_) => {
            // 다른 소리 형식은 그대로 보낸다(나눌 수 없으니 크기에 한도가 있다)
            let size = std::fs::metadata(recording).with_context(|| format!("녹음을 찾지 못했습니다: {}", recording.display()))?.len();
            if size > ai::MAX_UPLOAD {
                bail!(
                    "WAV가 아닌 소리 파일은 {}까지만 보낼 수 있습니다({}). 미디어 변환기로 WAV로 바꾸면 나눠서 보냅니다",
                    suite_core::fsutil::human_size(ai::MAX_UPLOAD),
                    suite_core::fsutil::human_size(size)
                );
            }
            progress("받아쓰기 1/1");
            let ext = suite_core::fsutil::ext_lower(recording);
            let piece = Piece { name: format!("recording.{ext}"), mime: audio_mime(&ext), bytes: std::fs::read(recording)?, offset: 0.0 };
            segments.extend(transcribe_piece(agent, settings, &piece)?);
        }
    }
    Ok(segments)
}

fn audio_mime(ext: &str) -> &'static str {
    match ext {
        "mp3" => "audio/mpeg",
        "m4a" | "mp4" | "aac" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "webm" => "audio/webm",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn transcribe_piece(agent: &ureq::Agent, settings: &AiSettings, piece: &Piece) -> Result<Vec<Segment>> {
    let t = &settings.transcribe;
    let url = format!("{}/audio/transcriptions", t.base_url.trim().trim_end_matches('/'));
    let send = |detailed: bool| {
        let mut form = Multipart::new();
        form.text("model", t.model.trim());
        if detailed {
            // 토막마다 시각이 붙은 답
            form.text("response_format", "verbose_json");
            form.text("timestamp_granularities[]", "segment");
        } else {
            form.text("response_format", "json");
        }
        if !settings.language.trim().is_empty() {
            form.text("language", settings.language.trim());
        }
        form.file("file", &piece.name, piece.mime, &piece.bytes);
        let (content_type, body) = form.finish();
        call(&url, || {
            let mut req = agent.post(&url).header("content-type", &content_type);
            if !t.key.is_empty() {
                req = req.header("authorization", format!("Bearer {}", t.key.get()));
            }
            req.send(&body[..])
        })
    };
    let answer = match send(true) {
        Ok(v) => v,
        // 시각이 붙은 답(verbose_json)을 모르는 서비스: 글만 받는다
        Err(e) if e.downcast_ref::<ServiceError>().is_some_and(|s| s.status == 400) => send(false).map_err(|_| e)?,
        Err(e) => return Err(e),
    };
    Ok(ai::parse_transcription(&answer, piece.offset))
}

/// `multipart/form-data` 본문.
struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Multipart {
    fn new() -> Multipart {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        Multipart { boundary: format!("----litesuite{nanos:x}{:x}", std::process::id()), body: vec![] }
    }

    fn text(&mut self, name: &str, value: &str) {
        self.body.extend(format!("--{}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n", self.boundary).as_bytes());
    }

    fn file(&mut self, name: &str, file_name: &str, mime: &str, bytes: &[u8]) {
        self.body.extend(format!("--{}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n", self.boundary).as_bytes());
        self.body.extend_from_slice(bytes);
        self.body.extend_from_slice(b"\r\n");
    }

    fn finish(mut self) -> (String, Vec<u8>) {
        self.body.extend(format!("--{}--\r\n", self.boundary).as_bytes());
        (format!("multipart/form-data; boundary={}", self.boundary), self.body)
    }
}

// ───────────────────────── 정리 ─────────────────────────

fn summarize(agent: &ureq::Agent, settings: &AiSettings, label: &str, notes: &str, transcript: &str) -> Result<String> {
    let s = &settings.summarize;
    let system = ai::summary_system(&settings.instructions);
    let request = ai::summary_request(label, notes, transcript);
    let base = s.base_url.trim().trim_end_matches('/');
    let model = s.model.trim();
    match s.kind {
        SummaryKind::Off => Ok(String::new()),
        SummaryKind::Claude => {
            let url = format!("{}/messages", if base.ends_with("/v1") { base.to_string() } else { format!("{base}/v1") });
            let mut body = json!({
                "model": model,
                "max_tokens": 16000,
                "system": system,
                "messages": [{"role": "user", "content": request}],
            });
            if effort_ok(model) {
                body["output_config"] = json!({"effort": "medium"});
            }
            let fallback = ai::claude_fallback_ok(model);
            if fallback {
                body["fallbacks"] = json!("default");
            }
            let body = body.to_string();
            let answer = call(&url, || {
                let mut req = agent.post(&url).header("content-type", "application/json").header("x-api-key", s.key.get()).header("anthropic-version", ANTHROPIC_VERSION);
                if fallback {
                    req = req.header("anthropic-beta", FALLBACK_BETA);
                }
                req.send(&body)
            })?;
            claude_text(&answer)
        }
        SummaryKind::OpenAi => {
            let url = format!("{base}/chat/completions");
            let body = json!({
                "model": model,
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": request}],
            })
            .to_string();
            let answer = call(&url, || {
                let mut req = agent.post(&url).header("content-type", "application/json");
                if !s.key.is_empty() {
                    req = req.header("authorization", format!("Bearer {}", s.key.get()));
                }
                req.send(&body)
            })?;
            chat_text(&answer)
        }
    }
}

/// 생각의 깊이(effort)를 받는 Claude 모델인가.
fn effort_ok(model: &str) -> bool {
    ["claude-fable-5", "claude-mythos-5", "claude-opus-5", "claude-sonnet-5", "claude-haiku-5", "claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6", "claude-sonnet-4-6"].iter().any(|p| model.starts_with(p))
}

/// Claude의 답에서 글을 모은다(생각 블록 등은 뺀다).
fn claude_text(answer: &Value) -> Result<String> {
    if answer["stop_reason"] == "refusal" {
        let why = answer["stop_details"]["category"].as_str().map(|c| format!(" ({c})")).unwrap_or_default();
        bail!("정리 서비스가 이 녹음의 정리를 거절했습니다{why}");
    }
    let text: String = answer["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("");
    if text.trim().is_empty() {
        bail!("정리 서비스가 빈 답을 보냈습니다");
    }
    Ok(if answer["stop_reason"] == "max_tokens" { format!("{}\n\n_(정리가 길어 끝이 잘렸습니다)_", text.trim_end()) } else { text })
}

/// OpenAI 호환 답에서 글을 꺼낸다.
fn chat_text(answer: &Value) -> Result<String> {
    let choice = &answer["choices"][0];
    let text = choice["message"]["content"].as_str().unwrap_or_default();
    // 생각을 <think>…</think>로 내보내는 모델(이 PC의 작은 모델들)
    let text = match (text.find("<think>"), text.find("</think>")) {
        (Some(a), Some(b)) if a < b => format!("{}{}", &text[..a], &text[b + "</think>".len()..]),
        _ => text.to_string(),
    };
    if text.trim().is_empty() {
        bail!("정리 서비스가 빈 답을 보냈습니다");
    }
    Ok(if choice["finish_reason"] == "length" { format!("{}\n\n_(정리가 길어 끝이 잘렸습니다)_", text.trim()) } else { text.trim().to_string() })
}

// ───────────────────────── 요청과 오류 ─────────────────────────

/// 서비스가 오류로 답했다.
#[derive(Debug)]
struct ServiceError {
    status: u16,
    message: String,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

/// 요청을 보내고 JSON 답을 받는다. 붐빔·일시 오류는 기다렸다 몇 번 다시 보낸다.
fn call(url: &str, send: impl Fn() -> Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value> {
    let host = ai::host_of(url);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut response = match send() {
            Ok(r) => r,
            Err(e) if attempt < 3 && matches!(e, ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed) => {
                std::thread::sleep(Duration::from_secs(2 * attempt));
                continue;
            }
            Err(e) => {
                use std::io::ErrorKind::*;
                let unreachable = match &e {
                    ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
                    ureq::Error::Io(io) => matches!(io.kind(), ConnectionRefused | ConnectionReset | ConnectionAborted | NotConnected | HostUnreachable | NetworkUnreachable),
                    _ => false,
                };
                if unreachable {
                    bail!("{host}에 연결하지 못했습니다. 인터넷 연결이나 그 서버가 켜져 있는지 확인하세요");
                }
                if matches!(e, ureq::Error::Timeout(_)) {
                    bail!("{host}의 답이 너무 늦습니다");
                }
                return Err(anyhow!(e).context(format!("{host}에 보내지 못했습니다")));
            }
        };
        let status = response.status().as_u16();
        let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
        let text = response.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string().unwrap_or_default();
        if (200..300).contains(&status) {
            return serde_json::from_str(&text).with_context(|| format!("{host}의 답을 읽지 못했습니다"));
        }
        let error: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let retry = matches!(status, 408 | 429 | 500..=599) && error["error"]["details"]["error_code"] != "enforced_spend_limit_reached";
        if retry && attempt < 4 {
            std::thread::sleep(Duration::from_secs(wait.unwrap_or(2u64.pow(attempt as u32 + 1)).clamp(1, 60)));
            continue;
        }
        return Err(ServiceError { status, message: explain(&host, status, &error) }.into());
    }
}

/// 오류 답을 사람이 알아듣게. 종류는 상태 번호와 오류 종류로 가른다(설명 글은 덧붙이기만 한다).
fn explain(host: &str, status: u16, error: &Value) -> String {
    let kind = error["error"]["type"].as_str().unwrap_or_default();
    let detail = error["error"]["message"].as_str().map(|m| m.chars().take(300).collect::<String>()).unwrap_or_default();
    let detail = if detail.is_empty() { String::new() } else { format!(" — {detail}") };
    match status {
        401 => format!("{host}: 키가 맞지 않습니다. 설정에서 키를 확인하세요"),
        402 => format!("{host}: 결제 정보나 남은 크레딧을 확인하세요"),
        403 => format!("{host}: 이 키로는 쓸 수 없는 모델·기능입니다{detail}"),
        404 => format!("{host}: 주소나 모델 이름을 확인하세요{detail}"),
        413 => format!("{host}: 보낸 파일이 너무 큽니다"),
        429 if error["error"]["details"]["error_code"] == "enforced_spend_limit_reached" => format!("{host}: 정해 둔 사용 금액 한도에 닿았습니다"),
        429 => format!("{host}: 요청이 너무 잦습니다. 잠시 뒤에 다시 하세요"),
        529 => format!("{host}: 서비스가 붐빕니다. 잠시 뒤에 다시 하세요"),
        500..=599 => format!("{host}: 서비스 쪽 오류입니다(HTTP {status}). 잠시 뒤에 다시 하세요"),
        _ if kind.is_empty() => format!("{host}: 요청이 거절되었습니다(HTTP {status}){detail}"),
        _ => format!("{host}: 요청이 거절되었습니다({kind}){detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_bodies_are_well_formed() {
        let mut m = Multipart::new();
        m.text("model", "whisper-1");
        m.file("file", "a.wav", "audio/wav", b"RIFF");
        let (ct, body) = m.finish();
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let body = String::from_utf8(body).unwrap();
        assert!(body.starts_with(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n")));
        assert!(body.contains("filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\r\n"));
        assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[test]
    fn answers_are_read_and_refusals_reported() {
        let ok = json!({"stop_reason": "end_turn", "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "**요약**\n"}, {"type": "text", "text": "회의"}]});
        assert_eq!(claude_text(&ok).unwrap(), "**요약**\n회의");
        let refused = json!({"stop_reason": "refusal", "stop_details": {"category": "cyber"}, "content": []});
        assert!(claude_text(&refused).unwrap_err().to_string().contains("거절"));
        let cut = json!({"stop_reason": "max_tokens", "content": [{"type": "text", "text": "길다"}]});
        assert!(claude_text(&cut).unwrap().contains("잘렸습니다"));
        let chat = json!({"choices": [{"message": {"content": "<think>음</think>\n**요약**\n회의"}, "finish_reason": "stop"}]});
        assert_eq!(chat_text(&chat).unwrap(), "**요약**\n회의");
        assert!(effort_ok("claude-opus-5-5") && !effort_ok("claude-haiku-4-5"));
    }

    #[test]
    fn errors_are_explained_by_kind() {
        let spend = json!({"type": "error", "error": {"type": "rate_limit_error", "message": "x", "details": {"error_code": "enforced_spend_limit_reached"}}});
        assert!(explain("api.anthropic.com", 429, &spend).contains("한도"));
        assert!(explain("h", 401, &Value::Null).contains("키"));
        assert!(explain("h", 400, &json!({"error": {"type": "invalid_request_error", "message": "bad"}})).contains("invalid_request_error) — bad"));
    }
}
