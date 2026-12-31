#![windows_subsystem = "windows"]

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arboard::Clipboard;
use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager};
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    Icon, MouseButton, TrayIconBuilder, TrayIconEvent,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError, WIN32_ERROR};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

mod app_state;
pub use app_state::*;
mod config;
pub use config::AppConfig;
mod translate;
pub use translate::*;
mod hotkeys;
pub use hotkeys::*;
mod win32;
pub use win32::*;
mod ocr;
pub use ocr::*;
mod snipping;
pub use snipping::*;
mod tts;
pub use tts::*;

/// Holds UI-thread Slint timers so toasts / copy-morph never spawn OS threads.
#[derive(Default)]
struct UiTimers {
    toast_timer: Timer,
    copy_timer: Timer,
}

fn build_lang_model(ui_lang: &str) -> ModelRc<LangEntry> {
    let entries: Vec<LangEntry> = SUPPORTED_LANG_CODES
        .iter()
        .map(|code| LangEntry {
            code: (*code).into(),
            name: get_lang_label_for(code, ui_lang).into(),
        })
        .collect();
    ModelRc::new(VecModel::from(entries))
}

fn show_toast_on_ui(
    app: &AppWindow,
    timers: &Rc<RefCell<UiTimers>>,
    msg: String,
    toast_type: &str,
    duration_ms: u64,
) {
    app.set_toast_text(msg.clone().into());
    app.set_toast_type(toast_type.into());
    app.set_show_toast(true);

    if duration_ms > 0 {
        let app_weak = app.as_weak();
        let expected_msg = msg;
        timers.borrow().toast_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(duration_ms),
            move || {
                if let Some(app) = app_weak.upgrade() {
                    if app.get_toast_text().as_str() == expected_msg.as_str() {
                        app.set_show_toast(false);
                    }
                }
            },
        );
    }
}

/// Sends a toast from any thread; uses a Slint-scheduled timer on the event loop thread.
fn send_toast_from_any_thread(
    app_weak: slint::Weak<AppWindow>,
    msg: String,
    toast_type: &'static str,
    duration_ms: u64,
) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = app_weak.upgrade() {
            app.set_toast_text(msg.clone().into());
            app.set_toast_type(toast_type.into());
            app.set_show_toast(true);
            if duration_ms > 0 {
                let expected = msg;
                let w = app.as_weak();
                let t = Timer::default();
                let slot = Rc::new(RefCell::new(Some(t)));
                let slot_cb = slot.clone();
                slot.borrow().as_ref().unwrap().start(
                    TimerMode::SingleShot,
                    Duration::from_millis(duration_ms),
                    move || {
                        if let Some(a) = w.upgrade() {
                            if a.get_toast_text().as_str() == expected.as_str() {
                                a.set_show_toast(false);
                            }
                        }
                        let _ = slot_cb.borrow_mut().take();
                    },
                );
            }
        }
    });
}

fn trigger_copied_feedback(app: &AppWindow, timers: &Rc<RefCell<UiTimers>>) {
    app.set_copied_feedback(true);
    let app_weak = app.as_weak();
    timers.borrow().copy_timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(1400),
        move || {
            if let Some(a) = app_weak.upgrade() {
                a.set_copied_feedback(false);
            }
        },
    );
}

fn apply_ui_font(app: &AppWindow, family: &str) {
    let normalized = normalize_font_family(family);
    let mono = if is_mono_font(normalized) { normalized } else { "Geist Mono" };
    app.set_ui_font(normalized.into());
    app.global::<Type>().set_font(normalized.into());
    app.global::<Type>().set_font_mono(mono.into());
}

fn update_active_engine_badge(app: &AppWindow) {
    let use_deepl = app.get_use_deepl();
    let deepl_key = app.get_deepl_key().to_string();
    let src = app.get_src_lang().to_string();
    let dst = app.get_dst_lang().to_string();
    let badge = if use_deepl && !deepl_key.trim().is_empty() && is_deepl_supported(&src, &dst) {
        "DeepL"
    } else {
        "Google"
    };
    app.set_engine_label(badge.into());
}

fn apply_priority_langs(app: &AppWindow, langs: &[String]) {
    let get = |i: usize| langs.get(i).map(|s| s.as_str()).unwrap_or("").into();
    app.set_prio1(get(0));
    app.set_prio2(get(1));
    app.set_prio3(get(2));
    app.set_prio4(get(3));
    app.set_prio5(get(4));
    app.set_prio6(get(5));
    app.set_priority_count(langs.len().min(6) as i32);
}

fn format_shortcut_failed_msg(failed: &[String], ui_lang: &str) -> String {
    if ui_lang == "en" {
        format!(
            "Shortcut {} is occupied by another app. Change it in Settings.",
            failed.join(", ")
        )
    } else {
        format!(
            "Гарячу клавішу {} зайнято іншою програмою. Змініть її у Налаштуваннях.",
            failed.join(", ")
        )
    }
}

fn format_action_name(action: &str, ui_lang: &str) -> &'static str {
    match (action, ui_lang == "en") {
        ("translate", true) => "Translate selection",
        ("translate", false) => "Переклад виділеного",
        ("window", true) => "Open / hide window",
        ("window", false) => "Відкриття вікна",
        ("ocr", true) => "Screen OCR",
        ("ocr", false) => "OCR з екрана",
        (_, true) => "another action",
        (_, false) => "іншої дії",
    }
}

fn sync_and_notify_hotkeys(
    mgr: &GlobalHotKeyManager,
    reg: &mut Vec<HotKey>,
    cfg: &AppConfig,
    app_weak: slint::Weak<AppWindow>,
) {
    let failed = sync_registered_hotkeys(mgr, reg, cfg);
    if !failed.is_empty() {
        let msg = format_shortcut_failed_msg(&failed, &cfg.ui_lang);
        send_toast_from_any_thread(app_weak, msg, "warning", 6500);
    }
}

fn reset_recording_ui_and_hotkeys(
    app: &AppWindow,
    config: &Arc<Mutex<AppConfig>>,
    hotkey_manager: &Arc<Mutex<GlobalHotKeyManager>>,
    registered_keys: &Arc<Mutex<Vec<HotKey>>>,
) {
    let was_recording = IS_RECORDING_SHORTCUT.swap(false, Ordering::Relaxed)
        || app.get_is_recording_translate()
        || app.get_is_recording_window()
        || app.get_is_recording_ocr();
    app.set_is_recording_translate(false);
    app.set_is_recording_window(false);
    app.set_is_recording_ocr(false);
    app.set_live_recording_text("".into());
    app.set_pending_combo("".into());
    if was_recording {
        let mgr = hotkey_manager.lock().unwrap();
        let mut reg = registered_keys.lock().unwrap();
        let cfg = config.lock().unwrap();
        sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, app.as_weak());
    }
}

/// Fetches DeepL account quota and updates the UI (reads live values from `/v2/usage`).
fn update_deepl_quota_display(
    app_weak: slint::Weak<AppWindow>,
    quota_seq: Arc<RequestSeq>,
    api_key: String,
) {
    let seq = quota_seq.next();
    if api_key.trim().is_empty() {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = app_weak.upgrade() {
                if quota_seq.is_latest(seq) {
                    app.set_deepl_quota_text("".into());
                    app.set_deepl_quota_percent(1.0);
                    app.set_deepl_quota_loading(false);
                }
            }
        });
        return;
    }

    let w_load = app_weak.clone();
    let seq_load = quota_seq.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = w_load.upgrade() {
            if seq_load.is_latest(seq) {
                app.set_deepl_quota_loading(true);
            }
        }
    });

    tokio::spawn(async move {
        let res = fetch_deepl_usage(&api_key).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = app_weak.upgrade() {
                if !quota_seq.is_latest(seq) {
                    return;
                }
                app.set_deepl_quota_loading(false);
                match res {
                    Ok((count, limit)) => {
                        let remaining = limit.saturating_sub(count);
                        let frac = if limit > 0 {
                            (remaining as f32) / (limit as f32)
                        } else {
                            0.0
                        };
                        let percent = frac * 100.0;
                        let text = format!(
                            "{} / {} ({:.1}%)",
                            format_num_spaces(remaining),
                            format_num_spaces(limit),
                            percent
                        );
                        app.set_deepl_quota_text(text.into());
                        app.set_deepl_quota_percent(frac);
                    }
                    Err(_) => {
                        let err_msg = if app.get_ui_lang() == "en" {
                            "Unavailable"
                        } else {
                            "Недоступно"
                        };
                        app.set_deepl_quota_text(err_msg.into());
                    }
                }
            }
        });
    });
}

