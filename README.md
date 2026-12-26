<p align="center">
  <img src="assets/readme_logo.png" alt="Lipi PDF Editor Logo" width="128" />
</p>

<h1 align="center">Lipi PDF Editor</h1>

<p align="center">
  A fast, native Windows PDF viewer &amp; editor built in Rust — featuring direct PDF text editing with Google Docs / Word-style formatting, 23 vector shapes, Photoshop-style non-destructive image adjustments, multi-tab editing, brush/clone/eraser tools, printing, and page management.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-1.0.8-blue" alt="Version 1.0.8" />
  <img src="https://img.shields.io/badge/built%20with-Rust%202024-orange" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/platform-Windows-0078D6" alt="Windows" />
</p>

---

<p align="center">
  <a href="https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.8.exe">
    <img src="https://img.shields.io/badge/Download%20Latest-v1.0.8%20(.exe)-2276D2?style=for-the-badge&logo=windows&logoColor=white" alt="Download Lipi PDF Editor v1.0.8" />
  </a>
</p>

## Download (Windows Installer)

| Version | Installer | Size | Notes |
| :--- | :--- | :--- | :--- |
| **v1.0.8 (Latest)** | [LipiPDFEditor-Setup-1.0.8.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.8.exe) | 6.31 MB | Fixed **Edit Text** shifting subsequent lines inside multi-line `BT...ET` PDFs (preserves `Tlm` across `Td`/`TD`/`T*` and sibling runs), renamed `Select / View` to **`Select/Apply`**, upgraded **Clone Brush** to Photoshop-style aligned reticle tracking that moves with the mouse pointer, and automatically opens the **About (`?`)** window after an update relaunches |
| **v1.0.7** | [LipiPDFEditor-Setup-1.0.7.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.7.exe) | 6.31 MB | Added **offline PDF Search (`Ctrl+F`)** with built-in **Windows Native OCR** for scanned PDFs (triggers on **Search**, **Edit Text**, and **Select / View**), character-level read-only text selection &amp; copy (`Ctrl+C`, `Ctrl+A`, **Copy** pill), new **`Insert ▾`** dropdown menu (**Insert Text**, **Insert Image**, **Insert Shape**), and fixed **auto-updater** (asks permission with release notes, **Don't remind me** / **Remind me later** / **Update**, and proper UAC elevation + relaunch) |
| **v1.0.6** | [LipiPDFEditor-Setup-1.0.6.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.6.exe) | 6.26 MB | Added local offline **Compress PDF** tool (PDF24-style modal with live Before/After preview, estimated size savings, **DPI**, **Image quality**, **Desaturate / Grayscale**, **Remove shadows**, **Remove noise / whiten background**, **Crisp scan contrast**, and quick presets) |
| **v1.0.5** | [LipiPDFEditor-Setup-1.0.5.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.5.exe) | 6.22 MB | **Rotated text editing** directly at the tilted angle (with rotated `Move` pill, degree badge, resize handles, selection &amp; caret), sleeker Photoshop-style thin rotate cursor, permanent **Unlock PDF** toolbar button (saves `*-unlocked.pdf` copy &amp; reopens automatically), and seamless **auto-update** (silent download, restart &amp; dirty-file save warning) |
| **v1.0.4** | [LipiPDFEditor-Setup-1.0.4.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.4.exe) | 6.20 MB | Added **Add Shape** gallery (23 vector shapes with resize, rotate, fill/stroke/opacity &amp; vector PDF export), click any Lipi-added/edited text (live or saved) to enter **Edit Text** mode, fixed **Add Text** outside-click for non-empty boxes, and added red **Delete** button for selected text boxes |
| **v1.0.3** | [LipiPDFEditor-Setup-1.0.3.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.3.exe) | 7.96 MB | Redesigned Dark/Light **Unsaved changes** dialog (`Don't Save` / `Cancel` / `Save` pill buttons, close `×`, `Esc` support) |
| **v1.0.2** | [LipiPDFEditor-Setup-1.0.2.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.2.exe) | 7.96 MB | Direct PDF text editing, Word/Docs formatting bar, drag-resize/move text boxes, RGB & PDF eyedropper, Print, Open Recent, Create New PDF, page drag-reorder & multi-select rotate, Help & GitHub update checker |
| **v1.0.1** | [LipiPDFEditor-Setup-1.0.1.exe](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.1.exe) | 7.77 MB | Previous release — new app icon, Windows installer & PDF associations |

Browse all installers: [github.com/n2roy/lipi_pdf_editor/tree/master/installer](https://github.com/n2roy/lipi_pdf_editor/tree/master/installer)

---

## Preview

<p align="center">
  <img src="assets/preview.jpg" alt="Lipi PDF Editor Preview (Dark Mode)" width="100%" />
</p>

---

## Features

### Text Editing & Word / Docs-Style Formatting
- **Edit Existing PDF Text (`Edit Text`)** — click any editable text run on the page to edit it directly in place while keeping the rest of the page intact. Image-based and invisible-OCR-only pages are detected and reported clearly.
- **Smart Font Detection & Installer** — checks Windows System Fonts, per-user Windows Fonts, and Lipi's local font cache (`%APPDATA%\lipi_pdf_editor\fonts`). If a font is missing, Lipi offers to search and download it (Google Fonts) or browse a local `.ttf`/`.otf` file, installing to Windows Fonts or falling back to Lipi's local cache.
- **Add Text (`Add Text`)** — click directly on the page to type inline, or type in the toolbar to place formatted text with a live cursor preview. Clicking outside a non-empty text box commits cleanly without spawning a new box (blank boxes still let you reposition).
- **Click-to-Edit Added &amp; Edited Text** — clicking any text added or edited by Lipi PDF Editor (both live in the current session and after saving &amp; reopening, including on image-based pages) immediately activates **Edit Text** mode with full formatting controls.
- **One-Click Delete for Selected Text** — a red **Delete** button appears right before `Added Text` / font label in the formatting bar to remove the selected text box (with Undo/Revert support and zero unused font embedding when deleting PDF text runs).
- **Shared Formatting Toolbar** (works in both `Edit Text` and `Add Text`):
  - **Style presets** (`Normal text`, `Title`, `Subtitle`, `Heading 1`, `Heading 2`, `Heading 3`) with live-scaled previews
  - **Searchable font family picker** across installed Windows & cached fonts
  - **Font size stepper** (`−`, numeric input, `+`, 4–144 pt)
  - **Bold (`B`), Italic (`I`), Underline (`U`), Strikethrough (`S`)** (resolves bold/italic font files with faux-bold stroke and oblique shear fallbacks on export)
  - **Color pickers** — 50 text color swatches, 18 highlight swatches, a dedicated **Custom RGB / Hex (`#RRGGBB`)** color screen, and a **Pick from PDF** eyedropper loupe
  - **Alignment** (`Left`, `Center`, `Right`), **Line spacing** (`1.0`–`2.0`), **Bulleted & Numbered lists** (with automatic Enter continuation), **Decrease / Increase indent**, and **Clear formatting**
- **Interactive Text Boxes** — opens at the original line width without unexpected wrapping, includes drag-to-resize handles (right, bottom, corner), a **`⋮⋮ Move`** handle to reposition anywhere on the page, and commits cleanly on outside click, `Ctrl+Enter`, or `Apply` (`Esc` cancels).

### Image Editing & Photoshop-Style Adjustments
- **Insert & Paste Images** — load PNG/JPG files or paste directly from the clipboard with **`Ctrl+V`** (keeps actual size when it fits inside the visible PDF window, or scales down proportionally to fit).
- **Transform & Blend** — drag to move, resize with 8 handles (`Shift` locks aspect ratio), rotate from outside corners (`Shift` snaps to 15°), adjust opacity, switch between **Normal** and **Multiply** blend modes, and **Copy to All Pages**.
- **7 Non-Destructive Image Adjustments** with live preview and undo:
  - Brightness/Contrast
  - Levels (`Ctrl+L`)
  - Curves (`Ctrl+M`)
  - Exposure
  - Vibrance
  - Hue/Saturation (`Ctrl+U`)
  - Color Balance (`Ctrl+B`)

### Shapes &amp; Vector Drawing
- **Add Shape (`Add Shape`)** — 7-column visual gallery next to **Insert Image** with **23 crisp vector shapes**: Line, Curve, Oval, Rectangle, Rounded Rect, Polygon, Triangle, Right Triangle, Diamond, Pentagon, Hexagon, Right/Left/Up/Down Arrows, 4/5/6-Point Stars, Rounded/Oval/Cloud Callouts, Heart, and Lightning.
- **Full Shape Editing &amp; Vector PDF Export** — drag to draw (`Shift` locks proportion or snaps `Line` to 45°), click to insert at a default size, swap shape type live, adjust **stroke color &amp; width**, toggle **fill color**, set **opacity (0–100%)**, resize with 8 rotated handles, rotate from outside corners (`Shift` snaps 15°), **Copy to All Pages**, or delete (`Delete Shape` / `×` / `Del`). Exports as sharp, infinitely scalable PDF vectors with transparency.

### Annotation & Painting Tools
- **Highlight** — translucent highlighter with soft partial erasing via the Eraser tool.
- **Color Brush** — adjustable size/smoothness with **`Alt` / Pick Color from PDF** eyedropper loupe.
- **Clone Brush** — clone pixels seamlessly from a chosen source point to touch up scanned areas.
- **Eraser** — softly erase paint strokes, inserted images, and highlights.
- **Per-Page Undo** (`Ctrl+Z`) across edits.

### Pages, Multi-Tab Workspace & Documents
- **Create New PDF (`Ctrl+N`)** — from the start screen or `File → Create New PDF` to create a blank editable A4 PDF.
- **Open & Open Recent (`File → Open Recent ▸`)** — supports multi-file drag-and-drop, password-protected PDF unlocking, and persistent recent file history (up to 12 files, stored in `%APPDATA%\lipi_pdf_editor\recent_files.txt`).
- **Re-Editable Saves** — pressing **Save** writes baked edits cleanly to disk while keeping every inserted image, text edit, annotation, and adjustment live and re-editable.
- **Multi-Tab Editing** — open multiple PDFs side by side with truncated tab labels, horizontal scroll navigation, `Ctrl+Tab` / `Ctrl+Shift+Tab` switching, and unsaved-changes confirmation prompts when closing tabs or exiting.
- **Pages Sidebar**:
  - **Drag and drop** page cards up/down to reorder with a live drop-indicator line
  - **`Shift+Click`** range selection and **`Ctrl+Click`** toggle multi-selection
  - Top controls: `↑`, `↓`, `⟲ 90°`, `⟳ 90°`, `All ⟳`, and **`Rotate`** (active when one or more pages are selected)
  - Bottom controls: blue **`+`** button (add blank page), **`Duplicate`**, and **`Delete Page` / `Delete Pages (N)`**

### Offline Search, OCR &amp; Text Selection
- **Search (`Ctrl+F` or magnifying glass between `Info` and `?`)** — case-insensitive search across all pages with match counter (`2 of 15`), `‹ Prev` / `Next ›` (`Enter` / `Shift+Enter`), auto-scroll, and yellow/orange highlight boxes over matched words.
- **100% Offline OCR (Scanned / Image-Based PDFs)** — uses Windows Native OCR (`Windows.Media.Ocr`) with zero downloads or extra bloat. Automatically activates with a live progress dialog (`Reading page X of Y...` + **Cancel**) when clicking **`Select/Apply`**, **`Edit Text`**, or **`Search`** on a scanned PDF, and caches results per document in memory.
- **Character-Level Read-Only Text Selection &amp; Copy** — drag across vector text or read-only OCR text like a text editor, double-click to select a word, `Ctrl+A` to select the page, and copy via **`Ctrl+C`** or the floating **`Copy`** pill (`Read-only OCR` badge shown for scanned picture text).

### Printing, Compression, Security & Theme
- **Compress PDF (`Compress` toolbar button / `File → Compress PDF...`)** — 100% offline PDF compression powered by a built-in Baseline JPEG encoder:
  - Adjustable **DPI (`50`–`300`)**, **Image quality (`10`–`100%`)**, and quick presets (`Smallest`, `Balanced`, `High Quality`, `Clean Scan`)
  - **Desaturate (Grayscale)** single-channel output, **Remove shadows** (evens out uneven camera lighting), **Remove noise / whiten background** (edge-preserving despeckle), and **Crisp scan** contrast boost
  - Live **Before / After** thumbnail preview, estimated size savings (`-XX%`), background progress bar, saves as `*-compressed.pdf` (or custom **Save As...**), and optionally opens the compressed copy when done
- **Unlock PDF Permanently** — toolbar button shown for password-protected PDFs; confirms permanent password removal, saves an `*-unlocked.pdf` copy, closes the locked tab without warnings, and opens the unlocked copy immediately
- **In-App Printing (`File → Print...`, `Ctrl+P`)** — renders baked pages via `hayro` at 200 DPI and prints directly to any installed Windows printer (supports page ranges like `1-3, 5`, copies, Auto/Portrait/Landscape orientation, and Fit to Page / Actual Size — works even when Lipi PDF Editor is set as the default PDF viewer).
- **Digital Signatures** — inspects embedded PDF signatures, manages trusted certificates, and optionally bakes clean verified green-tick badges when saving.
- **Light & Dark Mode** — top-right split toggle switch with distinct shaded toolbar/tab/sidebar rows.
- **Help / About & GitHub Updates** — `?` button next to the theme toggle showing version, developer info, **Contact the Developer**, manual **Check for Updates**, and an optional **Check for updates at startup** checkbox (unchecked by default). When an update is found, a prompt displays the version and **Update notes** and asks permission before downloading (`Don't remind me` / `Remind me later` / `Update` when startup check is ON), with proper UAC elevation, dirty-file save warnings, and automatic relaunch.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+N` | Create new blank PDF |
| `Ctrl+O` | Open PDF |
| `Ctrl+S` | Save |
| `Ctrl+Shift+S` | Save As |
| `Ctrl+P` | Print PDF |
| `Ctrl+F` | Search text in PDF (triggers offline OCR on scanned PDFs) |
| `Ctrl+C` / `Ctrl+A` | Copy selected text / Select all text on page (in `Select/Apply` or OCR `Edit Text`) |
| `Ctrl+W` | Close active tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / Previous tab |
| `Ctrl+Z` | Undo last edit on page |
| `Ctrl+V` | Paste clipboard image |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / reset (`Ctrl+Wheel` zooms too) |
| `Page Up` / `Page Down` | Previous / Next page |
| `[` / `]` | Decrease / Increase brush, clone, or eraser size |
| `Ctrl+L` / `Ctrl+M` / `Ctrl+U` / `Ctrl+B` | Levels / Curves / Hue-Saturation / Color Balance (when an image is selected) |
| `Arrow Keys` (`Shift` for 10 pt) | Nudge selected image or shape |
| `Delete` / `Backspace` | Delete selected image or shape |
| `Enter` / `Ctrl+Enter` | Commit active text edit / adjustment or unselect image / shape |
| `Esc` | Cancel active edit, color picker, or dialog |

---

## Installation (Windows)

Download and run [**LipiPDFEditor-Setup-1.0.8.exe (Latest)**](https://github.com/n2roy/lipi_pdf_editor/raw/master/installer/LipiPDFEditor-Setup-1.0.8.exe) (or pick a version from the [Download table](#download-windows-installer) at the top):
- Optional Desktop and Start Menu shortcuts with the Lipi app icon
- Adds **Open with Lipi PDF Editor** to the `.pdf` right-click menu
- Registers Lipi PDF Editor in Windows **Open With** and **Default Apps**

---

## Building from Source

### Prerequisites
- [Rust toolchain](https://rustup.rs/) (edition 2024) on Windows
- Optional: [Inno Setup 6](https://jrsoftware.org/isinfo.php) (preferred) or [NSIS](https://nsis.sourceforge.io/) to package the Windows installer

### Commands

```powershell
# Run in debug mode (dependencies are pre-optimized at opt-level = 2)
cargo run

# Run the unit test suite
cargo test

# Build optimized release binary (target\release\lipi_pdf_editor.exe)
cargo build --release

# Build release binary + Windows installer (installer\LipiPDFEditor-Setup-1.0.8.exe)
powershell -NoProfile -ExecutionPolicy Bypass -File installer\build_installer.ps1
```

---

## Tech Stack & Project Structure

Built with **Rust (2024 edition)** and:
- **`eframe` / `egui` `0.38.1`** — native UI and DPI-independent vector icons
- **`hayro` `0.10.0`** — fast PDF page rendering and print rasterization
- **`lopdf` `0.48.0`** — PDF parsing, content-stream editing, font embedding, and saving
- **`ttf-parser` `0.25.1`** — TrueType/OpenType metrics, glyph IDs, and font scanning
- **`rfd` `0.18.0`** — native open/save file dialogs
- **`arboard` `3.7.0`** — clipboard image pasting

```text
src/
├── main.rs             # App entry point, window icon, CLI PDF arguments
├── app.rs              # UI layout, multi-tab workspace, tools, inline text editor, modals
├── icons.rs            # Vector toolbar & formatting icons
├── text_format.rs      # Shared Word/Docs formatting model, palettes, hex & wrap helpers
├── font_manager.rs     # Windows/cache font index & Google Fonts lookup/download
├── pdf_text_edit.rs    # PDF text extraction, operator stripping & Type0 TTF embedding
├── pdf_doc.rs          # Document model, re-editable save/bake pipeline, page operations
├── renderer.rs         # Cached hayro page & thumbnail renderer + live preview overrides
├── shapes.rs           # 23 vector shapes, gallery icons, triangulation, hit-testing & PDF ops
├── image_adjust.rs     # Photoshop-style pixel adjustment pipeline
├── image_adjust_ui.rs  # Adjustment dialogs, histogram, and Curves spline editor
├── print_dialog.rs     # In-app Windows print dialog & .NET PrintDocument worker
├── signature.rs        # Digital signature inspection & local trust store
└── updater.rs          # Background GitHub Releases update checker
```

---

## Developer

- **Author:** [n2roy](https://github.com/n2roy)
- **Repository:** [github.com/n2roy/lipi_pdf_editor](https://github.com/n2roy/lipi_pdf_editor)
- **Releases:** [github.com/n2roy/lipi_pdf_editor/releases](https://github.com/n2roy/lipi_pdf_editor/releases)
