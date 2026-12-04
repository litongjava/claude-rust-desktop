---
name: pdfium-custom-document-with-rust-file
description: PDF OCR on Windows must open documents through FPDF_LoadCustomDocument over std::fs::File; the ANSI path API fails on Chinese paths and the document must be closed per request.
---

## Symptom

A dynamically loaded `pdfium` rendered nothing for PDFs whose path contained Chinese
characters, and a straightforward `FPDF_LoadDocument(path_ptr)` implementation would
also have kept the user's file open after the page was rendered.

## Cause

`FPDF_LoadDocument(const char*)` treats the path as the system ANSI codepage on Windows,
so `河南省自然资源厅/报告.pdf` is unopenable. Rust's `Path` is UTF-8 and `File::open`
uses the native UTF-16 API, but pdfium only accepts its own file-access struct.

## Fix

Declare `FPDF_FILEACCESS { m_FileLen: c_ulong, m_GetBlock, m_Param }` with a
`#[repr(C)]` struct and pass the address of a `FileAccess { file: &File, length }` as
`m_Param`. The `GetBlock` callback fills each requested block through an exact-read
loop over `FileExt::seek_read` (Windows) or `read_at` (Unix): it advances the offset
across short reads, retries `ErrorKind::Interrupted`, treats an unexpected `Ok(0)` as
an error, and returns 1 only when the whole block is filled. Keep the
`File` alive for the whole document, call `FPDF_ClosePage` after each render and
`FPDF_CloseDocument` before returning. `m_FileLen` must fit `c_ulong` (32-bit on
Windows). Load the library with `libloading` and initialize `FPDF_InitLibrary` exactly
once in the single-threaded worker; call `FPDF_DestroyLibrary` in `Drop`.

## Verification

`cargo test -p deepseek-code-ocr-worker` covers the block callback (including the
past-end refusal), the exact-read loop (short reads resume at the right offset,
`Interrupted` is retried, a premature EOF is an error) and the missing-library
message. The end-to-end real-worker test
`a_missing_pdfium_is_reported_without_breaking_image_ocr` covers discovery failure. No
real `pdfium.dll` was available, so actual rendering of a `/Rotate 270` Chinese-path PDF
remains unverified.
