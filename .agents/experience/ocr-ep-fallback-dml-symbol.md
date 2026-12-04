---
name: ocr-ep-fallback-dml-symbol
description: ort with load-dynamic 会把 EP 注册失败当成静默警告并继续跑 CPU，必须用 error_on_failure 才能得到真实后端
metadata:
  type: project
---

## Symptom

Windows 上装有 `C:\Windows\System32\DirectML.dll`，worker 用 `auto` 选择了 DirectML，
但 OCR 实际仍跑 CPU；没有任何回退日志，`Response.backend` 也会谎报成 `directml`。
或者反过来：以为 DirectML 可用，实际 `onnxruntime.dll` 是 CPU 版，未导出
`OrtSessionOptionsAppendExecutionProvider_DML`。

## Cause

`ort` 2.0.0-rc.10 里 `ExecutionProviderDispatch` 默认 `error_on_failure = false`：
`SessionBuilder::with_execution_providers` 遇到注册失败只打日志、继续建 session，
最终 provider 是 CPU，但调用方无从得知。`load-dynamic` 下 DML 的符号是运行时从
已加载的 ORT dylib 里 `GetProcAddress` 取的，CPU 版 DLL 必然失败，而
`DirectML.dll` 存在只能证明系统支持 DML，不证明 ORT 构建里带了 DML EP。

## Fix

- 注册时显式 `.error_on_failure()`，让失败变成 `Err`，再按候选链回退。
- 候选只在对应 provider 运行库存在时进入 `auto` 链（`onnxruntime_providers_cuda.dll`、
  `onnxruntime_providers_openvino.dll`、`onnxruntime_providers_qnn.dll`；DirectML 额外
  要求 Windows 且有 GPU/NPU）。显式 `--backend` 仍然尝试并报告真实原因，然后回退 CPU。
- 让 `backend` 由真正建出 session 的候选决定并通过 `Response.backend` 返回，
  不要用“请求的后端”冒充“生效的后端”。
- 不要把 `Session::builder()` 放进没有初始化 ORT 环境的单元测试：`ort` 会在
  `OrtGetApiBase` 处 panic。把回退循环抽成接受闭包的纯函数再测。

## Verification

本机（RTX 5060 + Intel AI Boost，`DirectML.dll` 存在、ORT 为 CPU 版）实测 stderr：

```
dc-ocr-worker: execution provider directml unavailable (directml registration failed:
Error attempting to load symbol `OrtSessionOptionsAppendExecutionProvider_DML` ...); falling back
dc-ocr-worker: using execution provider cpu
```

响应 `"backend":"cpu"`。`cargo test -p deepseek-code-ocr-worker` 的
`a_failing_provider_falls_through_to_cpu` 与 `every_provider_failing_reports_each_attempt`
覆盖候选链与最终诊断；真实 worker 集成测试断言响应可用。
