---
name: supports-vision-never-gated-images
description: 旧模型配置里的 supports_vision:false 与实际发图无关；修正默认值时必须保留“未知模型仍发图”的行为。
metadata:
  type: project
---

## Symptom

模型配置写着 `supports_vision: false`，但选中该模型后截图仍被发送。用户看到元数据与实际行为矛盾，要求“所有模型默认支持图片，只给确实不支持的模型设 false”。

## Cause

`supports_vision` 只是展示/默认值元数据，请求路径从未用它拦截图片：OpenAI Chat、Responses、Gemini 和 Anthropic 都会把图片写进请求。仓库里 `multimodal_tests` 与 `parallel_tool_tests` 特意使用 `supports_vision=false` 的 fixture 并断言图片确实到达模型。若为了“尊重 false”而拦截图片，会直接破坏这些既有契约。

## Fix

- 未知模型默认 `true`；`provider_manager::default_supports_vision` 只对已知纯文本家族返回 `false`，并先匹配 `-vl`、`vision`、`omn` 等图片标记，避免 `qwen3-vl`、`deepseek-vl` 被家族规则误判。
- 精确模型 ID 先查内置 `providerCatalog.json` 的 `inputTypes`（`provider_runtime::catalog_supports_vision`，同一 ID 冲突时按支持图片处理），只有目录未收录时才走家族回退；回退用精确 ID 和带分隔符的前缀（如 `kimi-k2-`、`glm-5-`、`qwen3-`、`deepseek-v3.`），不要用 `deepseek`、`qwen3`、`glm` 这类宽泛子串，否则 `deepseek-v4.1-flash`、`kimi-k2.6`、`Qwen/Qwen3.5-*`、`glm-5.3-flash`、`minimax-m3` 会被静默替换成 OCR。回退方向也要偏向“支持图片”：误判为纯文本会悄悄丢原图，误判为视觉只会得到一次可见的接口报错。
- 查表前先用 `one_million_context_base` 去掉尾部 `[1M]` 并 `trim`（`deepseek-v4-pro[1M]` 必须等同 `deepseek-v4-pro`）；完整 ID 未命中目录时，取最后一个 `/` 后的裸名再查（`my-proxy/deepseek-v4-pro`），家族回退也用裸名。否则自定义网关和上下文后缀会让已知纯文本模型重新变成“视觉模型”。
- `normalize_model_vision` 在加载旧 `providers.json` / `config.json` 时把未知模型遗留的 `false` 修回 `true`，已知纯文本家族保留 `false`；`RuntimePaths::read_config` / `providers` 的 `providers.json` 分支同样归一化。
- 是否用本地 OCR 替代原图是另一层策略（`ocr_text`），仅对“显式选择”或“已知纯文本家族”生效；未知能力永远 `preserve`。OCR 只改请求副本，保存的消息与工具输出不变。

## Verification

`cargo test -p deepseek-code-core --lib provider_manager::` 覆盖家族判定、目录优先（19 个新多模态 ID）、`[1M]`/网关前缀、以及遍历 `providerCatalog.json` 全部图片模型确认零误杀；`native_engine::provider_runtime` 覆盖目录解析；`runtime::data_dir_tests` 覆盖 `providers.json` 与 `config.json` 两条读取路径的 `supports_vision` 修复；`ocr::` 覆盖 `preserve`/`ocr_text` 选择；`multimodal_tests`、`parallel_tool_tests` 继续通过，证明未知 fixture 的 `false` 不再影响发图。`crates/core/tests/ocr_worker_pipeline.rs` 断言纯文本模型请求副本被替换为 OCR 文字、未知模型保留原图。
