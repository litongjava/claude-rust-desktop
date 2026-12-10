//! Tests for the local OCR service.
//!
//! The end-to-end cases need the optional OCR package (worker binary, ONNX
//! artifacts and `onnxruntime.dll`). Set `DC_OCR_TEST_WORKER`,
//! `DC_OCR_TEST_MODEL_DIR` and `DC_OCR_TEST_ORT_DLL` to run them; without the
//! package the test reports that it skipped instead of failing. `DC_OCR_TEST_IMAGE`
//! overrides the built-in `tests/fixtures/ocr-e0425.png` sample.

use base64::Engine as _;
use deepseek_code_core::ocr::{OcrConfig, OcrOptions, OcrService};
use deepseek_code_ocr_protocol::Region;
use std::path::PathBuf;
use std::time::Duration;

fn test_config() -> Option<OcrConfig> {
    let worker = PathBuf::from(std::env::var_os("DC_OCR_TEST_WORKER")?);
    let model_dir = PathBuf::from(std::env::var_os("DC_OCR_TEST_MODEL_DIR")?);
    let ort_dll = std::env::var_os("DC_OCR_TEST_ORT_DLL").map(PathBuf::from);
    Some(OcrConfig {
        worker,
        model_dir,
        ort_dll,
        timeout: Duration::from_secs(60),
        threads: 2,
        source_cache: None,
        ..OcrConfig::default()
    })
}

fn sample_png() -> Option<Vec<u8>> {
    match std::env::var_os("DC_OCR_TEST_IMAGE") {
        Some(path) => std::fs::read(path).ok(),
        None => {
            // A deterministic sample: the first line is `error[E0425]...` and
            // the last says `did you mean`, so a crop can prove it excludes
            // the other lines.
            std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/ocr-e0425.png"),
            )
            .ok()
        }
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    (bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n")).then(|| {
        (
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
        )
    })
}

/// The same sample turned 90 degrees counter-clockwise, so an explicit
/// clockwise rotation restores it.
fn sideways_png() -> Option<Vec<u8>> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ocr-e0425-sideways.png"),
    )
    .ok()
}

#[tokio::test]
async fn missing_worker_reports_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let service = OcrService::new(OcrConfig {
        worker: dir.path().join("absent-worker.exe"),
        model_dir: dir.path().to_path_buf(),
        ort_dll: None,
        timeout: Duration::from_secs(2),
        threads: 1,
        source_cache: None,
        ..OcrConfig::default()
    });
    let error = service.recognize(b"png-bytes").await.unwrap_err();
    assert_eq!(
        error.code,
        deepseek_code_ocr_protocol::ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn empty_image_is_rejected_before_starting_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let service = OcrService::new(OcrConfig {
        worker: dir.path().join("absent-worker.exe"),
        model_dir: dir.path().to_path_buf(),
        ort_dll: None,
        timeout: Duration::from_secs(2),
        threads: 1,
        source_cache: None,
        ..OcrConfig::default()
    });
    let error = service.recognize(b"").await.unwrap_err();
    assert_eq!(
        error.code,
        deepseek_code_ocr_protocol::ErrorCode::UnsupportedInput
    );
}

#[tokio::test]
async fn an_invalid_rotation_is_rejected_before_starting_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let service = OcrService::new(OcrConfig {
        worker: dir.path().join("absent-worker.exe"),
        model_dir: dir.path().to_path_buf(),
        ort_dll: None,
        timeout: Duration::from_secs(2),
        threads: 1,
        source_cache: None,
        ..OcrConfig::default()
    });
    for degrees in [45u16, 360] {
        let error = service
            .recognize_with(
                b"png-bytes",
                OcrOptions {
                    rotate: Some(degrees),
                    ..OcrOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            deepseek_code_ocr_protocol::ErrorCode::UnsupportedInput,
            "{degrees}"
        );
        assert!(error.message.contains("0, 90, 180 or 270"), "{degrees}");
    }
}

