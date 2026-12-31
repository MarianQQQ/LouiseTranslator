use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyManager,
};
use crate::config::AppConfig;

pub static ALT_X_ID: AtomicU32 = AtomicU32::new(0);
pub static ALT_S_ID: AtomicU32 = AtomicU32::new(0);
pub static CUSTOM_TRANSLATE_ID: AtomicU32 = AtomicU32::new(0);
pub static CUSTOM_WINDOW_ID: AtomicU32 = AtomicU32::new(0);
pub static CUSTOM_OCR_ID: AtomicU32 = AtomicU32::new(0);
pub static CUSTOM_HOTKEY_ID: AtomicU32 = AtomicU32::new(0);
pub static CUSTOM_ACTION_IS_TOGGLE: AtomicBool = AtomicBool::new(false);
pub static IS_RECORDING_SHORTCUT: AtomicBool = AtomicBool::new(false);

// Parses a hotkey combination string into a HotKey instance
pub fn parse_custom_hotkey(s: &str) -> Option<HotKey> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(hk) = s.parse::<HotKey>() {
        return Some(hk);
    }
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods = Modifiers::empty();
    let mut code_str = String::new();
    for part in &parts {
        let p = part.to_lowercase();
        match p.as_str() {
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "alt" => mods |= Modifiers::ALT,
            "shift" => mods |= Modifiers::SHIFT,
            "win" | "super" | "meta" => mods |= Modifiers::SUPER,
            _ => code_str = p,
        }
    }
    let code = match code_str.as_str() {
        "a" | "ф" => Code::KeyA,
        "b" | "и" => Code::KeyB,
        "c" | "с" => Code::KeyC,
        "d" | "в" => Code::KeyD,
        "e" | "у" => Code::KeyE,
        "f" | "а" => Code::KeyF,
        "g" | "п" | "ґ" => Code::KeyG,
        "h" | "р" => Code::KeyH,
        "i" | "ш" => Code::KeyI,
        "j" | "о" => Code::KeyJ,
        "k" | "л" => Code::KeyK,
        "l" | "д" => Code::KeyL,
        "m" | "ь" => Code::KeyM,
        "n" | "т" => Code::KeyN,
        "o" | "щ" => Code::KeyO,
        "p" | "з" => Code::KeyP,
        "q" | "й" => Code::KeyQ,
        "r" | "к" => Code::KeyR,
        "s" | "і" | "ы" => Code::KeyS,
        "t" | "е" => Code::KeyT,
        "u" | "г" => Code::KeyU,
        "v" | "м" => Code::KeyV,
        "w" | "ц" => Code::KeyW,
        "x" | "ч" => Code::KeyX,
        "y" | "н" => Code::KeyY,
        "z" | "я" => Code::KeyZ,
        "0" => Code::Digit0, "1" => Code::Digit1, "2" => Code::Digit2, "3" => Code::Digit3,
        "4" => Code::Digit4, "5" => Code::Digit5, "6" => Code::Digit6, "7" => Code::Digit7,
        "8" => Code::Digit8, "9" => Code::Digit9,
        "space" => Code::Space,
        "f1" => Code::F1, "f2" => Code::F2, "f3" => Code::F3, "f4" => Code::F4,
        "f5" => Code::F5, "f6" => Code::F6, "f7" => Code::F7, "f8" => Code::F8,
        "f9" => Code::F9, "f10" => Code::F10, "f11" => Code::F11, "f12" => Code::F12,
        _ => return None,
    };
    let m = if mods.is_empty() { None } else { Some(mods) };
    Some(HotKey::new(m, code))
}

