//! Cloud speech-to-text (ported from sush-core). Audio goes in as a WAV file
//! and plain text comes out, over one of five wire formats:
//! `/audio/transcriptions` (OpenAI, Groq, Azure: whisper and gpt-4o-transcribe
//! models), Sarvam AI's `/speech-to-text`, xAI's `/stt`, ElevenLabs' `/speech-to-text`,
//! or Ollama's native chat with an audio-capable model.

use std::time::Duration;

use base64::Engine;
use futures::{StreamExt, TryStreamExt};
use serde_json::{json, Value};

use crate::error::check_status;
use crate::settings::{CloudStt, SttApi};
use crate::{audio, Error, Result, SAMPLE_RATE};

const OLLAMA_PROMPT: &str = "Transcribe this audio verbatim. Output only the transcription, with punctuation. \
If there is no speech, output nothing.";

/// Sarvam's REST endpoint takes at most 30 s of audio; pieces stay under it.
const SARVAM_PIECE_SECS: usize = 25;
/// Pieces in flight at once, so a long dictation doesn't trip rate limits.
const SARVAM_PARALLEL: usize = 4;
/// Retries of a piece that hit a rate limit or a server error.
const SARVAM_RETRIES: u64 = 2;

/// Languages xAI's `format` (inverse text normalisation) supports.
const XAI_FORMAT_LANGUAGES: &[&str] = &["ar", "de", "en", "es", "fr", "ja", "pt", "ru", "sv", "vi", "zh"];

pub struct Options<'a> {
    /// ISO 639-1 code; `None` lets the service detect it.
    pub language: Option<&'a str>,
    /// Terms to bias recognition toward.
    pub vocabulary: &'a str,
}

/// Transcribe a 16 kHz mono clip.
pub async fn transcribe(cfg: &CloudStt, key: Option<&str>, http: &reqwest::Client, samples: &[f32], opts: Options<'_>) -> Result<String> {
    if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
        return Err(Error::Config("Choose a speech provider and model in Settings → Engine.".into()));
    }
    let base = cfg.base_url.trim().trim_end_matches('/');
    let text = match cfg.api {
        SttApi::Transcriptions => {
            let file = reqwest::multipart::Part::bytes(audio::encode_wav(samples)).file_name("audio.wav").mime_str("audio/wav")?;
            let mut form = reqwest::multipart::Form::new()
                .text("model", cfg.model.trim().to_string())
                .text("response_format", "json")
                .part("file", file);
            if let Some(lang) = opts.language {
                form = form.text("language", lang.to_string());
            }
            if !opts.vocabulary.trim().is_empty() {
                form = form.text("prompt", opts.vocabulary.trim().to_string());
            }
            let mut req = http.post(format!("{base}/audio/transcriptions")).multipart(form).timeout(Duration::from_secs(120));
            if let Some(key) = key {
                req = req.bearer_auth(key);
            }
            let resp = req.send().await.map_err(Error::sending("the speech service"))?;
            parse_transcription(&check_status("the speech service", resp).await?.json().await?)?
        }
        SttApi::Sarvam => sarvam(base, cfg.model.trim(), key, http, samples, &opts).await?,
        SttApi::Xai => {
            let file = reqwest::multipart::Part::bytes(audio::encode_wav(samples)).file_name("audio.wav").mime_str("audio/wav")?;
            let mut form = reqwest::multipart::Form::new().text("model", cfg.model.trim().to_string());
            if let Some(lang) = opts.language {
                form = form.text("language", lang.to_string());
                // Inverse text normalisation ("twenty dollars" → "$20"); xAI rejects it without a language it formats.
                if XAI_FORMAT_LANGUAGES.contains(&lang) {
                    form = form.text("format", "true");
                }
            }
            for term in xai_keyterms(opts.vocabulary) {
                form = form.text("keyterm", term.to_string());
            }
            // xAI may ignore fields after the file, so it goes last.
            form = form.part("file", file);
            let mut req = http.post(format!("{base}/stt")).multipart(form).timeout(Duration::from_secs(120));
            if let Some(key) = key {
                req = req.bearer_auth(key);
            }
            let resp = req.send().await.map_err(Error::sending("xAI"))?;
            parse_transcription(&check_status("xAI", resp).await?.json().await?)?
        }
        SttApi::Elevenlabs => {
            let file = reqwest::multipart::Part::bytes(audio::encode_wav(samples)).file_name("audio.wav").mime_str("audio/wav")?;
            // Scribe otherwise writes sounds like "(laughter)" into the text, which a dictation shouldn't paste.
            let mut form = reqwest::multipart::Form::new().text("model_id", cfg.model.trim().to_string()).text("tag_audio_events", "false");
            if let Some(lang) = opts.language {
                form = form.text("language_code", lang.to_string());
            }
            // Same limits as xAI's: at most 100 terms of at most 50 characters, one field each.
            for term in xai_keyterms(opts.vocabulary) {
                form = form.text("keyterms", term.to_string());
            }
            form = form.part("file", file);
            let mut req = http.post(format!("{base}/speech-to-text")).multipart(form).timeout(Duration::from_secs(120));
            if let Some(key) = key {
                req = req.header("xi-api-key", key);
            }
            let resp = req.send().await.map_err(Error::sending("ElevenLabs"))?;
            parse_transcription(&check_status("ElevenLabs", resp).await?.json().await?)?
        }
        SttApi::OllamaChat => {
            let audio = base64::engine::general_purpose::STANDARD.encode(audio::encode_wav(samples));
            let body = json!({
                "model": cfg.model.trim(),
                "stream": false,
                // Gemma-style models think by default, which wastes time and garbles transcripts.
                "think": false,
                "options": { "temperature": 0 },
                "messages": [{ "role": "user", "content": OLLAMA_PROMPT, "images": [audio] }],
            });
            let mut req = http.post(format!("{}/api/chat", ollama_root(base))).json(&body).timeout(Duration::from_secs(120));
            if let Some(key) = key {
                req = req.bearer_auth(key);
            }
            let resp = req.send().await.map_err(Error::sending("Ollama"))?;
            parse_ollama(&check_status("Ollama", resp).await?.json().await?)?
        }
    };
    Ok(text.trim().to_string())
}

