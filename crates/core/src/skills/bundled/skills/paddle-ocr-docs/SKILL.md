---
name: paddle-ocr-docs
description: "Local PaddleOCR ONNX models & dc-ocr-worker guide (PP-OCRv6, PP-DocLayoutV4, seal unwrapping, SLANet_plus tables, PP-FormulaNet_plus-S LaTeX): use when batch-processing PDFs/images/tables/seals/formulas with Python or dc-ocr-worker, locating local ONNX models, or downloading/installing OCR models and runtimes"
user-invocable: true
---

# DeepSeek Code Local OCR (`dc-ocr-worker`) Guide

DeepSeek Code runs local PaddleOCR ONNX models via the standalone `dc-ocr-worker` subprocess (`dc-ocr-worker.exe` on Windows, `dc-ocr-worker` on Linux/macOS) backed by ONNX Runtime 1.22.0 — zero Python/PaddlePaddle required, and all local `.onnx` models can also be reused directly from Python.

## 1. Directory Layout (OS-Aware)

Place the worker binary and `ocr/` folder side by side (e.g. `D:\bin\` on Windows, `/usr/local/bin` or the portable CLI directory on Linux/macOS):

```text
<install-dir>/
├── dcl(.exe)
├── dc-ocr-worker(.exe)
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
        ├── onnxruntime.dll / libonnxruntime.so / libonnxruntime.dylib          # Required (ORT 1.22.0)
        ├── onnxruntime_providers_shared.dll                                    # Required on Windows
        ├── pdfium.dll / libpdfium.so / libpdfium.dylib                         # Optional (scanned PDFs)
        └── pdfium-win-x64.tgz                                                  # Windows offline archive proof
```

Missing optional models are silently skipped and never break basic OCR.

## 2. How to Use via Built-in Tools (`Read` & `OcrImage`)

### Scanned PDFs (`Read`)
- Text-layer PDFs return extracted text directly without starting `dc-ocr-worker`.
- Scanned PDF pages automatically run local OCR with `use_doc_ori: true` and `use_layout: true`, and automatically trigger seal / table / formula recognition whenever `PP-DocLayoutV4` detects `seal`, `table`, `display_formula`, or `inline_formula` regions and the corresponding optional models are installed.
- Upright rendered page PNGs are cached at `<data-dir>/cache/ocr/<pdf-sha256>/pNNNN_dpiNNN.png` and referenced in `--- Page N (OCR from <image_path>) ---`.

### Images (`OcrImage`)
`OcrImage` wraps `dc-ocr-worker` directly. Load with `ToolLoad(names: ["OcrImage"])` and call:
```json
{
  "path": "path/to/image.png",
  "auto_rotate": true,
  "use_layout": true,
  "scale": 1
}
```
Pass `use_layout: true` to automatically dispatch detected seal / table / formula regions; or pass `use_seal: true` / `use_table: true` / `use_formula: true` without `use_layout` on a pre-cropped image.

## 3. Direct `dc-ocr-worker` CLI & Framing

```powershell
# Windows
dc-ocr-worker.exe `
  --model-dir D:\bin\ocr\models `
  --ort-dll D:\bin\ocr\runtime\onnxruntime.dll `
  --pdfium-dll D:\bin\ocr\runtime\pdfium.dll `
  --threads 2 --backend auto
```

```bash
# Linux / macOS
./dc-ocr-worker \
  --model-dir ./ocr/models \
  --ort-dll ./ocr/runtime/libonnxruntime.so \
  --pdfium-dll ./ocr/runtime/libpdfium.so \
  --threads 2 --backend auto
```

Wire protocol over stdin/stdout:
- **Request frame**: `u32le(header_len) + u32le(payload_len) + UTF-8 JSON header + raw image bytes` (empty payload for `op: "ocr_pdf_page"`).
- **Response**: zero or more `{"type":"progress",...}` JSON lines followed by one final JSON line (`ok`, `text`, `lines`, `pipeline_stages`, `layout_regions`, `seal_lines`, `tables`, `formulas`, `saved_image_path`).

### Useful Environment Variables
- `DC_OCR_WORKER` / `DC_OCR_MODEL_DIR` / `DC_OCR_ORT_DLL` / `DC_OCR_PDFIUM_DLL`: override discovered paths.
- `DC_OCR_PDF_CACHE_DIR`: override `<data-dir>/cache/ocr`.
- `DC_OCR_SEAL_MODEL`: `auto` (default: `server` on desktop, `mobile` on Android/Termux/proot), `server`, or `mobile`.
- `DC_OCR_BACKEND`: `auto`, `cpu`, `cuda`, `directml`, `openvino`, or `npu`.
- `DC_OCR_THREADS` / `DC_OCR_TIER` (`low` | `standard` | `accelerated`) / `DC_OCR_TIMEOUT_MS` / `DC_OCR_IDLE_TIMEOUT_MS`.

## 4. Python Integration Templates

### Option A (Recommended): Call `dc-ocr-worker` from Python
Reuses all Rust pre/post-processing (DBNet, CTC, D²RO layout order, polar seal unwrapping, SLANet HTML, FormulaNet BPE decoding) with zero extra Python ML dependencies:

```python
import json, os, platform, struct, subprocess
from pathlib import Path

def call_ocr_worker(worker_path: str, model_dir: str, runtime_dir: str, req: dict, image_bytes: bytes = b"") -> dict:
    is_win = platform.system() == "Windows"
    ort_name = "onnxruntime.dll" if is_win else ("libonnxruntime.dylib" if platform.system() == "Darwin" else "libonnxruntime.so")
    pdfium_name = "pdfium.dll" if is_win else ("libpdfium.dylib" if platform.system() == "Darwin" else "libpdfium.so")

    cmd = [worker_path, "--model-dir", model_dir, "--ort-dll", str(Path(runtime_dir) / ort_name)]
    pdfium = Path(runtime_dir) / pdfium_name
    if pdfium.is_file():
        cmd += ["--pdfium-dll", str(pdfium)]

    header = json.dumps(req, ensure_ascii=False).encode("utf-8")
    frame = struct.pack("<II", len(header), len(image_bytes)) + header + image_bytes

    env = os.environ.copy()
    env["ORT_DYLIB_PATH"] = str(Path(runtime_dir) / ort_name)
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    out, err = proc.communicate(frame, timeout=120)
    for line in out.decode("utf-8", errors="replace").splitlines():
        if not line.strip():
            continue
        msg = json.loads(line)
        if "ok" in msg:
            return msg
    raise RuntimeError(f"dc-ocr-worker failed (code={proc.returncode}): {err.decode('utf-8', errors='replace')}")

# Example 1: OCR a scanned PDF page with layout + auto seal/table/formula
resp = call_ocr_worker(
    worker_path=r"D:\bin\dc-ocr-worker.exe",
    model_dir=r"D:\bin\ocr\models",
    runtime_dir=r"D:\bin\ocr\runtime",
    req={"id": 1, "op": "ocr_pdf_page", "pdf_path": r"D:\docs\scan.pdf", "page": 1, "use_doc_ori": True, "use_layout": True},
)
print(resp["text"], resp.get("seal_lines"), resp.get("tables"), resp.get("formulas"))

# Example 2: OCR an image file
img_bytes = Path(r"D:\docs\crop.png").read_bytes()
resp = call_ocr_worker(
    worker_path=r"D:\bin\dc-ocr-worker.exe",
    model_dir=r"D:\bin\ocr\models",
    runtime_dir=r"D:\bin\ocr\runtime",
    req={"id": 2, "op": "ocr", "use_doc_ori": True, "use_layout": True},
    image_bytes=img_bytes,
)
```

### Option B: Load Local `.onnx` Models Directly with `onnxruntime`
When you need custom preprocessing (e.g., removing a red stamp channel before recognition):

```python
import numpy as np, onnxruntime as ort
from PIL import Image

# Example: run PP-DocLayoutV4.onnx directly
sess = ort.InferenceSession(r"D:\bin\ocr\models\PP-DocLayoutV4.onnx", providers=["CPUExecutionProvider"])
im = Image.open("page.png").convert("RGB")
orig_w, orig_h = im.size
arr = np.asarray(im.resize((800, 800), Image.BILINEAR), dtype=np.float32) / 255.0
inp = np.transpose(arr, (2, 0, 1))[None, ...]
outputs = sess.run(None, {
    "im_shape": np.array([[800.0, 800.0]], dtype=np.float32),
    "image": inp,
    "scale_factor": np.array([[800.0 / orig_h, 800.0 / orig_w]], dtype=np.float32),
})
# outputs[0]: [300, 10] -> [cls_id, score, x1, y1, x2, y2, x3, y3, x4, y4]
```

## 5. Downloading Models & Runtimes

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

### Runtime Libraries
- **ONNX Runtime 1.22.0**: Extract `onnxruntime.dll` + `onnxruntime_providers_shared.dll` (Windows), `libonnxruntime.so` (Linux), or `libonnxruntime.dylib` (macOS) into `ocr/runtime/`.
- **PDFium (`chromium/8179` non-V8)**: Download from `bblanchon/pdfium-binaries` tag `chromium/8179`; on Windows place both `pdfium-win-x64.tgz` and extracted `pdfium.dll` in `ocr/runtime/`.

### Packaging for Release Builds
```powershell
node scripts/prepare-ocr-package.mjs --from D:\bin\ocr
```