#[tokio::test]
async fn oversized_image_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let service = OcrService::new(OcrConfig {
        worker: dir.path().join("absent-worker.exe"),
        model_dir: dir.path().to_path_buf(),
        ort_dll: None,
        timeout: Duration::from_secs(2),
        threads: 1,
        source_cache: None,
        ..OcrConfig::default()
    });
    let bytes = vec![0u8; deepseek_code_ocr_protocol::MAX_IMAGE_BYTES + 1];
    let error = service.recognize(&bytes).await.unwrap_err();
    assert_eq!(
        error.code,
        deepseek_code_ocr_protocol::ErrorCode::LimitExceeded
    );
}

#[tokio::test]
async fn packaged_worker_recognizes_a_screenshot_and_caches_the_result() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(config);
    let first = service.recognize(&image).await.expect("first OCR run");
    assert!(first.text.contains("E0425"), "{}", first.text);
    // A second line proves the full-image path keeps every detected line.
    // (The fixture's lowercase `l` is a known misread candidate.)
    assert!(first.text.contains("did you mean"), "{}", first.text);
    let second = service.recognize(&image).await.expect("cached OCR run");
    assert_eq!(first.text, second.text);
}

/// A cache hit still reports one terminal progress frame, including the
/// backend of the result that was originally computed.
#[tokio::test]
async fn a_cached_result_reports_the_original_backend() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(config);
    let first = service.recognize(&image).await.expect("first OCR run");
    let backend = first
        .backend
        .clone()
        .expect("the worker reports its execution provider");
    let mut frames = Vec::new();
    let second = service
        .recognize_with_progress(&image, OcrOptions::default(), &mut |progress| {
            frames.push(progress)
        })
        .await
        .expect("cached OCR run");
    assert_eq!(second.text, first.text);
    assert_eq!(frames.len(), 1, "one terminal cached frame");
    assert_eq!(frames[0].stage, "cached");
    assert_eq!(frames[0].current, 1);
    assert_eq!(frames[0].total, 1);
    assert_eq!(frames[0].backend.as_deref(), Some(backend.as_str()));
    service.shutdown().await;
}

/// The optional orientation models are not part of the test package, so an
/// explicit clockwise rotation is what straightens a sideways screenshot.
/// The worker must also stream progress frames before its final response.
#[tokio::test]
async fn explicit_rotation_straightens_a_sideways_screenshot_and_reports_progress() {
    let (Some(config), Some(image)) = (test_config(), sideways_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL to run");
        return;
    };
    let service = OcrService::new(config);
    let mut frames = Vec::new();
    let result = service
        .recognize_with_progress(
            &image,
            OcrOptions {
                rotate: Some(90),
                ..OcrOptions::default()
            },
            &mut |progress| frames.push(progress.stage),
        )
        .await
        .expect("rotated OCR run");
    assert!(result.text.contains("E0425"), "{}", result.text);
    assert_eq!(result.applied_rotation, Some(90));
    assert!(
        result.pipeline_stages.iter().any(|stage| stage == "rotate"),
        "{:?}",
        result.pipeline_stages
    );
    assert!(
        result.pipeline_stages.iter().any(|stage| stage == "rec"),
        "{:?}",
        result.pipeline_stages
    );
    assert!(
        frames.iter().any(|stage| stage == "detecting"),
        "{frames:?}"
    );
    assert!(
        frames.iter().any(|stage| stage == "recognizing"),
        "{frames:?}"
    );
    // The response keeps the sideways source size, and quads stay inside it.
    if let Some(dimensions) = png_dimensions(&image) {
        assert_eq!((result.width, result.height), dimensions);
    }
    for line in &result.lines {
        for point in line.quad {
            assert!(
                point[0] >= 0.0 && point[0] <= result.width as f32,
                "{point:?}"
            );
            assert!(
                point[1] >= 0.0 && point[1] <= result.height as f32,
                "{point:?}"
            );
        }
    }
    service.shutdown().await;
}