/// Sarvam bills per second and caps a request at 30 s, so the clip loses its
/// silence and is cut at pauses into pieces sent a few at a time, in order.
async fn sarvam(base: &str, model: &str, key: Option<&str>, http: &reqwest::Client, samples: &[f32], opts: &Options<'_>) -> Result<String> {
    let samples = audio::squeeze_silence(samples);
    let pieces = audio::split_at_pauses(&samples, SARVAM_PIECE_SECS * SAMPLE_RATE as usize);
    // Collected first: a stream holding a borrowing closure isn't `Send` to the spawned dictation task.
    let requests: Vec<_> = pieces
        .into_iter()
        .filter(|p| !audio::is_silent(p))
        .map(|piece| sarvam_piece(base, model, key, http, piece, opts))
        .collect();
    let texts: Vec<String> = futures::stream::iter(requests).buffered(SARVAM_PARALLEL).try_collect().await?;
    Ok(join_pieces(texts))
}

async fn sarvam_piece(base: &str, model: &str, key: Option<&str>, http: &reqwest::Client, piece: &[f32], opts: &Options<'_>) -> Result<String> {
    let mut attempt = 0;
    loop {
        match sarvam_request(base, model, key, http, piece, opts).await {
            Err(Error::Status { status, .. }) if (status == 429 || status >= 500) && attempt < SARVAM_RETRIES => {
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
            result => return result,
        }
    }
}

async fn sarvam_request(base: &str, model: &str, key: Option<&str>, http: &reqwest::Client, piece: &[f32], opts: &Options<'_>) -> Result<String> {
    let file = reqwest::multipart::Part::bytes(audio::encode_wav(piece)).file_name("audio.wav").mime_str("audio/wav")?;
    let mut form = reqwest::multipart::Form::new()
        .text("model", model.to_string())
        .text("language_code", sarvam_language(opts.language))
        .part("file", file);
    // Only saaras:v4 takes key terms; older models reject the field.
    if model.starts_with("saaras:v4") {
        if let Some(terms) = sarvam_keyterms(opts.vocabulary) {
            form = form.text("keyterms", terms);
        }
    }
    let mut req = http.post(format!("{base}/speech-to-text")).multipart(form).timeout(Duration::from_secs(120));
    if let Some(key) = key {
        req = req.header("api-subscription-key", key);
    }
    let resp = req.send().await.map_err(Error::sending("Sarvam"))?;
    parse_sarvam(&check_status("Sarvam", resp).await?.json().await?)
}

/// The pieces' transcripts as one, skipping any that heard nothing.
fn join_pieces(texts: Vec<String>) -> String {
    texts.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

fn parse_transcription(body: &Value) -> Result<String> {
    body.get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::Decode("The speech service sent back an answer without any words in it. Try again.".into()))
}

fn parse_sarvam(body: &Value) -> Result<String> {
    body.get("transcript")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::Decode("Sarvam sent back an answer without any words in it. Try again.".into()))
}

