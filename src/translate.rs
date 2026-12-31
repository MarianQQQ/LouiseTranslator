use std::time::Duration;
use crate::app_state::shared_http_client;
use crate::tts::url_encode;

/// Reason why translation fell back from DeepL to Google Translate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    None,
    QuotaExceeded,
    RateLimited,
    NetworkOrAuth,
}

#[derive(Clone, Debug)]
pub struct TranslateOutcome {
    pub translated: String,
    pub detected_lang: Option<String>,
    pub engine_label: &'static str,
    pub fallback_reason: FallbackReason,
}

#[derive(Clone, Debug)]
pub enum DeepLError {
    UnsupportedLanguage,
    QuotaExceeded,
    RateLimited,
    Other(String),
}

impl std::fmt::Display for DeepLError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeepLError::UnsupportedLanguage => write!(f, "Target language not supported by DeepL"),
            DeepLError::QuotaExceeded => write!(f, "DeepL quota exceeded (HTTP 456)"),
            DeepLError::RateLimited => write!(f, "DeepL rate limit exceeded (HTTP 429)"),
            DeepLError::Other(msg) => write!(f, "{}", msg),
        }
    }
}

pub fn classify_deepl_status(status: reqwest::StatusCode, err_text: &str) -> DeepLError {
    match status.as_u16() {
        456 => DeepLError::QuotaExceeded,
        429 => DeepLError::RateLimited,
        _ => DeepLError::Other(format!("DeepL API error ({}): {}", status, err_text)),
    }
}

// Post-processing of translation: restores punctuation marks and initial letter casing
// which translation APIs occasionally drop for certain language pairs
pub fn fix_translation_punctuation(src: &str, translated: &str) -> String {
    if translated.is_empty() {
        return translated.to_string();
    }

    let src_trimmed = src.trim();
    let mut result = translated.trim().to_string();

    // 1. Restore capitalized initial letter (if original begins with uppercase)
    if let Some(first_src_char) = src_trimmed.chars().next() {
        if first_src_char.is_uppercase() {
            // Capitalize first character of translation
            let mut chars = result.chars();
            if let Some(first) = chars.next() {
                let upper: String = first.to_uppercase().collect();
                result = upper + chars.as_str();
            }
        }
    }

    // 2. Restore trailing punctuation mark
    // Take the last significant character of original text
    let src_end = src_trimmed.chars().last();
    let res_end = result.chars().last();

    let terminal_puncts = ['.', '?', '!', '…'];
    if let Some(sp) = src_end {
        if terminal_puncts.contains(&sp) {
            // If translation does not end with the same or any terminal punctuation
            if !res_end.map(|c| terminal_puncts.contains(&c)).unwrap_or(false) {
                result.push(sp);
            } else if res_end != Some(sp) {
                // Replace terminal punctuation mark with matching one (e.g. . -> ?)
                result.pop();
                result.push(sp);
            }
        }
    }

    // 3. Collapse 3+ newlines down to at most 2 (prevent excessive paragraph spacing)
    while result.contains("\n\n\n") {
        result = result.replace("\n\n\n", "\n\n");
    }

    result
}

pub fn to_deepl_target(code: &str) -> Option<&'static str> {
    match code.to_lowercase().as_str() {
        "uk" => Some("UK"),
        "en" => Some("EN-US"),
        "pl" => Some("PL"),
        "de" => Some("DE"),
        "fr" => Some("FR"),
        "es" => Some("ES"),
        "it" => Some("IT"),
        "pt" => Some("PT-PT"),
        "ru" => Some("RU"),
        "nl" => Some("NL"),
        "cs" => Some("CS"),
        "sk" => Some("SK"),
        "ro" => Some("RO"),
        "hu" => Some("HU"),
        "tr" => Some("TR"),
        "el" => Some("EL"),
        "bg" => Some("BG"),
        "sv" => Some("SV"),
        "no" | "nb" => Some("NB"),
        "da" => Some("DA"),
        "fi" => Some("FI"),
        "lt" => Some("LT"),
        "lv" => Some("LV"),
        "et" => Some("ET"),
        "ja" => Some("JA"),
        "zh" => Some("ZH"),
        "ko" => Some("KO"),
        "ar" => Some("AR"),
        "id" => Some("ID"),
        _ => None,
    }
}

