//! Dynamic execution-provider negotiation.
//!
//! An accelerated provider is attempted only when its runtime library is
//! present, and any failure while registering it or creating the session
//! (missing symbol, unsupported driver, dynamic shapes, out of memory) falls
//! back to the next candidate until the CPU provider is reached. The provider
//! that actually produced the session is reported back to the host.

use anyhow::{bail, Result};
use ort::execution_providers::cuda::CUDAExecutionProvider;
use ort::execution_providers::directml::DirectMLExecutionProvider;
use ort::execution_providers::openvino::OpenVINOExecutionProvider;
use ort::execution_providers::qnn::QNNExecutionProvider;
use ort::execution_providers::ExecutionProviderDispatch;
use ort::session::Session;
use std::path::{Path, PathBuf};

/// The `--backend` values accepted on the worker command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendPreference {
    #[default]
    Auto,
    Cpu,
    Cuda,
    DirectMl,
    OpenVino,
    Npu,
}

impl BackendPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendPreference::Auto => "auto",
            BackendPreference::Cpu => "cpu",
            BackendPreference::Cuda => "cuda",
            BackendPreference::DirectMl => "directml",
            BackendPreference::OpenVino => "openvino",
            BackendPreference::Npu => "npu",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(BackendPreference::Auto),
            "cpu" => Ok(BackendPreference::Cpu),
            "cuda" => Ok(BackendPreference::Cuda),
            "directml" => Ok(BackendPreference::DirectMl),
            "openvino" => Ok(BackendPreference::OpenVino),
            "npu" => Ok(BackendPreference::Npu),
            other => {
                bail!("unsupported backend {other:?}: expected auto|cpu|cuda|directml|openvino|npu")
            }
        }
    }
}

/// A concrete provider. `openvino-*` names the OpenVINO device type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Cuda,
    DirectMl,
    OpenVinoNpu,
    OpenVinoGpu,
    Qnn,
    Cpu,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Cuda => "cuda",
            Backend::DirectMl => "directml",
            Backend::OpenVinoNpu => "openvino-npu",
            Backend::OpenVinoGpu => "openvino-gpu",
            Backend::Qnn => "qnn",
            Backend::Cpu => "cpu",
        }
    }

    fn dispatch(self) -> Option<ExecutionProviderDispatch> {
        Some(match self {
            Backend::Cpu => return None,
            Backend::Cuda => CUDAExecutionProvider::default().build(),
            Backend::DirectMl => DirectMLExecutionProvider::default().build(),
            Backend::OpenVinoNpu => OpenVINOExecutionProvider::default()
                .with_device_type("NPU")
                .with_dynamic_shapes(true)
                .build(),
            Backend::OpenVinoGpu => OpenVINOExecutionProvider::default()
                .with_device_type("GPU")
                .with_dynamic_shapes(true)
                .build(),
            Backend::Qnn => QNNExecutionProvider::default().build(),
        })
    }
}

/// Which provider runtime libraries are present on this machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Availability {
    pub cuda: bool,
    pub directml: bool,
    pub openvino: bool,
    pub qnn: bool,
}

/// The ordered attempt list. `cpu` is always last, so a host never ends up
/// without a usable provider.
pub fn candidates(requested: BackendPreference, available: Availability) -> Vec<Backend> {
    let mut list = Vec::new();
    match requested {
        BackendPreference::Auto => {
            if available.cuda {
                list.push(Backend::Cuda);
            }
            if available.directml {
                list.push(Backend::DirectMl);
            }
            if available.openvino {
                list.push(Backend::OpenVinoNpu);
                list.push(Backend::OpenVinoGpu);
            }
            if available.qnn {
                list.push(Backend::Qnn);
            }
        }
        BackendPreference::Cpu => {}
        // An explicit choice is attempted even without its runtime library, so
        // the diagnostic names the real cause instead of silently using CPU.
        BackendPreference::Cuda => list.push(Backend::Cuda),
        BackendPreference::DirectMl => list.push(Backend::DirectMl),
        BackendPreference::OpenVino => {
            list.push(Backend::OpenVinoNpu);
            list.push(Backend::OpenVinoGpu);
        }
        BackendPreference::Npu => {
            list.push(Backend::OpenVinoNpu);
            list.push(Backend::Qnn);
        }
    }
    list.push(Backend::Cpu);
    list.dedup();
    list
}