fn format_fallback_toast(reason: FallbackReason, is_en: bool) -> String {
    match (reason, is_en) {
        (FallbackReason::QuotaExceeded, true) => {
            "DeepL quota exceeded — switched to Google Translate".to_string()
        }
        (FallbackReason::QuotaExceeded, false) => {
            "Ліміт DeepL вичерпано — перекладено через Google".to_string()
        }
        (FallbackReason::RateLimited, true) => {
            "DeepL rate limit reached — switched to Google Translate".to_string()
        }
        (FallbackReason::RateLimited, false) => {
            "DeepL тимчасово обмежує запити — перекладено через Google".to_string()
        }
        (_, true) => "DeepL unavailable — switched to Google Translate".to_string(),
        (_, false) => "DeepL недоступний — перекладено через Google".to_string(),
    }
}

/// Shared async translation executor used by typing (400ms debounce) and instant Alt+C / Alt+S triggers.
fn spawn_translation_request(
    app_weak: slint::Weak<AppWindow>,
    req_seq: Arc<RequestSeq>,
    quota_seq: Arc<RequestSeq>,
    text: String,
    s_lang: String,
    t_lang: String,
    deepl_key: String,
    use_deepl: bool,
    debounce_ms: u64,
) {
    let current_seq = req_seq.next();

    tokio::spawn(async move {
        if debounce_ms > 0 {
            tokio::time::sleep(Duration::from_millis(debounce_ms)).await;
            if !req_seq.is_latest(current_seq) {
                return;
            }
        }

        let res = translate_text(&text, &s_lang, &t_lang, &deepl_key, use_deepl).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if app.get_src_text().trim().is_empty() {
                app.set_dst_text("".into());
                app.set_is_loading(false);
                return;
            }
            if !req_seq.is_latest(current_seq) {
                return;
            }
            app.set_is_loading(false);
            let is_en = app.get_ui_lang() == "en";

            match res {
                Ok(outcome) => {
                    app.set_dst_text(outcome.translated.clone().into());
                    app.set_engine_label(outcome.engine_label.into());

                    if outcome.fallback_reason != FallbackReason::None {
                        let msg = format_fallback_toast(outcome.fallback_reason, is_en);
                        send_toast_from_any_thread(app_weak.clone(), msg, "warning", 3800);
                    }

                    if s_lang == "auto" {
                        if let Some(detected) = outcome.detected_lang {
                            app.set_detected_src_lang_code(detected.clone().into());
                            let label = get_lang_label_for(&detected, &app.get_ui_lang());
                            app.set_detected_lang_label(label.into());
                        }
                    } else {
                        app.set_detected_src_lang_code(s_lang.clone().into());
                    }

                    if app.get_auto_copy() && !outcome.translated.is_empty() {
                        if let Ok(mut clip) = Clipboard::new() {
                            let _ = clip.set_text(outcome.translated);
                            app.set_copied_feedback(true);
                            let w_copy = app.as_weak();
                            let t = Timer::default();
                            let slot = Rc::new(RefCell::new(Some(t)));
                            let slot_cb = slot.clone();
                            slot.borrow().as_ref().unwrap().start(
                                TimerMode::SingleShot,
                                Duration::from_millis(1400),
                                move || {
                                    if let Some(a) = w_copy.upgrade() {
                                        a.set_copied_feedback(false);
                                    }
                                    let _ = slot_cb.borrow_mut().take();
                                },
                            );
                        }
                    }

                    if outcome.fallback_reason == FallbackReason::None
                        && use_deepl
                        && !deepl_key.trim().is_empty()
                    {
                        update_deepl_quota_display(app_weak.clone(), quota_seq, deepl_key);
                    }
                }
                Err(err) => {
                    let msg = if is_en {
                        format!("Error: {}", err)
                    } else {
                        format!("Помилка: {}", err)
                    };
                    app.set_dst_text(msg.into());
                }
            }
        });
    });
}

fn present_and_translate_text(
    app_weak: slint::Weak<AppWindow>,
    req_seq: Arc<RequestSeq>,
    quota_seq: Arc<RequestSeq>,
    undo_store: Arc<UndoClearStore>,
    captured_text: String,
) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let text = captured_text;
        undo_store.clear();
        app.set_can_undo_clear(false);
        app.set_src_text(text.clone().into());

        let cur_src = app.get_src_lang().to_string();
        let is_en = app.get_ui_lang() == "en";
        let target_lang = if cur_src == "auto" {
            let detected = auto_detect_target_lang(&text);
            app.set_dst_lang(detected.into());
            app.set_dst_lang_label(get_lang_label_for(detected, &app.get_ui_lang()).into());
            let detected_src = if detected == "en" {
                if is_en { "Cyrillic" } else { "Кирилиця" }
            } else if is_en {
                "Latin"
            } else {
                "Латиниця"
            };
            app.set_detected_lang_label(detected_src.into());
            detected.to_string()
        } else {
            app.set_detected_lang_label("".into());
            app.get_dst_lang().to_string()
        };

        update_active_engine_badge(&app);
        app.set_show_settings(false);
        app.set_show_help(false);
        app.set_show_ctx_menu(false);
        app.set_show_src_picker(false);
        app.set_show_dst_picker(false);
        show_app_window_at_cursor(app.window());
        app.invoke_focus_input();

        if !text.trim().is_empty() {
            app.set_is_loading(true);
            let deepl_key = app.get_deepl_key().to_string();
            let use_deepl = app.get_use_deepl();
            spawn_translation_request(
                app.as_weak(),
                req_seq,
                quota_seq,
                text,
                cur_src,
                target_lang,
                deepl_key,
                use_deepl,
                0, // instant translation — also cancels any stale typing debounce!
            );
        } else {
            req_seq.cancel_pending();
            app.set_dst_text("".into());
            app.set_detected_lang_label("".into());
            app.set_detected_src_lang_code("".into());
            app.set_is_loading(false);
        }
    });
}

fn trigger_screen_ocr(
    app_weak: slint::Weak<AppWindow>,
    req_seq: Arc<RequestSeq>,
    quota_seq: Arc<RequestSeq>,
    undo_store: Arc<UndoClearStore>,
) {
    if is_snipping_active() {
        return;
    }

    let was_shown = is_window_shown();

    let _ = slint::invoke_from_event_loop(move || {
        let mut pref_lang = "auto".to_string();
        let mut ui_lang = "uk".to_string();
        let mut prev_pos: Option<(i32, i32)> = None;

        if let Some(app) = app_weak.upgrade() {
            pref_lang = app.get_src_lang().to_string();
            ui_lang = app.get_ui_lang().to_string();
            if was_shown {
                prev_pos = Some(hide_app_window_for_snip(app.window()));
            }
        }

        let app_weak_bg = app_weak.clone();
        std::thread::spawn(move || {
            if was_shown {
                std::thread::sleep(Duration::from_millis(50));
            }

            let snip_res = run_snipping_overlay();
            let is_en = ui_lang == "en";

            match snip_res {
                Ok(Some(snip)) => {
                    match recognize_bgra_pixels(&snip.bgra, snip.width, snip.height, Some(&pref_lang)) {
                        Ok(recognized) => {
                            let cleaned = recognized.trim().to_string();
                            if !cleaned.is_empty() {
                                present_and_translate_text(
                                    app_weak_bg,
                                    req_seq,
                                    quota_seq,
                                    undo_store,
                                    cleaned,
                                );
                            } else {
                                let app_w = app_weak_bg.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(app) = app_w.upgrade() {
                                        show_app_window_at(app.window(), prev_pos);
                                    }
                                });
                                let msg = if is_en {
                                    "No text detected in the selected area".to_string()
                                } else {
                                    "На виділеній ділянці текст не знайдено".to_string()
                                };
                                send_toast_from_any_thread(app_weak_bg, msg, "warning", 3500);
                            }
                        }
                        Err(err) => {
                            let app_w = app_weak_bg.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = app_w.upgrade() {
                                    show_app_window_at(app.window(), prev_pos);
                                }
                            });
                            let msg = if is_en {
                                format!("OCR error: {}", err)
                            } else {
                                format!("Помилка OCR: {}", err)
                            };
                            send_toast_from_any_thread(app_weak_bg, msg, "error", 4000);
                        }
                    }
                }
                Ok(None) => {
                    if was_shown {
                        let app_w = app_weak_bg.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = app_w.upgrade() {
                                show_app_window_at(app.window(), prev_pos);
                                app.invoke_focus_input();
                            }
                        });
                    }
                }
                Err(err) => {
                    let msg = if is_en {
                        format!("Screen capture failed: {}", err)
                    } else {
                        format!("Не вдалося захопити екран: {}", err)
                    };
                    send_toast_from_any_thread(app_weak_bg, msg, "error", 4000);
                }
            }
        });
    });
}