pub fn to_deepl_source(code: &str) -> Option<&'static str> {
    match code.to_lowercase().as_str() {
        "uk" => Some("UK"),
        "en" => Some("EN"),
        "pl" => Some("PL"),
        "de" => Some("DE"),
        "fr" => Some("FR"),
        "es" => Some("ES"),
        "it" => Some("IT"),
        "pt" => Some("PT"),
        "ru" => Some("RU"),
        "nl" => Some("NL"),
        "cs" => Some("CS"),
        "sk" => Some("SK"),
        "ro" => Some("RO"),
        "hu" => Some("HU"),
        "tr" => Some("TR"),
        "el" => Some("EL"),
        "bg" => Some("BG"),
        "sv" => Some("SV"),
        "no" | "nb" => Some("NB"),
        "da" => Some("DA"),
        "fi" => Some("FI"),
        "lt" => Some("LT"),
        "lv" => Some("LV"),
        "et" => Some("ET"),
        "ja" => Some("JA"),
        "zh" => Some("ZH"),
        "ko" => Some("KO"),
        "ar" => Some("AR"),
        "id" => Some("ID"),
        _ => None,
    }
}

pub async fn translate_deepl(
    text: &str,
    src_lang: &str,
    dst_lang: &str,
    api_key: &str,
) -> Result<(String, Option<String>), DeepLError> {
    let target = to_deepl_target(dst_lang).ok_or(DeepLError::UnsupportedLanguage)?;
    let endpoint = if api_key.trim().ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate"
    } else {
        "https://api.deepl.com/v2/translate"
    };

    let mut body = serde_json::json!({
        "text": [text],
        "target_lang": target,
    });

    if src_lang != "auto" {
        if let Some(src) = to_deepl_source(src_lang) {
            body["source_lang"] = serde_json::json!(src);
        }
    }

    let client = shared_http_client();
    let mut attempt = 0u8;
    let res = loop {
        let resp = client
            .post(endpoint)
            .header("Authorization", format!("DeepL-Auth-Key {}", api_key.trim()))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| DeepLError::Other(e.to_string()))?;

        // Single short backoff retry on HTTP 429; HTTP 456 falls back immediately.
        if resp.status().as_u16() == 429 && attempt == 0 {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(350)).await;
            continue;
        }
        break resp;
    };

    if !res.status().is_success() {
        let status = res.status();
        let err_text = res.text().await.unwrap_or_default();
        return Err(classify_deepl_status(status, &err_text));
    }

    let json: serde_json::Value = res.json().await.map_err(|e| DeepLError::Other(e.to_string()))?;
    let trans = json.get("translations")
        .and_then(|t| t.as_array())
        .and_then(|a| a.get(0))
        .ok_or_else(|| DeepLError::Other("Invalid DeepL response format".to_string()))?;

    let translated_text = trans.get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    let detected = trans.get("detected_source_language")
        .and_then(|s| s.as_str())
        .map(|s| s.to_lowercase());

    if translated_text.is_empty() {
        Err(DeepLError::Other("DeepL returned empty text".to_string()))
    } else {
        Ok((fix_translation_punctuation(text, &translated_text), detected))
    }
}

pub fn format_num_spaces(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let mut parts = Vec::new();
    while n > 0 {
        let rem = n % 1000;
        n /= 1000;
        if n > 0 {
            parts.push(format!("{:03}", rem));
        } else {
            parts.push(format!("{}", rem));
        }
    }
    parts.reverse();
    parts.join(" ")
}

