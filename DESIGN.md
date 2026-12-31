# Design System — Louise Translator (Windows)

Source of truth: [`ui/theme.slint`](ui/theme.slint).

## Surfaces & Elevation
Elevation uses lightness steps and crisp 1px borders instead of heavy black glow shadows:
- `Palette.bg` (`#101010`) — main window backdrop & static Settings header.
- `Palette.surface-overlay` (`#141414`) — Settings/Help overlays, input fields inside cards.
- `Palette.surface` (`#181818`) — cards, editor boxes, secondary buttons.
- `Palette.surface-raised` (`#1e1e1e`) — popovers, pickers, context menu, tooltips.
- `Palette.surface-toast` (`#232328`) — floating centered toast pill.
- `Palette.surface-hover` (`#252525`) — hover & active segmented states.
- `Palette.list-hover` (`#28282e`) / `Palette.list-selected` (`#2f2f37`) / `Palette.list-selected-hover` (`#383842`) — dropdown row states (always distinct from `#1e1e1e` menu background).
- `Palette.confirm-bg` (`#2e2e34`) / `Palette.confirm-border` (`#b8bcc4`) — monochrome confirmation state (`Copied` / `Скопійовано`).

## Typography
- User-selectable font family (`Settings → Fonts`, persisted as `ui_font` in `config.json`), all 10 Cyrillic-complete:
  - Embedded (`ui/fonts/`): `Inter` (default), `Geist`, `Geist Mono`, `JetBrains Mono`.
  - Built-in Windows 10/11: `Segoe UI`, `Bahnschrift`, `Tahoma`, `Verdana`, `Calibri`, `Consolas`.
- Hotkey combos, key hints, char count, API key, quota readout use `Type.font-mono` (`Geist Mono` by default, or the selected monospace font when a mono family is chosen).
- Integer pixel sizes only (no fractional subpixel blur at 100% DPI): `14px` titles · `13px` editor text · `12px` UI labels/controls · `11px` inline monospace badges/readouts.
- UI labels use sentence case (except acronyms like `OCR`, `TTS`, `API`).

## Color & Status Semantics
- Brand accent: `Palette.accent` (`#00c0f0`) for DeepL/Edge Neural, active API status & recording focus.
- Secondary engine accent: `Palette.google` (`#d9a05b`).
- Muted semantic states (icons & warning/error cues only; zero neon greens):
  - Success / info icon: `#9fd6ca`.
  - Warning: `#211b14` bg · `#523e22` border · `#e6c086` text.
  - Error: `#211517` bg · `#52272e` border · `#e8a0a8` text.

## Settings Skeleton
All 5 Settings tabs share identical layout geometry (`ScrollView` + `padding: 14px` + `spacing: 8px` + card inner `padding: 12px`, compact `10px` vertical padding on dense grids), preventing any pixel jump on tab switch.

## Flags & Icons
- 30 unified SVG flags in `ui/flags/*.svg` (`28×20` viewBox).
- Unified vector `Path` icons in `ui/components/icons.slint` (`1.25px–1.5px` stroke); zero emoji UI icons.

## Feedback Rules
- Copy confirmation uses a monochrome inline button morph (`Copy` → `Copied`, no green tint or checkmark, `#2e2e34` fill + `#b8bcc4` border + bold `#f1ffff` text, fixed `106px` width, 1.4s).
- Toasts render as a compact centered graphite pill (`#232328`, `64px` bottom clearance) so primary actions remain clickable.
- `Escape` closes the deepest open overlay first and only hides the window when at root.
