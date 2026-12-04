//! End-to-end test for the deferred `OcrImage` tool.
//!
//! Needs the optional OCR package. Set `DC_OCR_TEST_WORKER`,
//! `DC_OCR_TEST_MODEL_DIR` and `DC_OCR_TEST_ORT_DLL` to run it; without them the
//! test reports that it skipped. `DC_OCR_TEST_IMAGE` overrides the built-in
//! `tests/fixtures/ocr-e0425.png` sample.

use serde_json::json;

fn sample_png() -> Option<Vec<u8>> {
    match std::env::var_os("DC_OCR_TEST_IMAGE") {
        Some(path) => std::fs::read(path).ok(),
        None => std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr-e0425.png"),
        )
        .ok(),
    }
}

#[tokio::test]
async fn ocr_image_tool_reads_a_cropped_file_region() {
    let (Some(worker), Some(models), Some(image)) = (
        std::env::var_os("DC_OCR_TEST_WORKER"),
        std::env::var_os("DC_OCR_TEST_MODEL_DIR"),
        sample_png(),
    ) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL to run");
        return;
    };
    std::env::set_var("DC_OCR_WORKER", &worker);
    std::env::set_var("DC_OCR_MODEL_DIR", &models);
    if let Some(dll) = std::env::var_os("DC_OCR_TEST_ORT_DLL") {
        std::env::set_var("DC_OCR_ORT_DLL", dll);
    }
    // The fallback's saved originals live outside the workspace. Put the
    // sample in that cache and prove OcrImage still accepts it.
    let cache = tempfile::tempdir().unwrap();
    std::env::set_var("DC_OCR_CACHE_DIR", cache.path());
    let cached = cache.path().join("sample.png");
    std::fs::write(&cached, &image).unwrap();
    let workspace = std::env::current_dir().unwrap();
    let input = json!({
        "path": cached.to_string_lossy(),
        "region": {"x": 0, "y": 0, "width": 1000, "height": 70},
        "scale": 2
    });
    let result = deepseek_code_core::tools::execute_tool_async(
        "OcrImage",
        input,
        &workspace.to_string_lossy(),
    )
    .await
    .expect("OcrImage tool");
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["scale"], 2.0, "{result}");
    let text = result["text"].as_str().unwrap_or_default();
    assert!(text.contains("E0425"), "{text}");
    assert!(!text.contains("did you mean"), "{text}");
    assert!(result["lines"]
        .as_array()
        .is_some_and(|lines| !lines.is_empty()));
    assert!(
        result["note"]
            .as_str()
            .is_some_and(|note| note.contains("misread")),
        "{result}"
    );
    // A cached automatic-OCR entry carries no effective scale; the tool must
    // still report the requested 1.0 on both the cold and the cached call.
    let default_input = json!({
        "path": cached.to_string_lossy(),
        "scale": 1.0
    });
    let cold = deepseek_code_core::tools::execute_tool_async(
        "OcrImage",
        default_input.clone(),
        &workspace.to_string_lossy(),
    )
    .await
    .expect("cold full-image OcrImage tool");
    let warm = deepseek_code_core::tools::execute_tool_async(
        "OcrImage",
        default_input,
        &workspace.to_string_lossy(),
    )
    .await
    .expect("cached full-image OcrImage tool");
    for result in [cold, warm] {
        assert_eq!(result["scale"], 1.0, "{result}");
        assert!(
            result["text"]
                .as_str()
                .is_some_and(|text| text.contains("E0425")),
            "{result}"
        );
    }
    // The service is process-wide; stop its worker before the test runtime
    // shuts down so the child is not left behind.
    if let Some(service) = deepseek_code_core::ocr::service() {
        service.shutdown().await;
    }
}