pub async fn fetch_deepl_usage(api_key: &str) -> Result<(u64, u64), String> {
    if api_key.trim().is_empty() {
        return Err("No key".to_string());
    }
    let endpoint = if api_key.trim().ends_with(":fx") {
        "https://api-free.deepl.com/v2/usage"
    } else {
        "https://api.deepl.com/v2/usage"
    };

    let res = shared_http_client()
        .get(endpoint)
        .header("Authorization", format!("DeepL-Auth-Key {}", api_key.trim()))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !res.status().is_success() {
        let status = res.status();
        let err_text = res.text().await.unwrap_or_default();
        return Err(format!("Error {}: {}", status, err_text));
    }

    let json: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    // Prefer per-key limit when DeepL Cost Control restricts this specific API key.
    let api_key_count = json.get("api_key_character_count").and_then(|v| v.as_u64());
    let api_key_limit = json.get("api_key_character_limit").and_then(|v| v.as_u64());
    if let (Some(k_count), Some(k_limit)) = (api_key_count, api_key_limit) {
        if k_limit > 0 {
            return Ok((k_count, k_limit));
        }
    }
    let count = json.get("character_count").and_then(|v| v.as_u64()).unwrap_or(0);
    let limit = json.get("character_limit").and_then(|v| v.as_u64()).unwrap_or(0);
    Ok((count, limit))
}

fn extract_google_sentences(json: &serde_json::Value) -> (String, Option<String>) {
    let mut result = String::new();
    let detected = json.get("src").and_then(|s| s.as_str()).map(|s| s.to_string());
    if let Some(sentences) = json.get("sentences").and_then(|s| s.as_array()) {
        for s in sentences {
            if let Some(trans) = s.get("trans").and_then(|t| t.as_str()) {
                result.push_str(trans);
            }
        }
    }
    (result, detected)
}

pub async fn translate_google(
    text: &str,
    src_lang: &str,
    dst_lang: &str,
) -> Result<(String, Option<String>), String> {
    let client = shared_http_client();
    let sl = url_encode(src_lang);
    let tl = url_encode(dst_lang);
    let form = [("q", text)];

    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=dict-chrome-ex&sl={}&tl={}&dt=t&dj=1",
        sl, tl
    );

    let mut primary_err: Option<String> = None;
    let mut result = String::new();
    let mut detected_src: Option<String> = None;

    match client.post(&url).form(&form).send().await {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<serde_json::Value>().await {
                Ok(json) => {
                    let (r, d) = extract_google_sentences(&json);
                    result = r;
                    detected_src = d;
                }
                Err(e) => primary_err = Some(format!("Invalid Google response: {}", e)),
            }
        }
        Ok(resp) => {
            primary_err = Some(format!("Google Translate HTTP {}", resp.status().as_u16()));
        }
        Err(e) => primary_err = Some(e.to_string()),
    }

    if result.is_empty() {
        let url_fallback = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl={}&tl={}&dt=t&dj=1",
            sl, tl
        );
        match client.post(&url_fallback).form(&form).send().await {
            Ok(resp2) if resp2.status().is_success() => {
                match resp2.json::<serde_json::Value>().await {
                    Ok(json2) => {
                        let (r2, d2) = extract_google_sentences(&json2);
                        if detected_src.is_none() {
                            detected_src = d2;
                        }
                        if !r2.is_empty() {
                            result = r2;
                        }
                    }
                    Err(e) => {
                        return Err(primary_err.unwrap_or_else(|| format!("Invalid Google response: {}", e)));
                    }
                }
            }
            Ok(resp2) => {
                return Err(primary_err.unwrap_or_else(|| format!("Google Translate HTTP {}", resp2.status().as_u16())));
            }
            Err(e) => {
                return Err(primary_err.unwrap_or_else(|| e.to_string()));
            }
        }
    }

    if result.is_empty() {
        Ok((text.to_string(), detected_src))
    } else {
        Ok((fix_translation_punctuation(text, &result), detected_src))
    }
}

/// Checks whether a language pair is natively supported by DeepL.
pub fn is_deepl_supported(src_lang: &str, dst_lang: &str) -> bool {
    let target_ok = to_deepl_target(dst_lang).is_some();
    let source_ok = src_lang == "auto" || to_deepl_source(src_lang).is_some();
    target_ok && source_ok
}