/// An idle worker is released after the budget's timeout, and the next
/// request starts a fresh process instead of failing.
#[tokio::test]
async fn an_idle_worker_is_reclaimed_and_recreated() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(OcrConfig {
        idle_timeout: Duration::from_millis(150),
        ..config
    });
    assert!(service.recognize(&image).await.is_ok());
    assert!(service.is_worker_running().await, "a worker should be held");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !service.is_worker_running().await,
        "the idle worker should have been released"
    );
    // A different cache key forces a real request, which must lazily rebuild
    // the worker after the reclamation.
    let rebuilt = service
        .recognize_with(
            &image,
            OcrOptions {
                scale: Some(2.0),
                ..OcrOptions::default()
            },
        )
        .await
        .expect("a new worker after idle reclamation");
    assert!(!rebuilt.text.is_empty());
    service.shutdown().await;
}

#[tokio::test]
async fn corrupted_model_fails_without_killing_the_service() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    for name in ["PP-OCRv6_det_small.onnx", "PP-OCRv6_rec_small.onnx"] {
        std::fs::write(dir.path().join(name), b"not a model").unwrap();
    }
    let broken = OcrService::new(OcrConfig {
        model_dir: dir.path().to_path_buf(),
        ..config.clone()
    });
    let error = broken.recognize(&image).await.unwrap_err();
    assert!(
        matches!(
            error.code,
            deepseek_code_ocr_protocol::ErrorCode::WorkerCrashed
                | deepseek_code_ocr_protocol::ErrorCode::Internal
                | deepseek_code_ocr_protocol::ErrorCode::ModelMismatch
        ),
        "unexpected code {:?}",
        error
    );

    // The same service still works when given the verified artifacts.
    let service = OcrService::new(config);
    assert!(!service.recognize(&image).await.unwrap().text.is_empty());
}

/// The policy replaces images in a built request copy only.
#[tokio::test]
async fn request_policy_turns_an_image_into_ocr_text_for_a_text_only_model() {
    use deepseek_code_core::native_engine::openai_client::{
        ImageUrl, OpenAIContent, OpenAIContentPart, OpenAIMessage,
    };
    use deepseek_code_core::native_engine::provider_manager::ModelConfig;
    use deepseek_code_core::ocr::policy;
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    // A local service so the worker is killed when the test ends.
    let cache = tempfile::tempdir().unwrap();
    let mut config = config;
    config.source_cache = Some(cache.path().to_path_buf());
    let service = OcrService::new(config);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image);
    let mut messages = vec![OpenAIMessage {
        role: "user".into(),
        content: OpenAIContent::Multi(vec![OpenAIContentPart::Image {
            image_url: ImageUrl {
                url: format!("data:image/png;base64,{encoded}"),
            },
        }]),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        provider_content: None,
    }];

    let text_only: ModelConfig = serde_json::from_value(serde_json::json!({
        "id": "deepseek-v4-pro", "name": "DeepSeek", "enabled": true,
        "supports_vision": false, "supports_web_search": false
    }))
    .unwrap();
    // `preserve` models keep their image untouched.
    let vision: ModelConfig = serde_json::from_value(serde_json::json!({
        "id": "claude-opus-4-8", "name": "Claude", "enabled": true,
        "supports_vision": true, "supports_web_search": false
    }))
    .unwrap();
    assert!(!policy::image_mode(&vision).is_ocr());

    assert!(policy::image_mode(&text_only).is_ocr());
    policy::convert_openai_messages_with(&mut messages, Some(&service)).await;
    let OpenAIContent::Multi(parts) = &messages[0].content else {
        panic!("expected content parts");
    };
    assert_eq!(parts.len(), 1);
    let OpenAIContentPart::Text { text } = &parts[0] else {
        panic!("expected OCR text, got {:?}", parts[0]);
    };
    assert!(text.contains("not visual understanding"), "{text}");
    assert!(text.contains("can be inaccurate"), "{text}");
    assert!(text.contains("E0425"), "{text}");
    assert!(!text.contains("base64"));
    let saved: Vec<_> = std::fs::read_dir(cache.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .collect();
    assert_eq!(saved.len(), 1, "the original image should be cached once");
    let saved_path = saved[0].path();
    assert_eq!(std::fs::read(&saved_path).unwrap(), image);
    assert!(
        text.contains(&format!(
            "Original image saved locally: {}",
            saved_path.display()
        )),
        "{text}"
    );
}