#[tokio::main]
async fn main() {
    std::panic::set_hook(Box::new(|info| {
        let panic_path = AppConfig::log_path("panic.log");
        let msg = format!(
            "PANIC occurred: {}\nLocation: {:?}\nPayload: {:?}",
            info,
            info.location(),
            info.payload()
        );
        let _ = std::fs::write(panic_path, msg);
    }));

    let log_path = AppConfig::log_path("startup.log");
    let _ = std::fs::remove_file(&log_path);
    let log = |s: &str| {
        AppConfig::append_bounded_log("startup.log", s, 64 * 1024);
    };
    log("=== Louise Translator Starting ===");
    if let Err(e) = run_app(&log).await {
        log(&format!("FATAL ERROR: {:?}", e));
    } else {
        log("Application exited normally.");
    }
}

async fn run_app(log: &impl Fn(&str)) -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // 0. Single instance protection
    unsafe { SetLastError(WIN32_ERROR(0)) };
    let mutex_name: Vec<u16> = "Local\\LouiseTranslator_SingleInstance_Mutex\0"
        .encode_utf16()
        .collect();
    let _single_mutex = match unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) } {
        Ok(handle) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                log("Another instance is already running. Exiting.");
                unsafe {
                    let win_name: Vec<u16> = "Louise Translator\0".encode_utf16().collect();
                    if let Ok(existing_hwnd) = FindWindowW(None, PCWSTR(win_name.as_ptr())) {
                        if !existing_hwnd.0.is_null() {
                            let _ = ShowWindow(existing_hwnd, SW_RESTORE);
                            let _ = SetForegroundWindow(existing_hwnd);
                        }
                    }
                }
                std::process::exit(0);
            }
            Some(handle)
        }
        Err(_) => None,
    };

    let initial_config = AppConfig::load();
    let popup_mode = initial_config.popup_mode;
    POPUP_MODE.store(popup_mode, Ordering::Relaxed);
    ALWAYS_ON_TOP.store(initial_config.always_on_top, Ordering::Relaxed);

    let owner = if popup_mode {
        let hwnd = get_or_create_hidden_owner();
        if !hwnd.0.is_null() {
            Some(hwnd.0 as isize)
        } else {
            None
        }
    } else {
        None
    };

    let sel_res = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(move |attrs| match owner {
            Some(owner_hwnd) => attrs.with_owner_window(owner_hwnd).with_skip_taskbar(true),
            None => attrs,
        })
        .select();
    log(&format!("BackendSelector select result: {:?}", sel_res));

    MAIN_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    let app = AppWindow::new()?;
    cache_hwnd_from_window(app.window());

    let ui_timers = Rc::new(RefCell::new(UiTimers::default()));
    let prev_window: Arc<Mutex<Option<isize>>> = Arc::new(Mutex::new(None));
    let config: Arc<Mutex<AppConfig>> = Arc::new(Mutex::new(initial_config));
    let drag_state: Arc<Mutex<Option<(i32, i32, i32, i32)>>> = Arc::new(Mutex::new(None));
    let req_seq: Arc<RequestSeq> = Arc::new(RequestSeq::default());
    let quota_seq: Arc<RequestSeq> = Arc::new(RequestSeq::default());
    let key_save_seq: Arc<RequestSeq> = Arc::new(RequestSeq::default());
    let undo_store: Arc<UndoClearStore> = Arc::new(UndoClearStore::default());

    app.set_app_version(app_version().into());

    // Load saved user configuration
    {
        let cfg = config.lock().unwrap();
        apply_window_styles(cfg.popup_mode, cfg.always_on_top);
        app.set_popup_mode(cfg.popup_mode);
        app.set_pin_on_top(cfg.always_on_top);
        app.set_auto_copy(cfg.auto_copy);
        app.set_close_on_paste(cfg.close_on_paste);
        app.set_src_lang(cfg.src_lang.clone().into());
        app.set_dst_lang(cfg.dst_lang.clone().into());
        app.set_ui_lang(cfg.ui_lang.clone().into());
        apply_ui_font(&app, &cfg.ui_font);
        app.set_languages(build_lang_model(&cfg.ui_lang));
        app.set_src_lang_label(get_lang_label_for(&cfg.src_lang, &cfg.ui_lang).into());
        app.set_dst_lang_label(get_lang_label_for(&cfg.dst_lang, &cfg.ui_lang).into());

        let has_custom_tr = !cfg.custom_translate_shortcut.trim().is_empty();
        let has_custom_win = !cfg.custom_window_shortcut.trim().is_empty();
        let has_custom_ocr = !cfg.custom_ocr_shortcut.trim().is_empty();
        app.set_enable_alt_c(cfg.enable_alt_c && !has_custom_tr);
        app.set_enable_alt_x(cfg.enable_alt_x && !has_custom_win);
        app.set_enable_alt_s(cfg.enable_alt_s && !has_custom_ocr);
        app.set_custom_translate_shortcut(cfg.custom_translate_shortcut.clone().into());
        app.set_enable_custom_translate(has_custom_tr);
        app.set_custom_window_shortcut(cfg.custom_window_shortcut.clone().into());
        app.set_enable_custom_window(has_custom_win);
        app.set_custom_ocr_shortcut(cfg.custom_ocr_shortcut.clone().into());
        app.set_enable_custom_ocr(has_custom_ocr);

        app.set_autostart(is_autostart_enabled() || cfg.autostart);
        app.set_use_deepl(cfg.use_deepl);
        app.set_deepl_key(cfg.deepl_key.clone().into());
        app.set_use_edge_tts(cfg.use_edge_tts);
        update_active_engine_badge(&app);
        apply_priority_langs(&app, &cfg.priority_langs);
        if cfg.use_deepl && !cfg.deepl_key.trim().is_empty() {
            update_deepl_quota_display(app.as_weak(), quota_seq.clone(), cfg.deepl_key.clone());
        }
    }

    // 1. System tray using event handlers (zero busy-polling, zero Box::leak!)
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf()));
    let ico_path = exe_dir.map(|d| d.join("app_icon.ico"));
    let tray_icon = Icon::from_resource(1, Some((32, 32)))
        .or_else(|_| {
            ico_path
                .as_ref()
                .map(|p| Icon::from_path(p, Some((32, 32))))
                .unwrap_or_else(|| Icon::from_path("app_icon.ico", Some((32, 32))))
        })
        .or_else(|_| Icon::from_path("app_icon.ico", Some((32, 32))))
        .or_else(|_| {
            let icon_rgba = include_bytes!("../ui/icon_32.rgba");
            Icon::from_rgba(icon_rgba.to_vec(), 32, 32)
        })
        .expect("valid icon");

    let is_en = config.lock().unwrap().ui_lang == "en";
    let tray_menu = Menu::new();
    let show_item = MenuItem::new(
        if is_en { "Open Louise Translator" } else { "Відкрити Louise Translator" },
        true,
        None,
    );
    let settings_item = MenuItem::new(
        if is_en { "Settings" } else { "Налаштування" },
        true,
        None,
    );
    let quit_item = MenuItem::new(if is_en { "Exit" } else { "Вихід" }, true, None);
    let _ = tray_menu.append_items(&[&show_item, &settings_item, &quit_item]);

    let show_id = show_item.id().clone();
    let settings_id = settings_item.id().clone();
    let quit_id = quit_item.id().clone();

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_menu_on_left_click(false)
        .with_tooltip("Louise Translator")
        .with_icon(tray_icon)
        .build()?;
    let _ = _tray.set_visible(true);

    {
        let app_weak_click = app.as_weak();
        let last_click = Mutex::new(std::time::Instant::now() - Duration::from_secs(10));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, .. } = event {
                let mut prev = last_click.lock().unwrap();
                let now = std::time::Instant::now();
                if now.duration_since(*prev) < Duration::from_millis(200) {
                    return;
                }
                *prev = now;
                let w = app_weak_click.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w.upgrade() {
                        show_app_window_at_cursor(app.window());
                        app.set_show_settings(false);
                        app.set_show_help(false);
                        app.invoke_focus_input();
                    }
                });
            }
        }));
    }

    {
        let app_weak_menu = app.as_weak();
        let quota_seq_menu = quota_seq.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == show_id {
                let w = app_weak_menu.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w.upgrade() {
                        show_app_window_at_cursor(app.window());
                        app.set_show_settings(false);
                        app.set_show_help(false);
                        app.invoke_focus_input();
                    }
                });
            } else if event.id == settings_id {
                let w = app_weak_menu.clone();
                let q = quota_seq_menu.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w.upgrade() {
                        show_app_window_at_cursor(app.window());
                        app.set_show_help(false);
                        app.set_show_settings(true);
                        let key = app.get_deepl_key().to_string();
                        if !key.trim().is_empty() {
                            update_deepl_quota_display(w, q, key);
                        }
                    }
                });
            } else if event.id == quit_id {
                let _ = slint::quit_event_loop();
            }
        }));
    }

    // 2. Global hotkey registration
    let hotkey_manager = Arc::new(Mutex::new(GlobalHotKeyManager::new()?));
    let registered_keys: Arc<Mutex<Vec<HotKey>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let mgr = hotkey_manager.lock().unwrap();
        let mut reg = registered_keys.lock().unwrap();
        let cfg = config.lock().unwrap();
        sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, app.as_weak());
    }

    // 3. Background global hotkey listener
    {
        let app_weak = app.as_weak();
        let prev_window_clone = prev_window.clone();
        let req_seq_hk = req_seq.clone();
        let quota_seq_hk = quota_seq.clone();
        let undo_store_hk = undo_store.clone();
        std::thread::spawn(move || {
            let receiver = GlobalHotKeyEvent::receiver();
            while let Ok(event) = receiver.recv() {
                if IS_RECORDING_SHORTCUT.load(Ordering::Relaxed) {
                    continue;
                }
                if event.state != global_hotkey::HotKeyState::Pressed {
                    continue;
                }
                let current_fg = unsafe { GetForegroundWindow() };
                *prev_window_clone.lock().unwrap() = Some(current_fg.0 as isize);

                let alt_s_id = ALT_S_ID.load(Ordering::Relaxed);
                let custom_ocr_id = CUSTOM_OCR_ID.load(Ordering::Relaxed);
                if (alt_s_id != 0 && event.id == alt_s_id) || (custom_ocr_id != 0 && event.id == custom_ocr_id) {
                    send_cancel_alt_menu();
                    trigger_screen_ocr(
                        app_weak.clone(),
                        req_seq_hk.clone(),
                        quota_seq_hk.clone(),
                        undo_store_hk.clone(),
                    );
                    continue;
                }

                let alt_x_id = ALT_X_ID.load(Ordering::Relaxed);
                let custom_win_id = CUSTOM_WINDOW_ID.load(Ordering::Relaxed);
                if (alt_x_id != 0 && event.id == alt_x_id) || (custom_win_id != 0 && event.id == custom_win_id) {
                    send_cancel_alt_menu();
                    let is_shown = is_window_shown();
                    let app_w = app_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = app_w.upgrade() {
                            if is_shown {
                                hide_app_window(app.window());
                            } else {
                                app.set_show_settings(false);
                                app.set_show_help(false);
                                if app.get_src_text().trim().is_empty() {
                                    app.set_dst_text("".into());
                                    app.set_detected_lang_label("".into());
                                    app.set_is_loading(false);
                                }
                                show_app_window_at_cursor(app.window());
                                app.invoke_focus_input();
                            }
                        }
                    });
                    if !is_shown {
                        let app_w_delay = app_weak.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(50));
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = app_w_delay.upgrade() {
                                    app.invoke_focus_input();
                                }
                            });
                        });
                    }
                    continue;
                }

                let captured = capture_selected_text();
                if captured.trim().is_empty() {
                    continue;
                }
                present_and_translate_text(
                    app_weak.clone(),
                    req_seq_hk.clone(),
                    quota_seq_hk.clone(),
                    undo_store_hk.clone(),
                    captured,
                );
            }
        });
    }

    // OCR button & toggle
    {
        let w = app.as_weak();
        let r = req_seq.clone();
        let q = quota_seq.clone();
        let u = undo_store.clone();
        app.on_ocr_requested(move || trigger_screen_ocr(w.clone(), r.clone(), q.clone(), u.clone()));
    }
    {
        let config_clone = config.clone();
        let hotkey_mgr_clone = hotkey_manager.clone();
        let reg_keys_clone = registered_keys.clone();
        let w = app.as_weak();
        app.on_ocr_shortcut_toggled(move |enabled| {
            let mut cfg = config_clone.lock().unwrap();
            cfg.enable_alt_s = enabled;
            if enabled {
                cfg.enable_custom_ocr = false;
                cfg.custom_ocr_shortcut.clear();
            }
            cfg.save();
            let mgr = hotkey_mgr_clone.lock().unwrap();
            let mut reg = reg_keys_clone.lock().unwrap();
            sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, w.clone());
        });
    }

    // Translate handler (400ms typing debounce using unified RequestSeq)
    {
        let w = app.as_weak();
        let req_seq_tr = req_seq.clone();
        let quota_seq_tr = quota_seq.clone();
        app.on_translate_requested(move || {
            let Some(app) = w.upgrade() else {
                return;
            };
            let text = app.get_src_text().to_string();
            if text.trim().is_empty() {
                req_seq_tr.cancel_pending();
                app.set_dst_text("".into());
                app.set_detected_lang_label("".into());
                app.set_detected_src_lang_code("".into());
                app.set_is_loading(false);
                return;
            }
            let s_lang = app.get_src_lang().to_string();
            let t_lang = app.get_dst_lang().to_string();
            let deepl_key = app.get_deepl_key().to_string();
            let use_deepl = app.get_use_deepl();
            app.set_is_loading(true);
            spawn_translation_request(
                app.as_weak(),
                req_seq_tr.clone(),
                quota_seq_tr.clone(),
                text,
                s_lang,
                t_lang,
                deepl_key,
                use_deepl,
                400,
            );
        });
    }

    // Shortcut handlers (with conflict detection and zero writes to legacy custom_shortcut)
    {
        let config_clone = config.clone();
        let hotkey_mgr_clone = hotkey_manager.clone();
        let reg_keys_clone = registered_keys.clone();
        let w = app.as_weak();
        app.on_shortcuts_changed(move |alt_c, alt_x| {
            let mut cfg = config_clone.lock().unwrap();
            cfg.enable_alt_c = alt_c;
            cfg.enable_alt_x = alt_x;
            if alt_c {
                cfg.custom_translate_shortcut.clear();
                cfg.enable_custom_translate = false;
            }
            if alt_x {
                cfg.custom_window_shortcut.clear();
                cfg.enable_custom_window = false;
            }
            cfg.save();
            let mgr = hotkey_mgr_clone.lock().unwrap();
            let mut reg = reg_keys_clone.lock().unwrap();
            sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, w.clone());
        });
    }

    // Helper closure for validating & updating each custom shortcut slot
    let apply_custom_shortcut = {
        let config_clone = config.clone();
        let hotkey_mgr_clone = hotkey_manager.clone();
        let reg_keys_clone = registered_keys.clone();
        let w = app.as_weak();
        let timers = ui_timers.clone();
        move |action: &'static str, combo: slint::SharedString| {
            let val = combo.trim().to_string();
            let Some(app) = w.upgrade() else {
                return;
            };
            let mut cfg = config_clone.lock().unwrap();
            if !val.is_empty() {
                if let Some((other_action, other_combo)) = find_shortcut_conflict(&cfg, action, &val) {
                    let is_en = cfg.ui_lang == "en";
                    let msg = if is_en {
                        format!(
                            "{} is already used by “{}” ({}). Choose another shortcut.",
                            val,
                            format_action_name(other_action, &cfg.ui_lang),
                            other_combo
                        )
                    } else {
                        format!(
                            "{} вже зайнято для «{}» ({}). Оберіть іншу комбінацію.",
                            val,
                            format_action_name(other_action, &cfg.ui_lang),
                            other_combo
                        )
                    };
                    show_toast_on_ui(&app, &timers, msg, "warning", 4200);
                    return;
                }
            }

            match action {
                "translate" => {
                    cfg.custom_translate_shortcut = val.clone();
                    cfg.enable_custom_translate = !val.is_empty();
                    cfg.enable_alt_c = val.is_empty();
                    app.set_custom_translate_shortcut(val.into());
                    app.set_enable_custom_translate(cfg.enable_custom_translate);
                    app.set_enable_alt_c(cfg.enable_alt_c);
                }
                "window" => {
                    cfg.custom_window_shortcut = val.clone();
                    cfg.enable_custom_window = !val.is_empty();
                    cfg.enable_alt_x = val.is_empty();
                    app.set_custom_window_shortcut(val.into());
                    app.set_enable_custom_window(cfg.enable_custom_window);
                    app.set_enable_alt_x(cfg.enable_alt_x);
                }
                _ => {
                    cfg.custom_ocr_shortcut = val.clone();
                    cfg.enable_custom_ocr = !val.is_empty();
                    cfg.enable_alt_s = val.is_empty();
                    app.set_custom_ocr_shortcut(val.into());
                    app.set_enable_custom_ocr(cfg.enable_custom_ocr);
                    app.set_enable_alt_s(cfg.enable_alt_s);
                }
            }
            cfg.save();
            let mgr = hotkey_mgr_clone.lock().unwrap();
            let mut reg = reg_keys_clone.lock().unwrap();
            sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, app.as_weak());
        }
    };

    {
        let f = apply_custom_shortcut.clone();
        app.on_custom_translate_changed(move |combo| f("translate", combo));
    }
    {
        let f = apply_custom_shortcut.clone();
        app.on_custom_window_changed(move |combo| f("window", combo));
    }
    {
        let f = apply_custom_shortcut.clone();
        app.on_custom_ocr_changed(move |combo| f("ocr", combo));
    }

    // Recording state toggle
    {
        let hotkey_mgr_clone = hotkey_manager.clone();
        let reg_keys_clone = registered_keys.clone();
        let config_clone = config.clone();
        let w = app.as_weak();
        app.on_recording_state_changed(move |is_recording| {
            IS_RECORDING_SHORTCUT.store(is_recording, Ordering::Relaxed);
            let mgr = hotkey_mgr_clone.lock().unwrap();
            let mut reg = reg_keys_clone.lock().unwrap();
            if is_recording {
                for hk in reg.drain(..) {
                    let _ = mgr.unregister(hk);
                }
            } else {
                let cfg = config_clone.lock().unwrap();
                sync_and_notify_hotkeys(&mgr, &mut reg, &cfg, w.clone());
            }
        });
    }

    // Windows Autostart toggle (native Win32 Registry API)
    {
        let config_clone = config.clone();
        let w = app.as_weak();
        let timers = ui_timers.clone();
        app.on_autostart_toggled(move |enabled| {
            let success = set_autostart(enabled);
            let mut cfg = config_clone.lock().unwrap();
            if success {
                cfg.autostart = enabled;
                cfg.save();
            }
            if let Some(app) = w.upgrade() {
                if !success {
                    app.set_autostart(!enabled);
                    let msg = if cfg.ui_lang == "en" {
                        "Could not update Windows autostart registry key"
                    } else {
                        "Не вдалося змінити ключ автозавантаження Windows"
                    };
                    show_toast_on_ui(&app, &timers, msg.to_string(), "error", 3200);
                }
            }
        });
    }

    {
        let w = app.as_weak();
        app.on_dismiss_toast(move || {
            if let Some(app) = w.upgrade() {
                app.set_show_toast(false);
            }
        });
    }

    // Swap languages
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        app.on_swap_languages(move || {
            let Some(app) = w.upgrade() else {
                return;
            };
            let s = app.get_src_lang().to_string();
            let d = app.get_dst_lang().to_string();
            let new_s = d;
            let new_d = if s == "auto" { "uk".to_string() } else { s };

            app.set_src_lang(new_s.clone().into());
            app.set_dst_lang(new_d.clone().into());
            app.set_src_lang_label(get_lang_label_for(&new_s, &app.get_ui_lang()).into());
            app.set_dst_lang_label(get_lang_label_for(&new_d, &app.get_ui_lang()).into());
            app.set_detected_lang_label("".into());

            {
                let mut cfg = config_clone.lock().unwrap();
                if cfg.src_lang != "auto" {
                    cfg.src_lang = new_s;
                }
                cfg.dst_lang = new_d;
                cfg.save();
            }

            let dst_text = app.get_dst_text().to_string();
            update_active_engine_badge(&app);
            if !dst_text.is_empty() {
                app.set_src_text(dst_text.into());
                app.set_dst_text("".into());
                app.invoke_translate_requested();
            }
        });
    }

    // Language pickers
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        app.on_select_src_lang(move |code| {
            let Some(app) = w.upgrade() else {
                return;
            };
            let code_str = code.to_string();
            app.set_src_lang(code_str.clone().into());
            app.set_src_lang_label(get_lang_label_for(&code_str, &app.get_ui_lang()).into());
            update_active_engine_badge(&app);
            {
                let mut cfg = config_clone.lock().unwrap();
                cfg.src_lang = code_str;
                cfg.save();
            }
            app.invoke_translate_requested();
        });
    }
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        app.on_select_dst_lang(move |code| {
            let Some(app) = w.upgrade() else {
                return;
            };
            let code_str = code.to_string();
            app.set_dst_lang(code_str.clone().into());
            app.set_dst_lang_label(get_lang_label_for(&code_str, &app.get_ui_lang()).into());
            update_active_engine_badge(&app);
            {
                let mut cfg = config_clone.lock().unwrap();
                cfg.dst_lang = code_str;
                cfg.save();
            }
            app.invoke_translate_requested();
        });
    }

    // Copy to clipboard -> inline button morph (zero neon header text!)
    {
        let w = app.as_weak();
        let timers = ui_timers.clone();
        app.on_copy_requested(move || {
            let Some(app) = w.upgrade() else {
                return;
            };
            let text = app.get_dst_text().to_string();
            if !text.is_empty() {
                if let Ok(mut clip) = Clipboard::new() {
                    let _ = clip.set_text(text);
                    trigger_copied_feedback(&app, &timers);
                }
            } else {
                let is_en = app.get_ui_lang() == "en";
                show_toast_on_ui(
                    &app,
                    &timers,
                    if is_en {
                        "No translation to copy".to_string()
                    } else {
                        "Немає перекладу для копіювання".to_string()
                    },
                    "warning",
                    2200,
                );
            }
        });
    }

    // Paste back into previous window (non-blocking background thread!)
    {
        let w = app.as_weak();
        let prev_window_clone = prev_window.clone();
        app.on_paste_back_requested(move || {
            let Some(app) = w.upgrade() else {
                return;
            };
            let text = app.get_dst_text().to_string();
            if text.is_empty() {
                return;
            }
            if let Ok(mut clip) = Clipboard::new() {
                let _ = clip.set_text(text);
            }
            if app.get_close_on_paste() {
                hide_app_window(app.window());
            }
            if let Some(raw_hwnd) = *prev_window_clone.lock().unwrap() {
                paste_to_window_async(raw_hwnd);
            }
        });
    }

    // Hide to tray / system close request — ALWAYS stop TTS and reset shortcut recording state!
    {
        let w = app.as_weak();
        let cfg = config.clone();
        let mgr = hotkey_manager.clone();
        let reg = registered_keys.clone();
        app.on_hide_to_tray(move || {
            stop_tts();
            if let Some(app) = w.upgrade() {
                reset_recording_ui_and_hotkeys(&app, &cfg, &mgr, &reg);
                app.set_is_tts_playing(false);
                app.set_is_src_tts_playing(false);
                app.set_is_tts_loading(false);
                app.set_is_src_tts_loading(false);
                app.set_show_ctx_menu(false);
                app.set_show_src_picker(false);
                app.set_show_dst_picker(false);
                hide_app_window(app.window());
            }
        });
    }
    {
        let w = app.as_weak();
        let cfg = config.clone();
        let mgr = hotkey_manager.clone();
        let reg = registered_keys.clone();
        app.window().on_close_requested(move || {
            stop_tts();
            if let Some(app) = w.upgrade() {
                reset_recording_ui_and_hotkeys(&app, &cfg, &mgr, &reg);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    // Context menu actions
    {
        let w = app.as_weak();
        let timers = ui_timers.clone();
        app.on_ctx_copy_requested(move |for_src| {
            let Some(app) = w.upgrade() else {
                return;
            };
            let text = if for_src {
                app.get_src_text().to_string()
            } else {
                app.get_dst_text().to_string()
            };
            if !text.is_empty() {
                if let Ok(mut clip) = Clipboard::new() {
                    let _ = clip.set_text(text);
                    trigger_copied_feedback(&app, &timers);
                }
            }
        });
    }
    {
        let w = app.as_weak();
        app.on_ctx_paste_requested(move || {
            let Some(app) = w.upgrade() else {
                return;
            };
            if let Ok(mut clip) = Clipboard::new() {
                if let Ok(text) = clip.get_text() {
                    if !text.is_empty() {
                        app.set_can_undo_clear(false);
                        app.set_src_text(text.into());
                        app.invoke_translate_requested();
                        app.invoke_focus_input();
                    }
                }
            }
        });
    }

    // Smooth window dragging (item 36 variant A: window always opens near cursor, no dead win_x/win_y writes)
    {
        let drag_state_clone = drag_state.clone();
        let w = app.as_weak();
        app.on_start_window_drag(move || {
            if let Some(app) = w.upgrade() {
                unsafe {
                    let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() {
                        let pos = app.window().position();
                        *drag_state_clone.lock().unwrap() = Some((pt.x, pt.y, pos.x, pos.y));
                    }
                }
            }
        });
    }
    {
        let drag_state_clone = drag_state.clone();
        let w = app.as_weak();
        app.on_window_drag_moved(move || {
            unsafe {
                if (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                    windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32,
                ) as u16
                    & 0x8000)
                    == 0
                {
                    *drag_state_clone.lock().unwrap() = None;
                    return;
                }
            }
            if let Some(app) = w.upgrade() {
                unsafe {
                    let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() {
                        if let Some((start_cx, start_cy, start_wx, start_wy)) =
                            *drag_state_clone.lock().unwrap()
                        {
                            app.window().set_position(slint::PhysicalPosition::new(
                                start_wx + (pt.x - start_cx),
                                start_wy + (pt.y - start_cy),
                            ));
                        }
                    }
                }
            }
        });
    }
    {
        let drag_state_clone = drag_state.clone();
        app.on_end_window_drag(move || {
            *drag_state_clone.lock().unwrap() = None;
        });
    }

    // Clear + Undo clear
    {
        let w = app.as_weak();
        let undo_clear = undo_store.clone();
        let req_seq_clr = req_seq.clone();
        app.on_clear_requested(move || {
            stop_tts();
            req_seq_clr.cancel_pending();
            if let Some(app) = w.upgrade() {
                let snap = ClearedSnapshot {
                    src_text: app.get_src_text().to_string(),
                    dst_text: app.get_dst_text().to_string(),
                    detected_lang_label: app.get_detected_lang_label().to_string(),
                    detected_src_code: app.get_detected_src_lang_code().to_string(),
                };
                let has_content = !snap.src_text.trim().is_empty() || !snap.dst_text.trim().is_empty();
                undo_clear.save(snap);
                app.set_src_text("".into());
                app.set_dst_text("".into());
                app.set_detected_lang_label("".into());
                app.set_detected_src_lang_code("".into());
                app.set_is_loading(false);
                app.set_is_tts_playing(false);
                app.set_is_src_tts_playing(false);
                app.set_is_tts_loading(false);
                app.set_is_src_tts_loading(false);
                app.set_can_undo_clear(has_content);
            }
        });
    }
    {
        let w = app.as_weak();
        let undo_clear = undo_store.clone();
        app.on_undo_clear_requested(move || {
            if let Some(app) = w.upgrade() {
                if let Some(snap) = undo_clear.take() {
                    app.set_src_text(snap.src_text.into());
                    app.set_dst_text(snap.dst_text.into());
                    app.set_detected_lang_label(snap.detected_lang_label.into());
                    app.set_detected_src_lang_code(snap.detected_src_code.into());
                }
                app.set_can_undo_clear(false);
                app.invoke_focus_input();
            }
        });
    }

    // TTS callbacks with explicit slot ("src" | "dst")
    {
        let config_clone = config.clone();
        app.on_tts_engine_changed(move |use_edge| {
            let mut cfg = config_clone.lock().unwrap();
            cfg.use_edge_tts = use_edge;
            cfg.save();
        });
    }
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        app.on_play_tts_requested(move |slot_slint, text_slint, lang_slint| {
            let text = text_slint.to_string();
            let lang = lang_slint.to_string();
            let slot = TtsSlot::from_ui(slot_slint.as_str());
            if text.trim().is_empty() {
                return;
            }

            let use_edge_tts = config_clone.lock().unwrap().use_edge_tts;
            if let Some(app) = w.upgrade() {
                if slot == TtsSlot::Source {
                    app.set_is_src_tts_loading(true);
                    app.set_is_tts_loading(false);
                } else {
                    app.set_is_tts_loading(true);
                    app.set_is_src_tts_loading(false);
                }
            }

            let w_play = w.clone();
            let w_err = w.clone();
            tokio::spawn(async move {
                match fetch_tts_audio(&text, &lang, use_edge_tts).await {
                    Ok(bytes) => {
                        let w_cb = w_play.clone();
                        let on_state_changed = Arc::new(move |cb_slot: TtsSlot, is_playing: bool| {
                            let w_inner = w_cb.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = w_inner.upgrade() {
                                    match cb_slot {
                                        TtsSlot::Source => {
                                            app.set_is_src_tts_playing(is_playing);
                                            if !is_playing {
                                                app.set_is_src_tts_loading(false);
                                            }
                                        }
                                        TtsSlot::Target => {
                                            app.set_is_tts_playing(is_playing);
                                            if !is_playing {
                                                app.set_is_tts_loading(false);
                                            }
                                        }
                                    }
                                }
                            });
                        });

                        if let Err(err) = play_tts_bytes(slot, bytes, on_state_changed) {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = w_err.upgrade() {
                                    app.set_is_tts_playing(false);
                                    app.set_is_src_tts_playing(false);
                                    app.set_is_tts_loading(false);
                                    app.set_is_src_tts_loading(false);
                                    let is_en = app.get_ui_lang() == "en";
                                    let msg = if is_en {
                                        format!("Audio error: {}", err)
                                    } else {
                                        format!("Помилка аудіо: {}", err)
                                    };
                                    send_toast_from_any_thread(w_err.clone(), msg, "error", 3500);
                                }
                            });
                        } else {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = w_err.upgrade() {
                                    app.set_is_tts_loading(false);
                                    app.set_is_src_tts_loading(false);
                                }
                            });
                        }
                    }
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_err.upgrade() {
                                app.set_is_tts_playing(false);
                                app.set_is_src_tts_playing(false);
                                app.set_is_tts_loading(false);
                                app.set_is_src_tts_loading(false);
                                let is_en = app.get_ui_lang() == "en";
                                let msg = if is_en {
                                    format!("TTS fetch failed: {}", err)
                                } else {
                                    format!("Не вдалося отримати аудіо: {}", err)
                                };
                                send_toast_from_any_thread(w_err.clone(), msg, "error", 3500);
                            }
                        });
                    }
                }
            });
        });
    }
    {
        let w = app.as_weak();
        app.on_stop_tts_requested(move || {
            stop_tts();
            if let Some(app) = w.upgrade() {
                app.set_is_tts_playing(false);
                app.set_is_src_tts_playing(false);
                app.set_is_tts_loading(false);
                app.set_is_src_tts_loading(false);
            }
        });
    }

    // Settings toggles
    {
        let config_clone = config.clone();
        app.on_settings_changed(move |popup_mode, pin_on_top, auto_copy, close_on_paste| {
            {
                let mut cfg = config_clone.lock().unwrap();
                cfg.popup_mode = popup_mode;
                cfg.always_on_top = pin_on_top;
                cfg.auto_copy = auto_copy;
                cfg.close_on_paste = close_on_paste;
                cfg.save();
            }
            apply_window_styles(popup_mode, pin_on_top);
        });
    }

    // Priority languages (up to 6, with explicit feedback if user tries a 7th)
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        let timers = ui_timers.clone();
        app.on_priority_lang_toggled(move |code| {
            let Some(app) = w.upgrade() else {
                return;
            };
            let code_str = code.to_string();
            let mut cfg = config_clone.lock().unwrap();
            if let Some(pos) = cfg.priority_langs.iter().position(|l| l == &code_str) {
                cfg.priority_langs.remove(pos);
                cfg.save();
                apply_priority_langs(&app, &cfg.priority_langs);
            } else if cfg.priority_langs.len() < 6 {
                cfg.priority_langs.push(code_str);
                cfg.save();
                apply_priority_langs(&app, &cfg.priority_langs);
            } else {
                let is_en = cfg.ui_lang == "en";
                let msg = if is_en {
                    "Maximum 6 priority languages. Unpin one first.".to_string()
                } else {
                    "Максимум 6 пріоритетних мов. Спершу зніміть одну.".to_string()
                };
                show_toast_on_ui(&app, &timers, msg, "warning", 2800);
            }
        });
    }

    // UI language switch — refreshes tray menu, 30-language model, headers, and localized errors/quota
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        let show_item_clone = show_item.clone();
        let settings_item_clone = settings_item.clone();
        let quit_item_clone = quit_item.clone();
        app.on_ui_lang_changed(move |lang| {
            let Some(app) = w.upgrade() else {
                return;
            };
            let lang_str = lang.to_string();
            let (src_lang, dst_lang) = {
                let mut cfg = config_clone.lock().unwrap();
                cfg.ui_lang = lang_str.clone();
                cfg.save();
                (cfg.src_lang.clone(), cfg.dst_lang.clone())
            };
            if lang_str == "en" {
                show_item_clone.set_text("Open Louise Translator");
                settings_item_clone.set_text("Settings");
                quit_item_clone.set_text("Exit");
            } else {
                show_item_clone.set_text("Відкрити Louise Translator");
                settings_item_clone.set_text("Налаштування");
                quit_item_clone.set_text("Вихід");
            }
            app.set_languages(build_lang_model(&lang_str));
            app.set_src_lang_label(get_lang_label_for(&src_lang, &lang_str).into());
            app.set_dst_lang_label(get_lang_label_for(&dst_lang, &lang_str).into());

            let cur_det = app.get_detected_lang_label().to_string();
            if !cur_det.is_empty() {
                if cur_det == "Кирилиця" || cur_det == "Cyrillic" {
                    app.set_detected_lang_label(if lang_str == "en" { "Cyrillic".into() } else { "Кирилиця".into() });
                } else if cur_det == "Латиниця" || cur_det == "Latin" {
                    app.set_detected_lang_label(if lang_str == "en" { "Latin".into() } else { "Латиниця".into() });
                } else {
                    let det_code = app.get_detected_src_lang_code().to_string();
                    if !det_code.is_empty() {
                        app.set_detected_lang_label(get_lang_label_for(&det_code, &lang_str).into());
                    }
                }
            }
            let cur_quota = app.get_deepl_quota_text().to_string();
            if cur_quota == "Unavailable" || cur_quota == "Недоступно" {
                app.set_deepl_quota_text(if lang_str == "en" { "Unavailable".into() } else { "Недоступно".into() });
            }
            let cur_dst = app.get_dst_text().to_string();
            if let Some(rest) = cur_dst.strip_prefix("Error: ") {
                if lang_str != "en" {
                    app.set_dst_text(format!("Помилка: {}", rest).into());
                }
            } else if let Some(rest) = cur_dst.strip_prefix("Помилка: ") {
                if lang_str == "en" {
                    app.set_dst_text(format!("Error: {}", rest).into());
                }
            }
        });
    }

    // Font family selection (persisted immediately & applied live via Type global)
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        app.on_font_changed(move |font| {
            let normalized = normalize_font_family(&font);
            {
                let mut cfg = config_clone.lock().unwrap();
                cfg.ui_font = normalized.to_string();
                cfg.save();
            }
            if let Some(app) = w.upgrade() {
                apply_ui_font(&app, normalized);
            }
        });
    }

    // DeepL settings with 550ms debounce on key save + quota check (no disk/HTTP storm per keystroke!)
    {
        let w = app.as_weak();
        let config_clone = config.clone();
        let quota_seq_dl = quota_seq.clone();
        let save_seq_dl = key_save_seq.clone();
        app.on_deepl_settings_changed(move |use_deepl, key| {
            let key_str = key.to_string();
            let engine_changed = {
                let cfg = config_clone.lock().unwrap();
                cfg.use_deepl != use_deepl
            };
            if let Some(app) = w.upgrade() {
                update_active_engine_badge(&app);
            }
            if engine_changed {
                let mut cfg = config_clone.lock().unwrap();
                cfg.use_deepl = use_deepl;
                cfg.deepl_key = key_str.clone();
                cfg.save();
                if use_deepl && !key_str.trim().is_empty() {
                    update_deepl_quota_display(w.clone(), quota_seq_dl.clone(), key_str);
                }
                return;
            }

            // Debounce DPAPI encryption + config.json write + /v2/usage fetch while typing/pasting key
            let seq = save_seq_dl.next();
            let cfg_bg = config_clone.clone();
            let save_seq_bg = save_seq_dl.clone();
            let quota_seq_bg = quota_seq_dl.clone();
            let w_bg = w.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(550)).await;
                if !save_seq_bg.is_latest(seq) {
                    return;
                }
                {
                    let mut cfg = cfg_bg.lock().unwrap();
                    cfg.use_deepl = use_deepl;
                    cfg.deepl_key = key_str.clone();
                    cfg.save();
                }
                if use_deepl && !key_str.trim().is_empty() {
                    update_deepl_quota_display(w_bg, quota_seq_bg, key_str);
                } else if key_str.trim().is_empty() {
                    update_deepl_quota_display(w_bg, quota_seq_bg, String::new());
                }
            });
        });
    }

    {
        let w = app.as_weak();
        let config_clone = config.clone();
        let quota_seq_rf = quota_seq.clone();
        app.on_refresh_deepl_quota(move || {
            let key = config_clone.lock().unwrap().deepl_key.clone();
            update_deepl_quota_display(w.clone(), quota_seq_rf.clone(), key);
        });
    }

    {
        let cfg = config.lock().unwrap();
        if cfg.autostart {
            set_autostart(true);
        }
        apply_window_styles(cfg.popup_mode, cfg.always_on_top);
    }

    // Pre-warm Windows Media OCR engines in background so first Alt+S is instant
    std::thread::spawn(|| {
        warmup_ocr_engines();
    });

    log("Started in background tray mode.");
    let event_res = slint::run_event_loop_until_quit();
    log(&format!("Slint event loop exited with: {:?}", event_res));

    // Cleanly detach tray handlers before exit
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
    MenuEvent::set_event_handler::<fn(MenuEvent)>(None);

    event_res?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auto_detect_target_lang() {
        assert_eq!(auto_detect_target_lang("Привіт світ"), "en");
        assert_eq!(auto_detect_target_lang("Привет мир"), "en");
        assert_eq!(auto_detect_target_lang("Это тест"), "uk");
        assert_eq!(auto_detect_target_lang("Hello world"), "uk");
        assert_eq!(auto_detect_target_lang("Dzień dobry"), "uk");
    }

    #[test]
    fn test_lang_labels() {
        assert_eq!(get_lang_label("uk"), "Українська");
        assert_eq!(get_lang_label_en("uk"), "Ukrainian");
        assert_eq!(get_lang_label_for("en", "uk"), "Англійська");
        assert_eq!(get_lang_label_for("en", "en"), "English");
        assert_eq!(get_lang_label("auto"), "Автовизначення");
        assert_eq!(get_lang_label_en("auto"), "Auto-detect");
        assert_eq!(get_lang_label("so"), "Сомалійська");
        assert_eq!(get_lang_label_en("so"), "Somali");
        assert_eq!(get_lang_label("hi"), "Гінді");
        assert_eq!(get_lang_label_en("hi"), "Hindi");
        assert_eq!(get_lang_label("unknown_code"), "");
        assert_eq!(get_lang_label_for("unknown_code", "en"), "Language");
        assert_eq!(get_lang_label_for("unknown_code", "uk"), "Мова");
    }

    #[test]
    fn test_deepl_supported_pairs() {
        assert!(is_deepl_supported("en", "uk"));
        assert!(is_deepl_supported("auto", "uk"));
        assert!(is_deepl_supported("uk", "en"));
        assert!(!is_deepl_supported("en", "hi"));
        assert!(!is_deepl_supported("auto", "hi"));
        assert!(!is_deepl_supported("auto", "he"));
    }

    #[test]
    fn test_classify_deepl_status() {
        assert!(matches!(
            classify_deepl_status(reqwest::StatusCode::from_u16(456).unwrap(), ""),
            DeepLError::QuotaExceeded
        ));
        assert!(matches!(
            classify_deepl_status(reqwest::StatusCode::TOO_MANY_REQUESTS, ""),
            DeepLError::RateLimited
        ));
        assert!(matches!(
            classify_deepl_status(reqwest::StatusCode::FORBIDDEN, "bad key"),
            DeepLError::Other(_)
        ));
    }

    #[test]
    fn test_shortcut_parsing_and_conflict_detection() {
        use global_hotkey::hotkey::{Code, Modifiers};
        let hk1 = parse_custom_hotkey("Alt+X").expect("valid Alt+X");
        assert_eq!(hk1.key, Code::KeyX);
        assert_eq!(hk1.mods, Modifiers::ALT);

        let hk2 = parse_custom_hotkey("Ctrl+Alt+C").expect("valid Ctrl+Alt+C");
        assert_eq!(hk2.key, Code::KeyC);
        assert_eq!(hk2.mods, Modifiers::CONTROL | Modifiers::ALT);

        let cfg = AppConfig::default();
        // Alt+C (default translate) must conflict when assigning Alt+C (or Cyrillic Alt+С) to OCR
        assert!(find_shortcut_conflict(&cfg, "ocr", "Alt+C").is_some());
        assert!(find_shortcut_conflict(&cfg, "ocr", "Alt+С").is_some());
        assert!(find_shortcut_conflict(&cfg, "ocr", "Alt+Shift+C").is_none());
        // Updating the same slot with its own key is not a conflict
        assert!(find_shortcut_conflict(&cfg, "translate", "Alt+C").is_none());
    }

    #[test]
    fn test_request_seq_invalidates_stale_requests() {
        let seq = RequestSeq::default();
        let r1 = seq.next();
        assert!(seq.is_latest(r1));
        let r2 = seq.next();
        assert!(!seq.is_latest(r1));
        assert!(seq.is_latest(r2));
        seq.cancel_pending();
        assert!(!seq.is_latest(r2));
    }

    #[test]
    fn test_tts_slot_parsing() {
        assert_eq!(TtsSlot::from_ui("src"), TtsSlot::Source);
        assert_eq!(TtsSlot::from_ui("dst"), TtsSlot::Target);
    }

    #[test]
    fn test_undo_clear_store_roundtrip() {
        let store = UndoClearStore::default();
        store.save(ClearedSnapshot {
            src_text: "Hello".into(),
            dst_text: "Привіт".into(),
            detected_lang_label: "English".into(),
            detected_src_code: "en".into(),
        });
        let snap = store.take().expect("snapshot present");
        assert_eq!(snap.src_text, "Hello");
        assert!(store.take().is_none());
    }

    #[test]
    fn test_app_config_contract_and_defaults() {
        let json_data = r#"{
            "popup_mode": true,
            "always_on_top": true,
            "auto_copy": false,
            "close_on_paste": true,
            "src_lang": "auto",
            "dst_lang": "uk",
            "ui_lang": "en",
            "use_deepl": true,
            "deepl_key": "test_key"
        }"#;
        let cfg: AppConfig = serde_json::from_str(json_data).expect("valid config json");
        assert!(cfg.popup_mode);
        assert_eq!(cfg.ui_lang, "en");
        assert_eq!(cfg.deepl_key, "test_key");
    }

    #[test]
    fn test_dpapi_roundtrip() {
        let original_key = "00000000-0000-0000-0000-000000000000:fx";
        let encrypted = config::dpapi_encrypt(original_key).expect("encryption succeeds");
        assert!(encrypted.starts_with("dpapi:"));
        assert_ne!(encrypted, original_key);
        let decrypted = config::dpapi_decrypt(&encrypted).expect("decryption succeeds");
        assert_eq!(decrypted, original_key);
    }

    #[test]
    fn test_config_dpapi_backward_compatibility() {
        let json_plain = r#"{"deepl_key": "legacy_plain_key"}"#;
        let cfg: AppConfig = serde_json::from_str(json_plain).unwrap();
        assert_eq!(cfg.deepl_key, "legacy_plain_key");

        let encrypted = config::dpapi_encrypt("legacy_plain_key").unwrap();
        let json_encrypted = format!(r#"{{"deepl_key": "{}"}}"#, encrypted);
        let mut cfg2: AppConfig = serde_json::from_str(&json_encrypted).unwrap();
        if cfg2.deepl_key.starts_with("dpapi:") {
            cfg2.deepl_key = config::dpapi_decrypt(&cfg2.deepl_key).unwrap();
        }
        assert_eq!(cfg2.deepl_key, "legacy_plain_key");
    }

    #[test]
    fn test_supported_languages_count() {
        assert_eq!(SUPPORTED_LANG_CODES.len(), 30);
    }

    #[test]
    fn test_supported_fonts_and_normalization() {
        assert_eq!(SUPPORTED_FONTS.len(), 10);
        assert_eq!(normalize_font_family("inter"), "Inter");
        assert_eq!(normalize_font_family("JetBrains Mono"), "JetBrains Mono");
        assert_eq!(normalize_font_family("UnknownFont"), "Inter");
        assert!(is_mono_font("Consolas"));
        assert!(!is_mono_font("Inter"));
    }
}
