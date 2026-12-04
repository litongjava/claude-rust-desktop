---
name: ppocrv6-small-ctc-space
description: RapidOCR v3.10.0 的 PP-OCRv6_rec_small ONNX 不能直接用内嵌词表下标解码；要分别补 CTC blank 和尾部 ASCII 空格。
---

## Symptom

识别模型输出正常，但逐时间步解码时，含空格的日志或报错可能在 ID 18709 处越界。把所有越界 ID 当作 blank 会让词间空格悄悄消失。

## Cause

RapidOCR v3.10.0 的 `PP-OCRv6_rec_small.onnx` 输出有 18,710 类；它的 `character` metadata 只有 18,708 行，既不包含 CTC blank，也不包含 ASCII 空格。只在首位插入 blank 的表长为 18,709，最大有效下标仍是 18708。

## Fix

对这个固定工件逐行读取 `character`，不修剪词条；按 `[blank] + 字典项 + [" "]` 构表，初始化时验证表长等于输出类别数。解码时先折叠相邻相同 ID，再跳过 blank（ID 0）；末尾的空格（ID 18709）是有效字符。不要用旧 OCR 版本的外置字典替换它。

## Verification

对 SHA-256 为 `6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884` 的工件，本机 ORT 1.31.0 CPU 实读输出类别数和 metadata：不加尾部空格时访问 18709 确实越界；补齐后该 ID 映射到 ASCII 空格。对本地绘制、已裁行的 `Error E0425`、`编译失败 E0425` 和 `C:\src\lib.rs:42` 逐字符对照均正确。这是识别头验证，不是截图检测或普通 PC 端到端性能测试。