/// The automatic image fallback reports real worker stages before the final
/// text replaces the image block.
#[tokio::test]
async fn automatic_ocr_reports_progress_from_the_real_worker() {
    use deepseek_code_core::native_engine::openai_client::{
        ImageUrl, OpenAIContent, OpenAIContentPart, OpenAIMessage,
    };
    use deepseek_code_core::ocr::policy;
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(config);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image);
    let mut messages = vec![OpenAIMessage {
        role: "user".into(),
        content: OpenAIContent::Multi(vec![OpenAIContentPart::Image {
            image_url: ImageUrl {
                url: format!("data:image/png;base64,{encoded}"),
            },
        }]),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        provider_content: None,
    }];
    let mut events = Vec::new();
    let converted = policy::convert_openai_messages_with_progress(
        &mut messages,
        Some(&service),
        Some(&mut |event| events.push(event)),
    )
    .await;
    assert!(converted);
    let stages: Vec<&str> = events.iter().map(|event| event.stage.as_str()).collect();
    assert_eq!(stages.first(), Some(&"starting"), "{stages:?}");
    assert!(stages.contains(&"detecting"), "{stages:?}");
    assert!(stages.contains(&"recognizing"), "{stages:?}");
    assert_eq!(stages.last(), Some(&"done"), "{stages:?}");
    let done = events.last().unwrap();
    assert!(done.done);
    assert_eq!(done.phase, "auto_image");
    assert!(
        events.iter().any(|event| event.backend.is_some()),
        "{events:?}"
    );
    let OpenAIContent::Multi(parts) = &messages[0].content else {
        panic!("expected content parts");
    };
    assert!(matches!(parts[0], OpenAIContentPart::Text { .. }));
    let OpenAIContentPart::Text { text } = &parts[0] else {
        unreachable!()
    };
    assert!(text.contains("E0425"), "{text}");
    service.shutdown().await;
}