pub async fn translate_text(
    text: &str,
    src_lang: &str,
    dst_lang: &str,
    deepl_key: &str,
    use_deepl: bool,
) -> Result<TranslateOutcome, String> {
    if text.trim().is_empty() {
        let label = if use_deepl && !deepl_key.trim().is_empty() && is_deepl_supported(src_lang, dst_lang) {
            "DeepL"
        } else {
            "Google"
        };
        return Ok(TranslateOutcome {
            translated: String::new(),
            detected_lang: None,
            engine_label: label,
            fallback_reason: FallbackReason::None,
        });
    }

    if use_deepl && !deepl_key.trim().is_empty() {
        // Quietly route unsupported language pairs through Google Translate without a warning toast
        if !is_deepl_supported(src_lang, dst_lang) {
            let (trans, detected) = translate_google(text, src_lang, dst_lang).await?;
            return Ok(TranslateOutcome {
                translated: trans,
                detected_lang: detected,
                engine_label: "Google",
                fallback_reason: FallbackReason::None,
            });
        }

        match translate_deepl(text, src_lang, dst_lang, deepl_key).await {
            Ok((trans, detected)) => {
                return Ok(TranslateOutcome {
                    translated: trans,
                    detected_lang: detected,
                    engine_label: "DeepL",
                    fallback_reason: FallbackReason::None,
                });
            }
            Err(err) => {
                let reason = match err {
                    DeepLError::QuotaExceeded => FallbackReason::QuotaExceeded,
                    DeepLError::RateLimited => FallbackReason::RateLimited,
                    DeepLError::UnsupportedLanguage => FallbackReason::None,
                    DeepLError::Other(_) => FallbackReason::NetworkOrAuth,
                };
                eprintln!("[Louise] DeepL failed ({}), falling back to Google Translate", err);
                let (trans, detected) = translate_google(text, src_lang, dst_lang).await?;
                return Ok(TranslateOutcome {
                    translated: trans,
                    detected_lang: detected,
                    engine_label: "Google",
                    fallback_reason: reason,
                });
            }
        }
    }

    let (trans, detected) = translate_google(text, src_lang, dst_lang).await?;
    Ok(TranslateOutcome {
        translated: trans,
        detected_lang: detected,
        engine_label: "Google",
        fallback_reason: FallbackReason::None,
    })
}

// Auto-detection: Russian letters -> Ukrainian, Ukrainian letters -> English, general Cyrillic -> English, others -> Ukrainian
pub fn auto_detect_target_lang(text: &str) -> &'static str {
    let mut ru_specific = 0;
    let mut uk_specific = 0;
    let mut cyrillic = 0;
    let mut latin = 0;

    for c in text.chars() {
        let lower = c.to_ascii_lowercase();
        if c == 'ы' || c == 'Ы' || c == 'э' || c == 'Э' || c == 'ъ' || c == 'Ъ' || c == 'ё' || c == 'Ё' {
            ru_specific += 1;
        } else if c == 'і' || c == 'І' || c == 'ї' || c == 'Ї' || c == 'є' || c == 'Є' || c == 'ґ' || c == 'Ґ' {
            uk_specific += 1;
        } else if ('\u{0400}'..='\u{04FF}').contains(&c) {
            cyrillic += 1;
        } else if lower.is_ascii_alphabetic() {
            latin += 1;
        }
    }

    if ru_specific > 0 {
        "uk"
    } else if uk_specific > 0 {
        "en"
    } else if cyrillic > latin && cyrillic > 0 {
        "en"
    } else {
        "uk"
    }
}

