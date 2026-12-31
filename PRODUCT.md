# Product Context — Louise Translator (Windows)

- **Product:** Discreet, keyboard-first instant desktop translator for Windows 10/11 (inspired by Dr. Louise Banks, *Arrival*).
- **Users:** Bilingual / multilingual developers, readers, and power users who translate selected text or screen regions without switching windows.
- **Core Workflows:**
  1. `Alt+C` — capture selected text from any app and translate near the cursor.
  2. `Alt+S` — offline screen OCR snip (`Windows.Media.Ocr`) and instant translation.
  3. `Alt+X` — toggle window near the cursor for manual input.
  4. `Paste as replacement` — copy translation and paste back into the previous app.
  5. Dual-engine translation (`DeepL API` with automatic `Google Translate` fallback) and dual-slot Neural TTS (`Edge Neural` + `Google TTS` fallback).
- **Non-Negotiables:** Zero telemetry, local DPAPI key storage, portable or `%APPDATA%` config/logs, low idle CPU (no polling loops), sub-frame opening feel.