/// Sarvam wants BCP-47 Indian locales ("hi-IN"); anything it doesn't cover,
/// or no language at all, means auto-detect.
pub(crate) fn sarvam_language(language: Option<&str>) -> String {
    let code = match language.unwrap_or("") {
        "or" => "od",
        c @ ("hi" | "bn" | "kn" | "ml" | "mr" | "od" | "pa" | "ta" | "te" | "en" | "gu" | "as" | "ur" | "ne" | "kok" | "ks" | "sd" | "sa" | "sat"
        | "mni" | "brx" | "mai" | "doi") => c,
        _ => return "unknown".into(),
    };
    format!("{code}-IN")
}

/// The vocabulary as Sarvam's `keyterms`: a JSON array of at most 50 terms
/// of at most 64 characters, split on commas and newlines.
fn sarvam_keyterms(vocabulary: &str) -> Option<String> {
    let terms: Vec<&str> = vocabulary.split([',', '\n']).map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= 64).take(50).collect();
    (!terms.is_empty()).then(|| Value::from(terms).to_string())
}

/// The vocabulary as xAI's repeated `keyterm` fields: at most 100 terms of at most 50 characters.
fn xai_keyterms(vocabulary: &str) -> Vec<&str> {
    vocabulary.split([',', '\n']).map(str::trim).filter(|t| !t.is_empty() && t.chars().count() <= 50).take(100).collect()
}

fn parse_ollama(body: &Value) -> Result<String> {
    body.pointer("/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::Decode("Ollama sent back an empty answer. Check the model can take audio, then try again.".into()))
}

/// Ollama is usually configured with its OpenAI-compatible `/v1` URL; the
/// native API lives at the server root.
fn ollama_root(base_url: &str) -> &str {
    let base = base_url.trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_root_strips_openai_suffix() {
        assert_eq!(ollama_root("http://localhost:11434/v1"), "http://localhost:11434");
        assert_eq!(ollama_root("http://localhost:11434/v1/"), "http://localhost:11434");
        assert_eq!(ollama_root("http://localhost:11434"), "http://localhost:11434");
    }

    #[test]
    fn parses_responses() {
        assert_eq!(parse_transcription(&json!({"text": "hi there"})).unwrap(), "hi there");
        assert!(parse_transcription(&json!({"error": "x"})).is_err());
        // ElevenLabs' Scribe answers with the transcript in `text`, beside its words.
        assert_eq!(
            parse_transcription(&json!({"language_code": "en", "language_probability": 0.98, "text": "Hello world.", "words": []})).unwrap(),
            "Hello world."
        );
        assert_eq!(parse_sarvam(&json!({"request_id": "r", "transcript": "namaste", "language_code": "hi-IN"})).unwrap(), "namaste");
        assert!(parse_sarvam(&json!({"text": "x"})).is_err());
        assert_eq!(parse_ollama(&json!({"message": {"role": "assistant", "content": "hello"}})).unwrap(), "hello");
        assert!(parse_ollama(&json!({})).is_err());
    }

    #[test]
    fn maps_sarvam_languages_and_keyterms() {
        assert_eq!(sarvam_language(Some("hi")), "hi-IN");
        assert_eq!(sarvam_language(Some("or")), "od-IN");
        assert_eq!(sarvam_language(Some("fr")), "unknown");
        assert_eq!(sarvam_language(None), "unknown");
        assert_eq!(sarvam_keyterms(" Sush, Tauri\nwhisper.cpp ,").as_deref(), Some(r#"["Sush","Tauri","whisper.cpp"]"#));
        assert_eq!(sarvam_keyterms("  "), None);
    }

    #[test]
    fn xai_keyterms_skip_long_and_empty_terms() {
        let long = "x".repeat(51);
        assert_eq!(xai_keyterms(&format!(" Sush, {long}\nwhisper.cpp ,")), vec!["Sush", "whisper.cpp"]);
        assert!(xai_keyterms("").is_empty());
        let many: String = (0..150).map(|i| format!("t{i},")).collect();
        assert_eq!(xai_keyterms(&many).len(), 100);
        // xAI answers in the same `text` field as /audio/transcriptions.
        assert_eq!(
            parse_transcription(&json!({"text": "The balance is $167,983.15.", "language": "en", "duration": 2.1})).unwrap(),
            "The balance is $167,983.15."
        );
    }

    #[test]
    fn joins_piece_transcripts() {
        assert_eq!(join_pieces(vec!["Hello there.".into(), " ".into(), " How are you? ".into()]), "Hello there. How are you?");
        assert_eq!(join_pieces(vec![]), "");
    }

    #[tokio::test]
    async fn rejects_missing_config() {
        let cfg = CloudStt { base_url: "".into(), ..CloudStt::default() };
        let err = transcribe(&cfg, None, &reqwest::Client::new(), &[], Options { language: None, vocabulary: "" }).await;
        assert!(matches!(err, Err(Error::Config(_))));
    }
}
