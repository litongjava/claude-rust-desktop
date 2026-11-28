//! Tests for the local OCR service.
//!
//! The end-to-end cases need the optional OCR package (worker binary, ONNX
//! artifacts and `onnxruntime.dll`). Set `DC_OCR_TEST_WORKER`,
//! `DC_OCR_TEST_MODEL_DIR` and `DC_OCR_TEST_ORT_DLL` to run them; without the
//! package the test reports that it skipped instead of failing.

use base64::Engine as _;
use deepseek_code_core::ocr::{OcrConfig, OcrService};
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
    })
}

fn sample_png() -> Option<Vec<u8>> {
    let path = std::env::var_os("DC_OCR_TEST_IMAGE")?;
    std::fs::read(path).ok()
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
    });
    let error = service.recognize(b"png-bytes").await.unwrap_err();
    assert_eq!(error.code, deepseek_code_ocr_protocol::ErrorCode::Unavailable);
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
    });
    let error = service.recognize(b"").await.unwrap_err();
    assert_eq!(
        error.code,
        deepseek_code_ocr_protocol::ErrorCode::UnsupportedInput
    );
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
    assert!(first.text.contains("lib.rs:42"), "{}", first.text);
    let second = service.recognize(&image).await.expect("cached OCR run");
    assert_eq!(first.text, second.text);
}

#[tokio::test]
async fn corrupted_model_fails_without_killing_the_service() {    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    for name in [
        "PP-OCRv6_det_small.onnx",
        "PP-OCRv6_rec_small.onnx",
    ] {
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
        OpenAIContent, OpenAIContentPart, OpenAIMessage, ImageUrl,
    };
    use deepseek_code_core::native_engine::provider_manager::ModelConfig;
    use deepseek_code_core::ocr::policy;
    let (Some(config), Some(image)) = (test_config(), sample_png()) else {
        eprintln!("skipped: set DC_OCR_TEST_WORKER/MODEL_DIR/ORT_DLL/IMAGE to run");
        return;
    };
    // A local service so the worker is killed when the test ends.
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
    assert!(text.contains("E0425"), "{text}");
    assert!(!text.contains("base64"));
}

/// An unknown model with legacy `supports_vision: false` still keeps images.
#[tokio::test]
async fn unknown_models_keep_their_image_in_the_request() {
    use deepseek_code_core::native_engine::openai_client::{
        OpenAIContent, OpenAIContentPart, OpenAIMessage, ImageUrl,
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
