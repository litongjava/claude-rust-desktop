---
name: paddle-ocr-docs
description: "Guide to using DeepSeek Code's local dc-ocr-worker.exe (PP-OCRv6, PP-DocLayoutV4, seal unwrapping, SLANet_plus tables, PP-FormulaNet_plus-S LaTeX) and downloading/installing ONNX models and runtimes"
user-invocable: true
---

# DeepSeek Code Local OCR (`dc-ocr-worker.exe`) Guide

DeepSeek Code runs local PaddleOCR ONNX models via the standalone `dc-ocr-worker.exe` subprocess (CPU / optional EP via ONNX Runtime 1.22.0, zero Python/PaddlePaddle required).

## 1. Directory Layout

Place the worker binary and `ocr/` folder side by side (e.g. under `D:\bin\` or the portable CLI directory):

```text
<install-dir>/
├── dcl.exe
├── dc-ocr-worker.exe
└── ocr/
    ├── models/
    │   ├── PP-OCRv6_det_small.onnx              # Required: text detection (9.9 MB)
    │   ├── PP-OCRv6_rec_small.onnx              # Required: text recognition (21.2 MB)
    │   ├── PP-LCNet_x1_0_doc_ori.onnx           # Optional: 0/90/180/270 whole-page orientation (6.8 MB)
    │   ├── PP-LCNet_x0_25_textline_ori.onnx     # Optional: 0/180 per-line orientation (1.0 MB)
    │   ├── UVDoc.onnx                           # Optional: curved/warped page flattening (31.7 MB)
    │   ├── PP-DocLayoutV4.onnx                  # Optional: 25-class layout + reading order (136.9 MB)
    │   ├── PP-OCRv4_server_seal_det.onnx        # Optional: curved seal detection - desktop (113.4 MB)
    │   ├── PP-OCRv4_mobile_seal_det.onnx        # Optional: curved seal detection - Android/proot (4.7 MB)
    │   ├── SLANet_plus.onnx                     # Optional: table structure -> HTML (7.8 MB)
    │   ├── table_structure_dict_ch.txt          # Optional: table structure vocab (578 B; built-in fallback)
    │   ├── PP-FormulaNet_plus-S.onnx            # Optional: formula -> LaTeX (231.9 MB)
    │   └── unimernet_tokenizer.json             # Optional: formula BPE vocab (2.1 MB)
    └── runtime/
        ├── onnxruntime.dll                      # Required (Win x64 1.22.0)
        ├── onnxruntime_providers_shared.dll     # Required (Win x64 1.22.0)
        ├── pdfium.dll                           # Optional (required for scanned PDF rendering)
        └── pdfium-win-x64.tgz                   # Required beside pdfium.dll for offline archive verification
```

Missing optional models are silently skipped and never break basic OCR.

## 2. How to Use via Built-in Tools (`Read` & `OcrImage`)

### Scanned PDFs (`Read`)
- Text-layer PDFs return extracted text directly without starting `dc-ocr-worker.exe`.
- Scanned PDF pages automatically run local OCR with:
  - `use_doc_ori`: enabled by default (auto-rotates sideways/upside-down scans).
  - `use_layout`: enabled by default (`true`; pass `"use_layout": false` to disable).
  - `use_seal`: optional (`false` by default) — detects and unwraps circular/curved stamps, appending a `[Seal]` section.
  - `use_table`: optional (`false` by default) — recognizes tables into `[Table]` `<table>...</table>` HTML blocks.
  - `use_formula`: optional (`false` by default) — recognizes formulas into `[Formula]` LaTeX blocks.
- When `use_layout: true` is active, `seal` / `table` / `formula` models only run on matching layout regions (`seal`, `table`, `display_formula`, `inline_formula`), avoiding false positives on plain text pages.
- Per-page PDF OCR cache is stored at `<data-dir>/cache/ocr/<pdf-sha256>/pNNNN_dpiNNN[_layout][_seal][_table][_formula]_v3.json` (override with `DC_OCR_PDF_CACHE_DIR`).

### Images (`OcrImage`)
Load with `ToolLoad(names: ["OcrImage"])` and call:
```json
{
  "path": "path/to/image.png",
  "auto_rotate": true,
  "use_layout": true,
  "use_seal": true,
  "use_table": true,
  "use_formula": true,
  "scale": 1
}
```
Returns `text`, `lines`, `pipeline_stages`, and (when present) `layout_regions`, `seal_lines`, `tables`, and `formulas`.

## 3. Direct `dc-ocr-worker.exe` CLI & Framing

```powershell
dc-ocr-worker.exe `
  --model-dir D:\bin\ocr\models `
  --ort-dll D:\bin\ocr\runtime\onnxruntime.dll `
  --pdfium-dll D:\bin\ocr\runtime\pdfium.dll `
  --threads 2 --backend auto
```

Wire protocol over stdin/stdout:
- **Request frame**: `u32le(header_len) + u32le(payload_len) + UTF-8 JSON header + raw image bytes` (empty payload for `op: "ocr_pdf_page"`).
- **PDF page JSON header example**:
  ```json
  {
    "id": 1,
    "op": "ocr_pdf_page",
    "pdf_path": "D:\\docs\\scan.pdf",
    "page": 1,
    "use_doc_ori": true,
    "use_layout": true,
    "use_seal": true,
    "use_table": true,
    "use_formula": true
  }
  ```
- **Response**: zero or more `{"type":"progress",...}` JSON lines followed by one final response JSON line (`ok`, `text`, `lines`, `pipeline_stages`, `layout_regions`, `seal_lines`, `tables`, `formulas`).

### Useful Environment Variables
- `DC_OCR_WORKER` / `DC_OCR_MODEL_DIR` / `DC_OCR_ORT_DLL` / `DC_OCR_PDFIUM_DLL`: override discovered paths.
- `DC_OCR_PDF_CACHE_DIR`: override `<data-dir>/cache/ocr`.
- `DC_OCR_SEAL_MODEL`: `auto` (default: `server` on desktop, `mobile` on Android/Termux/proot), `server`, or `mobile`.
- `DC_OCR_BACKEND`: `auto`, `cpu`, `cuda`, `directml`, `openvino`, or `npu`.
- `DC_OCR_THREADS` / `DC_OCR_TIER` (`low` | `standard` | `accelerated`) / `DC_OCR_TIMEOUT_MS` / `DC_OCR_IDLE_TIMEOUT_MS`.

## 4. Downloading Models & Runtimes

### Required Core Models (PP-OCRv6 Small, RapidOCR v3.10.0)
Download from ModelScope `RapidAI/RapidOCR` (`v3.10.0`, `onnx/PP-OCRv6/`):
- `PP-OCRv6_det_small.onnx` (9,929,594 B, SHA-256 `090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f`)
- `PP-OCRv6_rec_small.onnx` (21,234,383 B, SHA-256 `6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884`)

### Optional Models (Direct Download Commands)
```powershell
$m = "D:\bin\ocr\models"
New-Item -ItemType Directory -Force $m | Out-Null

# 1. Document orientation (0/90/180/270) & text-line orientation (0/180)
curl.exe -L --fail -o "$m\PP-LCNet_x1_0_doc_ori.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/pp-lcnet_x1_0_doc_ori.onnx"
curl.exe -L --fail -o "$m\PP-LCNet_x0_25_textline_ori.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/pp-lcnet_x0_25_textline_ori.onnx"

# 2. Curved page unwarping (UVDoc)
curl.exe -L --fail -o "$m\UVDoc.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/uvdoc.onnx"

# 3. Document layout analysis (PP-DocLayoutV4, 25 classes + D2RO reading order)
curl.exe -L --fail -o "$m\PP-DocLayoutV4.onnx" "https://modelscope.cn/models/PaddlePaddle/PP-DocLayoutV4_onnx/resolve/master/inference.onnx"

# 4. Seal detection (choose server for desktop, mobile for Android/proot, or both)
curl.exe -L --fail -o "$m\PP-OCRv4_server_seal_det.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/pp-ocrv4_server_seal_det.onnx"
curl.exe -L --fail -o "$m\PP-OCRv4_mobile_seal_det.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/pp-ocrv4_mobile_seal_det.onnx"

# 5. Table structure recognition (SLANet_plus -> HTML)
curl.exe -L --fail -o "$m\SLANet_plus.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/slanet_plus.onnx"
curl.exe -L --fail -o "$m\table_structure_dict_ch.txt" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/table_structure_dict_ch.txt"

# 6. Formula recognition (PP-FormulaNet_plus-S -> LaTeX)
curl.exe -L --fail -o "$m\PP-FormulaNet_plus-S.onnx" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/pp-formulanet_plus-s.onnx"
curl.exe -L --fail -o "$m\unimernet_tokenizer.json" "https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/unimernet_tokenizer.json"
```

### Runtime DLLs (Windows x64)
- **ONNX Runtime 1.22.0**: Extract `runtimes/win-x64/native/onnxruntime.dll` and `onnxruntime_providers_shared.dll` from NuGet `Microsoft.ML.OnnxRuntime` `1.22.0` into `ocr/runtime/`.
- **PDFium (`chromium/8179` non-V8)**: Download `pdfium-win-x64.tgz` from `bblanchon/pdfium-binaries` tag `chromium/8179`, place the `.tgz` in `ocr/runtime/`, and extract `bin/pdfium.dll` beside it.

### Packaging for Release Builds
Assemble and hash-verify `ocr-package/{models,runtime}` from a local download folder:
```powershell
node scripts/prepare-ocr-package.mjs --from D:\bin\ocr
```