pub fn get_lang_label(code: &str) -> &'static str {
    match code.to_lowercase().as_str() {
        "auto" => "Автовизначення",
        "uk"   => "Українська",
        "en"   => "Англійська",
        "pl"   => "Польська",
        "ru"   => "Російська",
        "de"   => "Німецька",
        "fr"   => "Французька",
        "es"   => "Іспанська",
        "it"   => "Італійська",
        "pt"   => "Португальська",
        "tr"   => "Турецька",
        "nl"   => "Нідерландська",
        "cs"   => "Чеська",
        "sk"   => "Словацька",
        "ro"   => "Румунська",
        "hu"   => "Угорська",
        "el"   => "Грецька",
        "bg"   => "Болгарська",
        "sv"   => "Шведська",
        "no" | "nb" => "Норвезька",
        "da"   => "Данська",
        "fi"   => "Фінська",
        "lt"   => "Литовська",
        "lv"   => "Латвійська",
        "et"   => "Естонська",
        "ja"   => "Японська",
        "zh" | "zh-cn" | "zh-tw" => "Китайська",
        "ko"   => "Корейська",
        "ar"   => "Арабська",
        "he" | "iw" => "Іврит",
        "hi"   => "Гінді",
        // Extended world languages recognizable by detection
        "id"   => "Індонезійська",
        "vi"   => "В'єтнамська",
        "th"   => "Тайська",
        "ms"   => "Малайська",
        "fa"   => "Перська",
        "ur"   => "Урду",
        "bn"   => "Бенгальська",
        "ta"   => "Тамільська",
        "te"   => "Телугу",
        "ka"   => "Грузинська",
        "hy"   => "Вірменська",
        "az"   => "Азербайджанська",
        "kk"   => "Казахська",
        "uz"   => "Узбецька",
        "la"   => "Латина",
        "so"   => "Сомалійська",
        "sw"   => "Суахілі",
        "sq"   => "Албанська",
        "hr"   => "Хорватська",
        "sr"   => "Сербська",
        "bs"   => "Боснійська",
        "mk"   => "Македонська",
        "sl"   => "Словенська",
        "is"   => "Ісландська",
        "ga"   => "Ірландська",
        "af"   => "Африкаанс",
        _      => "",
    }
}

pub fn get_lang_label_en(code: &str) -> &'static str {
    match code.to_lowercase().as_str() {
        "auto" => "Auto-detect",
        "uk"   => "Ukrainian",
        "en"   => "English",
        "pl"   => "Polish",
        "ru"   => "Russian",
        "de"   => "German",
        "fr"   => "French",
        "es"   => "Spanish",
        "it"   => "Italian",
        "pt"   => "Portuguese",
        "tr"   => "Turkish",
        "nl"   => "Dutch",
        "cs"   => "Czech",
        "sk"   => "Slovak",
        "ro"   => "Romanian",
        "hu"   => "Hungarian",
        "el"   => "Greek",
        "bg"   => "Bulgarian",
        "sv"   => "Swedish",
        "no" | "nb" => "Norwegian",
        "da"   => "Danish",
        "fi"   => "Finnish",
        "lt"   => "Lithuanian",
        "lv"   => "Latvian",
        "et"   => "Estonian",
        "ja"   => "Japanese",
        "zh" | "zh-cn" | "zh-tw" => "Chinese",
        "ko"   => "Korean",
        "ar"   => "Arabic",
        "he" | "iw" => "Hebrew",
        "hi"   => "Hindi",
        // Extended world languages recognizable by detection
        "id"   => "Indonesian",
        "vi"   => "Vietnamese",
        "th"   => "Thai",
        "ms"   => "Malay",
        "fa"   => "Persian",
        "ur"   => "Urdu",
        "bn"   => "Bengali",
        "ta"   => "Tamil",
        "te"   => "Telugu",
        "ka"   => "Georgian",
        "hy"   => "Armenian",
        "az"   => "Azerbaijani",
        "kk"   => "Kazakh",
        "uz"   => "Uzbek",
        "la"   => "Latin",
        "so"   => "Somali",
        "sw"   => "Swahili",
        "sq"   => "Albanian",
        "hr"   => "Croatian",
        "sr"   => "Serbian",
        "bs"   => "Bosnian",
        "mk"   => "Macedonian",
        "sl"   => "Slovenian",
        "is"   => "Icelandic",
        "ga"   => "Irish",
        "af"   => "Afrikaans",
        _      => "",
    }
}

// Returns localized language name based on active UI language
pub fn get_lang_label_for(code: &str, ui_lang: &str) -> &'static str {
    let lbl = if ui_lang == "en" { get_lang_label_en(code) } else { get_lang_label(code) };
    if lbl.is_empty() {
        if ui_lang == "en" { "Language" } else { "Мова" }
    } else {
        lbl
    }
}