/// A missing `pdfium` must fail only the PDF page, not the worker or the
/// ordinary image path.
#[tokio::test]
async fn a_missing_pdfium_is_reported_without_breaking_image_ocr() {
    let (Some(mut config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    // Force an explicit missing library path even on hosts that have pdfium installed.
    config.pdfium_dll = Some(directory.path().join("intentionally-missing-pdfium.dll"));
    let service = OcrService::new(config);
    let first = service.recognize(&image).await.expect("image OCR A");
    let path = directory.path().join("河南省自然资源厅报告.pdf");
    std::fs::write(&path, b"%PDF-1.7\n").unwrap();
    for page in [1u32, 2u32] {
        let error = service
            .ocr_pdf_page_with_progress(
                &path,
                "0000",
                page,
                150,
                None,
                OcrOptions::default(),
                &mut |_progress| {},
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            deepseek_code_ocr_protocol::ErrorCode::Unavailable,
            "{error:?}"
        );
    }
    // Recognize a distinct uncached image B and confirm worker progress fires.
    let mut image_b = image.clone();
    image_b.extend_from_slice(b"uncached-image-b");
    let mut stages_b = Vec::new();
    let second = service
        .recognize_with_progress(&image_b, OcrOptions::default(), &mut |progress| {
            stages_b.push(progress.stage);
        })
        .await
        .expect("image OCR B after PDF");
    assert!(!stages_b.is_empty(), "expected worker progress on uncached image B");
    assert_eq!(first.text, second.text);
    service.shutdown().await;
}

/// Real PDFium end-to-end verification on a user-supplied mixed PDF (Unicode
/// path, rotated scanned pages, text-layer pages, A3 wide page, and v2 cache).
#[tokio::test]
async fn real_pdfium_reads_mixed_scanned_and_text_pdf_with_cache() {
    let (Some(mut config), Ok(pdfium), Ok(pdf_path)) = (
        test_config(),
        std::env::var("DC_OCR_TEST_PDFIUM_DLL"),
        std::env::var("DC_OCR_TEST_PDF"),
    ) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/PDFIUM_DLL/PDF to run");
        return;
    };
    let cache_dir = tempfile::tempdir().unwrap();
    config.pdfium_dll = Some(PathBuf::from(pdfium));
    config.pdf_cache_dir = Some(cache_dir.path().to_path_buf());

    let pdf_path = PathBuf::from(pdf_path);
    let bytes = std::fs::read(&pdf_path).expect("read real PDF");
    let t0 = std::time::Instant::now();
    let manifest = deepseek_code_core::ocr::pdf::scan_manifest(&bytes).expect("scan_manifest");
    let manifest_ms = t0.elapsed().as_millis();
    eprintln!(
        "[REAL PDF] manifest in {manifest_ms}ms: total={} text={} scanned={} rotated={} large={}",
        manifest.total_pages,
        manifest.text_layer_pages.len(),
        manifest.scanned_pages.len(),
        manifest.rotated_pages.len(),
        manifest.large_pages.len(),
    );
    assert!(manifest.total_pages >= 1);

    let service = OcrService::new(config);
    let first_scanned = *manifest
        .scanned_pages
        .first()
        .expect("expected at least one scanned page");
    let t1 = std::time::Instant::now();
    let mut stages = Vec::new();
    let ocr = service
        .ocr_pdf_page_with_progress(
            &pdf_path,
            &manifest.sha256,
            first_scanned,
            150,
            None,
            OcrOptions::default(),
            &mut |p| stages.push(p.stage),
        )
        .await
        .expect("real PDFium OCR on scanned page");
    let page_ms = t1.elapsed().as_millis();
    eprintln!(
        "[REAL PDF] page {first_scanned} rendered+OCR in {page_ms}ms ({}x{}, {} lines, stages={stages:?})\n--- snippet ---\n{}",
        ocr.width,
        ocr.height,
        ocr.lines.len(),
        ocr.text.chars().take(300).collect::<String>(),
    );
    assert!(stages.iter().any(|s| s == "rendering"), "{stages:?}");
    assert!(!ocr.text.trim().is_empty(), "expected recognized text on scanned page");
    assert!(ocr.width <= 3200 && ocr.height <= 3200, "{}x{}", ocr.width, ocr.height);

    // If a large/wide page exists, also verify it renders safely within caps.
    if let Some(&wide_page) = manifest.large_pages.first() {
        let t2 = std::time::Instant::now();
        let wide = service
            .ocr_pdf_page_with_progress(
                &pdf_path,
                &manifest.sha256,
                wide_page,
                150,
                None,
                OcrOptions::default(),
                &mut |_| {},
            )
            .await
            .expect("real PDFium render on wide page");
        eprintln!(
            "[REAL PDF] wide page {wide_page} rendered+OCR in {}ms ({}x{}, {} lines)",
            t2.elapsed().as_millis(),
            wide.width,
            wide.height,
            wide.lines.len(),
        );
        assert!(wide.width <= 3200 && wide.height <= 3200, "{}x{}", wide.width, wide.height);
    }

    service.shutdown().await;
}

/// An unknown model with legacy `supports_vision: false` still keeps images.
#[tokio::test]
async fn unknown_models_keep_their_image_in_the_request() {
    use deepseek_code_core::native_engine::openai_client::{
        ImageUrl, OpenAIContent, OpenAIContentPart, OpenAIMessage,
    };
    use deepseek_code_core::native_engine::provider_manager::ModelConfig;
    use deepseek_code_core::ocr::policy;
    let (Some(_config), Some(image)) = (test_config(), sample_png()) else {
        return;
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image);
    let original = format!("data:image/png;base64,{encoded}");
    let mut messages = vec![OpenAIMessage {
        role: "user".into(),
        content: OpenAIContent::Multi(vec![OpenAIContentPart::Image {
            image_url: ImageUrl {
                url: original.clone(),
            },
        }]),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        provider_content: None,
    }];
    let model: ModelConfig = serde_json::from_value(serde_json::json!({
        "id": "images-test", "name": "Fixture", "enabled": true,
        "supports_vision": false, "supports_web_search": false
    }))
    .unwrap();
    assert!(!policy::image_mode(&model).is_ocr());
    assert!(!policy::apply_openai_messages(&mut messages, &model).await);
    let OpenAIContent::Multi(parts) = &messages[0].content else {
        panic!("expected content parts");
    };
    let OpenAIContentPart::Image { image_url } = &parts[0] else {
        panic!("the image must be preserved");
    };
    assert_eq!(image_url.url, original);
}

#[tokio::test]
async fn a_cropped_region_with_upscale_returns_only_that_line() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(config);
    let result = service
        .recognize_with(
            &image,
            OcrOptions {
                region: Some(Region {
                    x: 0,
                    y: 0,
                    width: 1000,
                    height: 70,
                }),
                scale: Some(2.0),
                min_confidence: None,
                ..OcrOptions::default()
            },
        )
        .await
        .expect("cropped OCR run");
    assert!(result.text.contains("E0425"), "{}", result.text);
    assert!(!result.text.contains("did you mean"), "{}", result.text);
    assert_eq!(result.scale, Some(2.0));
    assert_eq!(result.region.unwrap().width, 1000);
    // Width and height describe the original image; `region` names the
    // effective crop and every quad point uses original-image pixels.
    if let Some(dimensions) = png_dimensions(&image) {
        assert_eq!((result.width, result.height), dimensions);
    }
    assert!(result.width >= 1000 && result.height >= 70);
    for line in &result.lines {
        for point in line.quad {
            assert!(
                point[0] >= 0.0 && point[0] <= result.width as f32,
                "{point:?}"
            );
            assert!(
                point[1] >= 0.0 && point[1] <= result.height as f32,
                "{point:?}"
            );
        }
    }
}