/// Looks for provider runtimes beside ONNX Runtime (or beside the worker when
/// no explicit ORT path was given).
pub fn detect(runtime_dir: Option<&Path>) -> Availability {
    Availability {
        cuda: provider_library(runtime_dir, "cuda"),
        directml: cfg!(windows) && directml_library(runtime_dir),
        openvino: provider_library(runtime_dir, "openvino"),
        qnn: provider_library(runtime_dir, "qnn"),
    }
}

fn provider_library(directory: Option<&Path>, provider: &str) -> bool {
    let Some(directory) = directory else {
        return false;
    };
    ["dll", "so", "dylib"].iter().any(|extension| {
        let name = if cfg!(windows) {
            format!("onnxruntime_providers_{provider}.{extension}")
        } else {
            format!("libonnxruntime_providers_{provider}.{extension}")
        };
        directory.join(name).is_file()
    })
}

fn directml_library(directory: Option<&Path>) -> bool {
    if directory.is_some_and(|directory| directory.join("DirectML.dll").is_file()) {
        return true;
    }
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| root.join("System32").join("DirectML.dll").is_file())
        .unwrap_or(false)
}

/// Creates both sessions on the first provider that accepts them.
pub fn build_sessions(
    det_bytes: &[u8],
    rec_bytes: &[u8],
    intra_threads: usize,
    requested: BackendPreference,
    runtime_dir: Option<&Path>,
) -> Result<(Session, Session, Backend)> {
    let available = detect(runtime_dir);
    let list = candidates(requested, available);
    let ((det, rec), backend) = try_candidates(list, requested, |backend| {
        build_pair(backend, det_bytes, rec_bytes, intra_threads)
    })?;
    Ok((det, rec, backend))
}

/// Runs `build` for each candidate in order and returns the first success.
/// Every failure is reported on stderr and collected into the final error, so a
/// silently degraded run is impossible.
fn try_candidates<T>(
    list: Vec<Backend>,
    requested: BackendPreference,
    mut build: impl FnMut(Backend) -> std::result::Result<T, String>,
) -> Result<(T, Backend)> {
    let mut failures = Vec::new();
    for backend in list {
        match build(backend) {
            Ok(value) => {
                if backend != Backend::Cpu || !failures.is_empty() {
                    eprintln!(
                        "dc-ocr-worker: using execution provider {}",
                        backend.as_str()
                    );
                }
                return Ok((value, backend));
            }
            Err(error) => {
                eprintln!(
                    "dc-ocr-worker: execution provider {} unavailable ({error}); falling back",
                    backend.as_str()
                );
                failures.push(format!("{}: {error}", backend.as_str()));
            }
        }
    }
    bail!(
        "no OCR execution provider could be created for --backend {} ({})",
        requested.as_str(),
        failures.join("; ")
    )
}

fn build_pair(
    backend: Backend,
    det_bytes: &[u8],
    rec_bytes: &[u8],
    intra_threads: usize,
) -> std::result::Result<(Session, Session), String> {
    // Both sessions must share one provider: a half-accelerated pipeline would
    // add transfers without a predictable speedup.
    let det = build_session(backend, det_bytes, intra_threads)?;
    let rec = build_session(backend, rec_bytes, intra_threads)?;
    Ok((det, rec))
}