/// Returns the effective hotkey combo for each of the three actions.
pub fn effective_combos(cfg: &AppConfig) -> [(&'static str, String); 3] {
    let tr = if !cfg.custom_translate_shortcut.trim().is_empty() {
        cfg.custom_translate_shortcut.trim().to_string()
    } else if cfg.enable_alt_c {
        "Alt+C".to_string()
    } else {
        String::new()
    };
    let win = if !cfg.custom_window_shortcut.trim().is_empty() {
        cfg.custom_window_shortcut.trim().to_string()
    } else if cfg.enable_alt_x {
        "Alt+X".to_string()
    } else {
        String::new()
    };
    let ocr = if !cfg.custom_ocr_shortcut.trim().is_empty() {
        cfg.custom_ocr_shortcut.trim().to_string()
    } else if cfg.enable_alt_s {
        "Alt+S".to_string()
    } else {
        String::new()
    };
    [("translate", tr), ("window", win), ("ocr", ocr)]
}

/// Checks whether `candidate` conflicts with another action's active shortcut.
/// Compares parsed `HotKey` values so layout/casing differences (e.g. `Alt+С` vs `Alt+C`) match.
pub fn find_shortcut_conflict(
    cfg: &AppConfig,
    target_action: &str,
    candidate: &str,
) -> Option<(&'static str, String)> {
    let cand_hk = parse_custom_hotkey(candidate)?;
    for (action, combo) in effective_combos(cfg) {
        if action == target_action || combo.is_empty() {
            continue;
        }
        if let Some(other_hk) = parse_custom_hotkey(&combo) {
            if other_hk.id() == cand_hk.id() {
                return Some((action, combo));
            }
        }
    }
    None
}

/// Synchronizes active hotkeys with `GlobalHotKeyManager`.
/// Returns any combinations that Windows rejected (occupied by another app).
pub fn sync_registered_hotkeys(
    manager: &GlobalHotKeyManager,
    registered: &mut Vec<HotKey>,
    cfg: &AppConfig,
) -> Vec<String> {
    ALT_X_ID.store(0, Ordering::Relaxed);
    ALT_S_ID.store(0, Ordering::Relaxed);
    CUSTOM_TRANSLATE_ID.store(0, Ordering::Relaxed);
    CUSTOM_WINDOW_ID.store(0, Ordering::Relaxed);
    CUSTOM_OCR_ID.store(0, Ordering::Relaxed);
    CUSTOM_HOTKEY_ID.store(0, Ordering::Relaxed);
    CUSTOM_ACTION_IS_TOGGLE.store(false, Ordering::Relaxed);
    for hk in registered.drain(..) {
        let _ = manager.unregister(hk);
    }

    let mut failed = Vec::new();
    let mut seen_ids = Vec::new();

    // 1. Selection translation
    if !cfg.custom_translate_shortcut.trim().is_empty() {
        if let Some(hk) = parse_custom_hotkey(&cfg.custom_translate_shortcut) {
            let id = hk.id();
            if !seen_ids.contains(&id) {
                if manager.register(hk).is_ok() {
                    registered.push(hk);
                    CUSTOM_TRANSLATE_ID.store(id, Ordering::Relaxed);
                    seen_ids.push(id);
                } else {
                    failed.push(cfg.custom_translate_shortcut.clone());
                }
            }
        }
    } else if cfg.enable_alt_c {
        let hk = HotKey::new(Some(Modifiers::ALT), Code::KeyC);
        let id = hk.id();
        if manager.register(hk).is_ok() {
            registered.push(hk);
            seen_ids.push(id);
        } else {
            failed.push("Alt+C".to_string());
        }
    }

    // 2. Open / toggle window
    if !cfg.custom_window_shortcut.trim().is_empty() {
        if let Some(hk) = parse_custom_hotkey(&cfg.custom_window_shortcut) {
            let id = hk.id();
            if !seen_ids.contains(&id) {
                if manager.register(hk).is_ok() {
                    registered.push(hk);
                    CUSTOM_WINDOW_ID.store(id, Ordering::Relaxed);
                    seen_ids.push(id);
                } else {
                    failed.push(cfg.custom_window_shortcut.clone());
                }
            }
        }
    } else if cfg.enable_alt_x {
        let hk = HotKey::new(Some(Modifiers::ALT), Code::KeyX);
        let id = hk.id();
        if !seen_ids.contains(&id) {
            if manager.register(hk).is_ok() {
                registered.push(hk);
                ALT_X_ID.store(id, Ordering::Relaxed);
                seen_ids.push(id);
            } else {
                failed.push("Alt+X".to_string());
            }
        }
    }

    // 3. Screen OCR
    if !cfg.custom_ocr_shortcut.trim().is_empty() {
        if let Some(hk) = parse_custom_hotkey(&cfg.custom_ocr_shortcut) {
            let id = hk.id();
            if !seen_ids.contains(&id) {
                if manager.register(hk).is_ok() {
                    registered.push(hk);
                    CUSTOM_OCR_ID.store(id, Ordering::Relaxed);
                    seen_ids.push(id);
                } else {
                    failed.push(cfg.custom_ocr_shortcut.clone());
                }
            }
        }
    } else if cfg.enable_alt_s {
        let hk = HotKey::new(Some(Modifiers::ALT), Code::KeyS);
        let id = hk.id();
        if !seen_ids.contains(&id) {
            if manager.register(hk).is_ok() {
                registered.push(hk);
                ALT_S_ID.store(id, Ordering::Relaxed);
            } else {
                failed.push("Alt+S".to_string());
            }
        }
    }

    failed
}
