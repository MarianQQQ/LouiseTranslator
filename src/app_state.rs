use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Canonical ordered list of all 30 supported translator languages (excluding `"auto"`).
pub const SUPPORTED_LANG_CODES: &[&str] = &[
    "uk", "en", "pl", "ru", "de", "fr", "es", "it", "pt", "nl",
    "cs", "sk", "ro", "hu", "tr", "el", "bg", "sv", "no", "da",
    "fi", "lt", "lv", "et", "ja", "zh", "ko", "ar", "he", "hi",
];

/// Curated UI & editor fonts (all verified for full Ukrainian Cyrillic coverage).
/// Geist, Inter, Geist Mono, and JetBrains Mono are embedded; the rest ship with Windows 10/11.
pub const SUPPORTED_FONTS: &[&str] = &[
    "Inter",
    "Geist",
    "Segoe UI",
    "Bahnschrift",
    "Tahoma",
    "Verdana",
    "Calibri",
    "Geist Mono",
    "JetBrains Mono",
    "Consolas",
];

pub fn normalize_font_family(name: &str) -> &'static str {
    SUPPORTED_FONTS
        .iter()
        .copied()
        .find(|f| f.eq_ignore_ascii_case(name.trim()))
        .unwrap_or("Inter")
}

pub fn is_mono_font(name: &str) -> bool {
    matches!(normalize_font_family(name), "Geist Mono" | "JetBrains Mono" | "Consolas")
}

/// Shared connection-pooled HTTP client reused across translation, quota, and TTS requests.
static SHARED_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(60))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
        .build()
        .expect("reqwest shared client")
});

pub fn shared_http_client() -> &'static reqwest::Client {
    &SHARED_HTTP_CLIENT
}

pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Coordinates translation request ordering across typing debounce and Alt+C / Alt+S triggers
/// so stale in-flight requests can never overwrite newer translations.
#[derive(Default)]
pub struct RequestSeq {
    counter: AtomicU64,
}

impl RequestSeq {
    pub fn next(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_latest(&self, seq: u64) -> bool {
        self.counter.load(Ordering::SeqCst) == seq
    }

    pub fn cancel_pending(&self) {
        self.counter.fetch_add(1, Ordering::SeqCst);
    }
}

/// Snapshot stored when the user clears the editor so Undo can restore it.
#[derive(Clone, Debug, Default)]
pub struct ClearedSnapshot {
    pub src_text: String,
    pub dst_text: String,
    pub detected_lang_label: String,
    pub detected_src_code: String,
}

#[derive(Default)]
pub struct UndoClearStore {
    inner: Mutex<Option<ClearedSnapshot>>,
}

impl UndoClearStore {
    pub fn save(&self, snap: ClearedSnapshot) {
        if !snap.src_text.trim().is_empty() || !snap.dst_text.trim().is_empty() {
            if let Ok(mut guard) = self.inner.lock() {
                *guard = Some(snap);
            }
        }
    }

    pub fn take(&self) -> Option<ClearedSnapshot> {
        self.inner.lock().ok().and_then(|mut g| g.take())
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }
}