fn build_session(
    backend: Backend,
    bytes: &[u8],
    intra_threads: usize,
) -> std::result::Result<Session, String> {
    let mut builder = Session::builder().map_err(|error| error.to_string())?;
    builder = builder
        .with_parallel_execution(false)
        .map_err(|error| error.to_string())?;
    if backend == Backend::DirectMl {
        // DirectML cannot replay a memory pattern across dynamic shapes.
        builder = builder
            .with_memory_pattern(false)
            .map_err(|error| error.to_string())?;
    }
    if let Some(dispatch) = backend.dispatch() {
        // Registration failures must be visible here; the silent default would
        // report `directml` while the session actually runs on CPU.
        builder = builder
            .with_execution_providers([dispatch.error_on_failure()])
            .map_err(|error| format!("{} registration failed: {error}", backend.as_str()))?;
    }
    builder
        .with_intra_threads(intra_threads)
        .map_err(|error| error.to_string())?
        .commit_from_memory(bytes)
        .map_err(|error| format!("session creation failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_backends_parse_and_invalid_values_are_rejected() {
        for backend in [
            BackendPreference::Auto,
            BackendPreference::Cpu,
            BackendPreference::Cuda,
            BackendPreference::DirectMl,
            BackendPreference::OpenVino,
            BackendPreference::Npu,
        ] {
            assert_eq!(BackendPreference::parse(backend.as_str()).unwrap(), backend);
        }
        assert_eq!(
            BackendPreference::parse(" DirectML ").unwrap(),
            BackendPreference::DirectMl
        );
        for invalid in ["tensorrt", "gpu", "", "cpu,auto"] {
            assert!(
                BackendPreference::parse(invalid).is_err(),
                "{invalid} must be rejected"
            );
        }
    }

    #[test]
    fn auto_prefers_cuda_then_directml_openvino_and_qnn() {
        let available = Availability {
            cuda: true,
            directml: true,
            openvino: true,
            qnn: true,
        };
        assert_eq!(
            candidates(BackendPreference::Auto, available),
            vec![
                Backend::Cuda,
                Backend::DirectMl,
                Backend::OpenVinoNpu,
                Backend::OpenVinoGpu,
                Backend::Qnn,
                Backend::Cpu,
            ]
        );
    }

    #[test]
    fn missing_provider_libraries_are_skipped_in_auto_mode() {
        let available = Availability {
            directml: true,
            ..Availability::default()
        };
        assert_eq!(
            candidates(BackendPreference::Auto, available),
            vec![Backend::DirectMl, Backend::Cpu]
        );
        assert_eq!(
            candidates(BackendPreference::Auto, Availability::default()),
            vec![Backend::Cpu]
        );
    }

    #[test]
    fn every_explicit_choice_still_ends_with_cpu() {
        for requested in [
            BackendPreference::Cpu,
            BackendPreference::Cuda,
            BackendPreference::DirectMl,
            BackendPreference::OpenVino,
            BackendPreference::Npu,
        ] {
            let list = candidates(requested, Availability::default());
            assert_eq!(list.last(), Some(&Backend::Cpu), "{requested:?}");
        }
        assert_eq!(
            candidates(BackendPreference::Npu, Availability::default()),
            vec![Backend::OpenVinoNpu, Backend::Qnn, Backend::Cpu]
        );
        assert_eq!(
            candidates(BackendPreference::Cpu, Availability::default()),
            vec![Backend::Cpu]
        );
    }

    #[test]
    fn backend_names_match_the_host_contract() {
        assert_eq!(Backend::Cpu.as_str(), "cpu");
        assert_eq!(Backend::DirectMl.as_str(), "directml");
        assert_eq!(Backend::Cuda.as_str(), "cuda");
        assert_eq!(Backend::OpenVinoNpu.as_str(), "openvino-npu");
        assert_eq!(Backend::OpenVinoGpu.as_str(), "openvino-gpu");
        assert_eq!(Backend::Qnn.as_str(), "qnn");
    }

    #[test]
    fn a_failing_provider_falls_through_to_cpu() {
        let list = candidates(
            BackendPreference::Auto,
            Availability {
                cuda: true,
                directml: true,
                ..Availability::default()
            },
        );
        assert_eq!(list, vec![Backend::Cuda, Backend::DirectMl, Backend::Cpu]);
        let mut attempted = Vec::new();
        let (value, backend) = try_candidates(list, BackendPreference::Auto, |backend| {
            attempted.push(backend);
            if backend == Backend::Cpu {
                Ok("cpu-session")
            } else {
                Err("driver rejected the graph".to_owned())
            }
        })
        .unwrap();
        assert_eq!(value, "cpu-session");
        assert_eq!(backend, Backend::Cpu);
        assert_eq!(
            attempted,
            vec![Backend::Cuda, Backend::DirectMl, Backend::Cpu]
        );
    }

    #[test]
    fn every_provider_failing_reports_each_attempt() {
        let error = try_candidates(
            vec![Backend::Cuda, Backend::Cpu],
            BackendPreference::Cuda,
            |backend| Err::<(), _>(format!("{} rejected", backend.as_str())),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("cuda"), "{error}");
        assert!(error.contains("cpu"), "{error}");
        assert!(error.contains("--backend cuda"), "{error}");
    }
}