/// A crop reports the source size and quads in source-image pixels, so the
/// model can use a returned quad for the next `OcrImage` region.
#[tokio::test]
async fn a_cropped_region_reports_source_image_quad_coordinates() {
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let service = OcrService::new(config);
    let result = service
        .recognize_with(
            &image,
            OcrOptions {
                region: Some(Region {
                    x: 0,
                    y: 60,
                    width: 1200,
                    height: 110,
                }),
                scale: None,
                min_confidence: None,
                ..OcrOptions::default()
            },
        )
        .await
        .expect("offset OCR run");
    let dimensions = png_dimensions(&image).expect("PNG fixture");
    assert_eq!((result.width, result.height), dimensions);
    assert_eq!(result.region.unwrap().y, 60);
    assert!(!result.lines.is_empty());
    for line in &result.lines {
        for point in line.quad {
            assert!(
                point[1] >= 59.5 && point[1] <= dimensions.1 as f32,
                "quad point {point:?} is outside the source image"
            );
        }
    }
}

#[test]
fn source_cache_writes_the_original_once() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let service = OcrService::new(OcrConfig {
        worker: dir.path().join("absent-worker.exe"),
        model_dir: dir.path().to_path_buf(),
        ort_dll: None,
        timeout: Duration::from_secs(2),
        threads: 1,
        source_cache: Some(cache.path().to_path_buf()),
        ..OcrConfig::default()
    });
    let bytes = b"\x89PNG\r\n\x1a\nabc";
    let path = service.cache_source(bytes).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(service.cache_source(bytes).unwrap(), path);
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 1);
}
