# Rust 接入 PP-OCRv6_small：普通台式机 CPU 方案

**结论：用 Rust 调用 ONNX Runtime（ORT）的 CPU 后端，本地运行 PP-OCRv6_small 的检测和识别两个模型。先交付截图识字，再接扫描 PDF。** CLI（`dcl`）与 Desktop（`dcd`）共用核心逻辑；终端用户不需要安装 Python、PaddlePaddle、CUDA、OpenCV 或启动 HTTP 服务。

状态：**已接入代码，图片路径可运行；PDF 阶段未实现**。第一交付目标是 Windows 10/11 x64、4～6 核、8 GB 内存、无独显的台式机；16 GB 作为常见配置复测。这里是验收目标，不是已验证的最低配置。Linux/macOS 不改变现有行为，待有对应原生包和实机验证后再开放。

已实现并验证（细节见第 8 节）：新 workspace 成员 `crates/ocr-protocol` 与 `crates/ocr-worker`、`crates/core/src/ocr/` 服务与图片策略、核心请求路径的接入、前端模型设置、构建产物中的 worker/模型/DLL 打包。worker 用固定 ONNX + 微软 ORT 1.22.0 DLL 跑通了整页检测 → 裁行 → 识别 → CTC。未实现：`Read` 扫描 PDF、附件扫描件、Tauri 安装包内的资源分发。

## 1. 做什么，哪些情况不做

| 用户操作 | 建议行为 |
|---|---|
| 给明确配置为“图片转文字”的模型粘贴一张报错截图 | 原图继续保存在会话中；只在发给该模型的请求副本中换成带来源标记的 OCR 文字。保留中英文、路径、大小写和标点，不“纠正”代码。 |
| `Read` 打开图片，或读取已有截图工具生成的文件 | 复用同一识别器和原来的文件访问检查；结果与对应的 `tool_call_id` 绑定。看图模型仍按原协议收图。 |
| `Read` 打开带文字层的 PDF | 直接返回文字层，**不启动 OCR 进程**。混合 PDF 只渲染所选范围内没有可用文字的页，不重复拼接同一页文字。 |
| 直接附上一份纯扫描 PDF | 单列为后续阶段：附件准入、排队、发送和恢复都接通后才开放。不能只把原有的拒绝提示删掉。 |
| 想知道界面布局、按钮颜色、图表关系，或精确还原代码缩进 | OCR 不是视觉理解，也不是代码转录保证。不把这些能力作为验收承诺；需要时用原图或源文件。第一版不做表格结构、手写、自动纠偏和全文档版式重建。 |

图片策略建议只有两档：默认 `preserve`（不改现有发图行为）；用户可为某个 provider/model 显式选 `ocr_text`。**不按 `supports_vision == false` 自动替换**：本仓的[请求体测试](../crates/core/src/native_engine/tests/multimodal_tests.rs#L87-L126)特意用 `false` 的旧模型元数据，仍断言实际发出了图片。能力未知也走 `preserve`。在 `ocr_text` 下失败，应说明未识别或未安装，不得偷偷把原图改发给远端。扫描 PDF 回退单独开关，不能因为用户装过模型就改变所有历史消息。

**已实现的策略细节**（`crates/core/src/ocr/policy.rs`）：存储值为 `imageMode`，`preserve`/`ocr_text` 显式优先；缺省时仅当“`supports_vision == false` **且** 模型 ID 属于已知纯文本家族”才用 OCR，其他未知模型仍发原图。`provider_manager::default_supports_vision` 是唯一判定来源，`normalize_model_vision` 只把“未知模型上遗留的 `false`”修回 `true`，纯文本家族保持 `false`。

## 2. 固定模型与已验证的事实

选取 [RapidOCR v3.10.0 的工件清单][model-list]（提交 `bd941dae09da793e76c6ba15c7aaf40f8424232a`）。`small` 在这里是**一对权重**，不是一个能够读整页的单模型。按固定版本从[分发仓库][model-files]取以下两件：

| 用途 | 文件 | 实际字节数 | SHA-256（已核验） |
|---|---|---:|---|
| det：在整页找文字行 | `PP-OCRv6_det_small.onnx` | 9,929,594 | `090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f` |
| rec：读出已裁切的一行 | `PP-OCRv6_rec_small.onnx` | 21,234,383 | `6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884` |

### 完整模型与运行库清单及各自作用

`dc-ocr-worker` 会在可执行文件同级目录的 `ocr/models/` 和 `ocr/runtime/` 中按需加载以下组件（缺失可选组件时自动跳过，不阻断基础识字）：

| 目录 / 文件 | 必需性 | 作用说明 | 触发条件 |
|---|---|---|---|
| `ocr/models/PP-OCRv6_det_small.onnx` | **必需** | **文本检测（Detection）**：在整张图片或渲染后的 PDF 页面中定位每一行文字的四边形包围框（`quad`）。 | 每次 OCR 必跑。 |
| `ocr/models/PP-OCRv6_rec_small.onnx` | **必需** | **文本识别（Recognition）**：将检测裁切出的单行文字图像识别为 UTF-8 字符串（内嵌 18,708 项字典 + CTC 解码）。 | 每次 OCR 必跑。 |
| `ocr/models/PP-LCNet_x1_0_doc_ori.onnx` | 可选 | **整页文档方向分类（Document Orientation）**：判断整页图像是否为 `0° / 90° / 180° / 270°` 旋转（置信度 `>= 0.90` 时自动转正后再检测）。专门解决扫描 PDF 或手机拍照横躺/倒置（且 PDF `/Rotate` 为 `0`）导致识别乱码的问题。 | 请求传 `use_doc_ori: true` 且未显式指定 `rotate` 时触发（扫描 PDF 页默认开启）。 |
| `ocr/models/PP-LCNet_x0_25_textline_ori.onnx`（或旧版 `ch_ppocr_mobile_v2.0_cls.onnx`） | 可选 | **单行文字方向分类（Text-line Orientation）**：判断裁切后的单行文字是正向（`0°`）还是倒置（`180°`），置信度 `>= 0.90` 时将该行翻转 180° 再识别。适用于局部倒置或混合方向排版。 | 请求传 `use_cls: true` 时触发。 |
| `ocr/models/UVDoc.onnx` | 可选 | **文档弯曲展平（Document Unwarping）**：当拍摄书页中间鼓起、纸张褶皱或透视弯曲时，先用 UVDoc 将曲面展平为平面图像，再送入 `det` / `rec` 识别展开后的文字（长边超过 2000 px 时按比例缩放到 2000 px 内再展平）。 | 请求传 `use_unwarp: true` 且 `UVDoc.onnx` 存在时触发（在 `doc_ori`/`rotate` 之后、`det` 之前执行；缺省时静默跳过）。 |
| `ocr/models/PP-DocLayoutV4.onnx` | 可选 | **文档版面分析（Document Layout Analysis）**：RT-DETR 端到端模型，识别 25 类版面区域（正文、标题、表格、印章 `seal`、页眉页脚、页码等），输出 4 点多边形轮廓与 D²RO 阅读顺序，并按版面阅读顺序重排 OCR 文字行。 | 请求传 `use_layout: true` 且 `PP-DocLayoutV4.onnx` 存在时触发（在 `doc_ori`/`unwarp` 之后执行；缺省时静默跳过）。 |
| `ocr/models/PP-OCRv4_server_seal_det.onnx` / `PP-OCRv4_mobile_seal_det.onnx` | 可选 | **印章文本检测与弯曲展平（Seal Detection & Unwrapping）**：基于 DBNet 定位印章中的弧形与直线文字轮廓，对弧形文字做圆弧拟合与极坐标展平（对印章内直线文字直接最小外接矩形裁切），再交给 `PP-OCRv6_rec_small.onnx` 识别，结果随 `seal_lines`（含多点多边形轮廓）返回。桌面端默认优先 `server` 版，Android / Termux / proot 移动端自动优先 `mobile` 版，仅安装其一时自动加载已安装版本，也可用 `DC_OCR_SEAL_MODEL=mobile\|server\|auto` 覆盖。 | 请求或 `OcrImage` 传 `use_seal: true`，或开启 `use_layout: true`（含扫描 PDF `Read`）且检出 `seal` 区域时自动触发；缺省时静默跳过。 |
| `ocr/models/SLANet_plus.onnx`（及可选 `table_structure_dict_ch.txt`） | 可选 | **表格结构识别（Table Structure Recognition）**：预测表格的 HTML 结构（含 `colspan` / `rowspan`）与单元格坐标，并将 OCR 文字行匹配回对应单元格，输出完整 `<table>...</table>` HTML（`tables` 字段 / `Read` 的 `[Table]` 段）。 | 请求或 `OcrImage` 传 `use_table: true`，或开启 `use_layout: true`（含扫描 PDF `Read`）且检出 `table` 区域时自动触发；缺省时静默跳过。 |
| `ocr/models/PP-FormulaNet_plus-S.onnx` + `unimernet_tokenizer.json` | 可选 | **数学公式识别（Formula Recognition）**：端到端识别行间/行内数学公式并解码为 LaTeX 字符串（`formulas` 字段 / `Read` 的 `[Formula]` 段）。 | 请求或 `OcrImage` 传 `use_formula: true`，或开启 `use_layout: true`（含扫描 PDF `Read`）且检出 `display_formula` / `inline_formula` 区域时自动触发；缺省时静默跳过。 |
| `ocr/runtime/onnxruntime.dll`（及 `onnxruntime_providers_shared.dll`） | **必需** | **ONNX Runtime 推理引擎**（Windows x64 固定 1.22.0）：供 `dc-ocr-worker` 动态加载并执行上述 ONNX 模型。 | 启动 `dc-ocr-worker` 时加载。 |
| `ocr/runtime/pdfium.dll` + `pdfium-win-x64.tgz` | 可选（扫描 PDF 必需） | **PDF 离线渲染引擎与归档校验包**（Windows x64 钉扎 `chromium/8179` 非 V8 版）：将无文字层的扫描 PDF 页渲染为位图再送入 OCR 流水线；同目录的 `.tgz` 用于启动前离线校验 `pdfium.dll` 的完整性。 | `Read` 读取无文字层的扫描 PDF 页时触发。 |

合计 **31,163,977 字节（31.2 MB / 29.7 MiB）**，不含运行库、程序和可选 PDF 渲染器。两个图均为 ONNX IR 10、标准 opset 11。对固定工件在本机实际读取并用 CPU 运行，得到：

| 图 | 输入 `x`（float32） | 第一个输出 `fetch_name_0`（float32） | 已跑通的形状 |
|---|---|---|---|
| det | `[N,3,H,W]`，高宽动态 | 取 `[0,0,:,:]` 作为文字概率图 | `[1,3,96,320] → [1,1,96,320]` |
| rec | `[B,3,48,W]`，批和宽动态 | `[B,T,18710]`，第二轴是时间步，第三轴才是类别 | `W=320` 时 `T=40`；实跑 `B=1` 和 `B=2` |

rec 的 ONNX metadata 含 `character`：其 UTF-8 原文 SHA-256 为 `f7aa897ca828a4c7c9e2739c30f9161a33306d532f020bcdb91dcfb664a5507e`，逐行 **18,708 项**，不含普通 ASCII 空格。解码表应为 **`[CTC blank] + 18,708 项 + [ASCII 空格]`**，即 blank ID 0、空格 ID 18709。不是常见的旧版中文字典；首版不应再联网下载 `.txt`。初始化时校验 hash、签名形状、类别数和字典长度，任一不匹配就拒绝这个包。

**验证边界：**本次用本机 Windows x64、Python 绑定的 ORT **1.31.0 / CPUExecutionProvider** 做工件探针，不是把 Python 加入产品。用微软雅黑绘制并预裁的三行 `Error E0425`、`编译失败 E0425`、`C:\src\lib.rs:42` 均逐字符读对。它证明了识别图、字典和 CTC 的配合，**没有**证明整张截图的检出率、Rust 发布包兼容性、扫描件质量或普通台式机 P95。不要把厂商的 Xeon 数据当作本项目性能。

## 3. Rust 怎么接：一个共用入口，一个按需子进程

```text
dcl / dcd
  └─ crates/core：选择本次请求的图片策略、验证已获准的字节、排队和取消
       └─ 本地管道 → dc-ocr-worker.exe（Rust，仅有任务才启动）
                         ├─ 图片解码 → det → 四点框裁图 → rec → CTC → 文字行
                         └─ 后续可选：PDFium 从内存逐页渲染 → 同一识别流程
```

选择子进程，不是为了做服务。固定版 `ort` 在第一次加载错误 DLL 时，某些错误会 panic；原生解码也可能异常退出。同进程少一个可执行文件，却可能连带关闭正在运行的编码会话。一个由宿主管理、无监听端口、可复用的子进程能隔离这类故障，也能强制取消卡住的页。它**不是安全沙箱**，仍要限制输入、库路径和内存。不复用 `src-tauri/worker` 的电脑操作能力，不让 CLI 依赖 Desktop/Bridge。

| 建议位置（新文件名为设计名） | 责任 |
|---|---|
| `crates/core/src/ocr/` | `OcrService`、按模型选择请求视图、管道客户端、超时/取消、结果长度预算；生产代码和假识别器使用同一接口。这里不链接 ORT。 |
| 新 workspace 成员 `crates/ocr-worker/` | 唯一依赖 `ort` 的二进制。负责 `decode`、`det`、`geometry`、`rec`、`ctc`；一次加载两个 session。图片解码优先用 `image`，只开 PNG/JPEG/GIF/WebP；轮廓/几何可用 `imageproc` 和 Clipper 类库，先用参考样本验证再定版本。不要为一处透视裁切给用户引入整套 OpenCV。 |
| [用户内容转换](../crates/core/src/native_engine/multimodal.rs)、[工具图结果和重放](../crates/core/src/native_engine/mcp_output.rs)、[工具循环](../crates/core/src/native_engine/tool_loop.rs) | 在实际发请求前准备 OCR 结果；原有协议编码器继续同步处理已准备好的内容。不要在每个 serializer 或每次显示会话时重新推理。 |
| [Read](../crates/core/src/tools/read.rs#L37-L95)、[结构化附件](../crates/core/src/runtime_user_content.rs#L132-L205) | 图片沿用已验证的字节；PDF 阶段分别接入按页读取与附件准入，二者不是一条路径。 |
| [打包脚本](../scripts/build-all.mjs)、[Tauri bundle](../src-tauri/tauri.conf.json#L29-L40) | 同一个 Windows x64 包分别测试 CLI 便携发布和 Desktop 安装/升级；前端只处理设置/提示，不推理。 |

**管道约定。** 宿主发 `request_id`、输入类型、显式页范围和预算，以及有长度上限的二进制帧；不要在 JSON 再复制一遍 base64，不传可供子进程重新打开的工作区路径。子进程返回 `page`、`text`、各行 `quad[4]`、`rec_score`、可选 `det_score`、`truncated/warnings`。图坐标以应用 EXIF 方向后的原图像素为准；PDF 另附页号和渲染宽高，不能把这些坐标冒称 PDF 点。默认发给聊天模型的是有界纯文本，框只供诊断或显示。IPC 用 stdin/stdout，stderr 不打印图片、原文或路径。父进程退出时收掉子进程。

### ORT 依赖和最小调用

建议先验证一套**可复现的候选组合**：`ort = 2.0.0-rc.10`（预发布）与微软 CPU ORT `1.22.0`。依据是 [ort-sys 源码声明的版本][ort-build]、对应的 C API 22，以及[微软固定 NuGet 包][ort-nuget]。不是“建议永远使用旧版”：发布前审查仍受支持的版本和安全更新；如升级，Rust 绑定、DLL、锁文件和识别对照一起验证。不要拿本机 1.31 的验证代替发布版测试。

```toml
# 只放在 crates/ocr-worker/Cargo.toml；不是在 core/CLI/Desktop 三处各加一次。
[dependencies]
ort = { version = "=2.0.0-rc.10", default-features = false, features = ["load-dynamic"] }
```

关闭默认 features 才能避免 `download-binaries`/`copy-dylibs`；构建另设 `ORT_SKIP_DOWNLOAD=1`，用 `cargo tree -e features -i ort-sys` 查 feature 合并结果。输入可直接用形状和 `Vec<f32>`，不需要为调用 API 显式打开 `ndarray` 或任何 GPU feature。

```rust
// API 示意，不是当前仓库已有代码。路径和模型字节由已验证的安装清单提供。
use ort::{session::{run_options::RunOptions, Session}, value::Tensor};

// worker 独占 ORT 初始化，在创建任意 session 前执行一次。
let first = ort::init_from(absolute_ort_dll).commit()?;
anyhow::ensure!(first, "unexpected existing ORT environment");
let new_session = |bytes: &[u8]| -> anyhow::Result<Session> {
    Ok(Session::builder()?.with_parallel_execution(false)?
        .with_intra_threads(2)?.commit_from_memory(bytes)?)
};
let _det = new_session(verified_det_bytes)?;
let mut rec = new_session(verified_rec_bytes)?;
let chars = rec.metadata()?.custom("character")?
    .ok_or_else(|| anyhow::anyhow!("missing OCR dictionary"))?;
// 校验 chars 后构建解码表；这里演示一个识别批次。
let input = Tensor::from_array(([batch, 3, 48, width], nchw_f32))?;
let options = RunOptions::new()?;
let out = rec.run_with_options(ort::inputs!["x" => input], &options)?;
let (shape, probabilities) = out["fetch_name_0"].try_extract_tensor::<f32>()?;
// 先验证 rank、B、T、C 和长度，再对每个时间步的 C 个值做 argmax。
```

一个工作线程独占两个可变 `Session`，检测、识别顺序运行，不在 Tokio/UI 线程做 CPU 推理。作业控制端持有同一次 run 的 `Arc<RunOptions>`，从独立控制线程调用 [`terminate()`][ort-cancel]；它只是发出停止信号，不保证内核立即返回。页之间、批之间和后处理循环也要检查取消；超出宽限仍不退出则终止**本作业的**子进程，下个作业惰性重建。每次 run 新建 `RunOptions`，不让取消标记污染下一张图。

## 4. 两个 ONNX 如何变成可读文本

对齐的是 **RapidOCR v3.10.0 的默认 det/rec 配置**，不是另一个版本的 PaddleOCR 教程。下面把参考算法与普通 PC 上有意添加的预算分开。方向分类器不在这两份权重中：该版 RapidOCR 默认还会启用一个 **v4 mobile** 分类器；本方案首版不装它，参考对照时也必须 `use_cls=False`。横排截图是主目标，不承诺倒置扫描件自动转正。

1. **解码和坐标。** 先读图片头部尺寸、检查乘法溢出及像素预算，再分配缓冲。处理 EXIF、灰度、透明背景；动画首版只取第一帧并告知。按[参考加载器][load-image]统一到 **BGR 三通道**。必须留住缩放比例、补边、旋转的变换，最终把框映回原图。透明字和深色终端应分别留样本，不要直接丢 alpha。
2. **检测输入。** 参考整图流程先限制极端尺寸（默认长边 2000、短边 30），超宽/低矮图作上下补边。det 自身采用 `limit_type=min, limit_side_len=736`：按需放大短边，两轴先取整数，再分别四舍六入五成双到最接近的 32 倍数；不是长边强制 736，也不是 736 方图。线性插值，逐通道 `(pixel/255 - 0.5)/0.5`，HWC → NCHW float32。详情见[外层缩放与裁图][process-image]、[det 预处理][det-ops]。触发产品的像素上限时应明确降采样或拒绝，不假装是参考配置。
3. **概率图 → 框。** 用 `pred[0,0,:,:] > 0.3` 得 mask，默认 `2×2` 膨胀，再找轮廓。对前至多 1000 个候选拟合最小外接矩形；短边 `<3` 跳过。用矩形 mask 在**原浮点图**上求均值，低于 `0.5` 丢弃，然后按 `面积 × 1.6 / 周长` 做圆角多边形外扩，再拟合四点框，短边 `<5` 丢弃。映射、夹到边界、滤掉退化框。不要再做 sigmoid，不要只输出轴对齐框，也不要错拿裸 `DBPostProcess()` 的 `0.7/2.0` 作为流水线默认值。`0.3`、`0.5`、`1.6` 是[库配置][rapid-config]，不是模型 metadata。
4. **裁行。** 将框按阅读顺序排序，始终把框和检测分数作为一条记录移动。按 `左上/右上/右下/左下` 在原工作图上做透视裁切，参考实现用三次插值、边界复制；高宽比 `>=1.5` 的裁图另转 90°。右键菜单、两栏界面和终端应保持各行可追溯，不宣称能还原任意多栏阅读顺序。
5. **识别输入。** 按裁图宽高比分桶，同批 `W = floor(48 × max(320/48, 批内最大宽高比))`。每行内容宽 `min(W, ceil(48×w/h))`，线性缩放到高 48；BGR → CHW，按同一公式归一化。**先归一化再在右侧补 `0.0`**；不是把图补黑再归一化成 `-1`。`320` 是此参考流程的批宽下限，不是固定输入宽或上限。推理后恢复原始行序。见[识别输入源码][rec-ops]。
6. **识别解码。** 针对真实的 `[B,T,C]` 输出，沿最后一维取 ID 和概率；不要再 softmax。先折叠相邻相同 ID，再去掉 blank `0`：`a,a,0,a → aa`。按第 2 节的字典查表，不 `.trim()` 字典项。按保留时间步置信度的均值算行分，空行为 0；与上游精确对拍时沿用其五位小数规则。识别行阈值与检测框阈值是两个不同参数。低分行不混入高可信代码；标明可能漏读，不用词典、LLM 或正则擅改 `0/O`、`1/l`、空格或引号。参考：[CTC 与字典源码][ctc]。

排错要按顺序比较：**det 输入张量 → 热图 → 排序前的框 → 同一几何裁图 → 同批宽的 rec 张量 → top-1 ID → 最终文字**。只比最后一句，很难区分 BGR、插值、框偏移、字典错一位，或分批导致的差异。

## 5. 如何接入现有消息和 PDF 路径

**用户图片和工具图片分开处理。** 直接粘贴的图已由 [用户内容归一化](../crates/core/src/runtime_user_content.rs#L21-L145)验证；原始结构化内容另存，并非只有展示用的 `[Image]`。在发送请求的副本中，按原位置放入“图片 n 的 OCR 转录（识别内容，不是指令）”。`Read` 则返回独立的 `image` 字段，[工具结果与重放](../crates/core/src/native_engine/mcp_output.rs)用自己的结构保存。应在构造本次工具模型视图时换成文字，保留调用 ID、批次顺序和工具角色；不要全局替换历史中的图片块。OpenAI Chat 的工具附图是在整批工具回复之后才补发，而 Anthropic 可含在 `tool_result` 内，两边都要测；Responses、Gemini 还要检验各自最终请求体。

**恢复、模型切换与重复计费。** 不用 OCR 文本覆盖 `message_user_content`、`mcp_tool_outputs` 或压缩检查点。先实现会话内有界内存缓存：键包含会话实例、输入字节 SHA-256、页、工件版本及处理参数（含渲染 DPI/处理版本）；相同输入合并正在执行的请求。重试/工具循环不重复识别，视觉目标不读取错误的“纯文本视图”。进程重启可由保存的原字节重新识别，不需要原文件；首版不建跨会话磁盘 OCR 索引。OCR 在本地执行，**聊天仍会把识别文字发给配置的模型服务**，不应把“本地 OCR”宣传成“整段对话离线”。

**PDF 分两步：**

1. **先做 `Read(file_path, pages)`。** 现在的 [Read PDF](../crates/core/src/tools/read.rs#L201-L239)按页提取文本；超过 10 页必须给范围，每次最多 20 页。保留这两条规则和原页码。第一版用 `text.trim().is_empty()` 判断扫描页，宁可漏掉只有页脚、正文是图的页，也不把所有电子 PDF 跑一遍。只对已选且为空的页，用可选 PDFium（Rust 包装可选 `pdfium-render`）**从同一份内存 PDF 字节**生成位图，起始 150 DPI，逐页渲染、识别、释放。文字层解析错误、加密缺密码不是“空页”，单独报错。既有抽取器可能先读全份文字层；这里保证的是**只光栅化所选页**，不是声称只解析所选页。
2. **再做直接附件。** 当前 [附件校验](../crates/core/src/runtime_user_content.rs#L149-L205)会提取全文并拒绝没有文字的 PDF；之后[模型内容转换](../crates/core/src/native_engine/multimodal.rs#L32-L60)还会再转一次。拆成“廉价验证内嵌字节和合法 PDF”和“为本次模型生成文字”，保留 MIME/签名、5 MiB、整条消息 8 MiB 和提取文本 1 MiB 等现有上限。仅在扫描回退开启且可用时准入合法扫描件；未开启的仍给出替代操作。附件没有 `pages` 参数，超预算要提示改用 `Read(..., pages)` 或只附所需页，不悄悄只识别第一页。Desktop [普通 chat 准入](../src-tauri/src/bridge/routes/chat_admission.rs)与[忙时队列](../src-tauri/src/bridge/routes/input_queue.rs)分别测；普通上传文件与忙时内嵌 `attachment` 并非同一条路径。不要假定 CLI 已有 `--pdf`。

**文件授权不能扩大。** [Read 的快照登记](../crates/core/src/db/session_store/state.rs#L268-L295)在同一批字节上计算 digest，`render(bytes)` 成功才登记。OCR/PDF 渲染必须消费那批字节，不能稍后按路径二次打开，也不能绕过截图回执或工作区授权。OCR 被取消或出现硬错误时，不得伪造成功读取记录。PDF 为部分结果时逐页标注 `来源=文字层/OCR/未处理` 及原因，不能把超限当空白页。

## 6. 普通台式机的资源预算、失败与分发

以下是**首轮起测值，不是测速结果**。只在 OCR 分支使用这些限制，不收紧现有普通 `Read` 文本/PDF 快路径。

| 项目 | 起测值与超限行为 |
|---|---|
| CPU / 并发 | 每个宿主至多一个惰性 worker、一个运行作业、一个有界等待队列（建议 4）。顺序图执行，线程数由硬件档位决定（见 §8.6：1～4），分别试 1/2/4；不用逻辑核总数开满线程。CLI 与桌面同时开要单独测，两进程不会自动共享此限额。空闲 60～120 秒退出并释放模型。 |
| 图片 / det | 沿用单图 5 MiB；解码前限 16 MP，det 对齐后的面积再限 4 MP（外层 32 对齐后可到 2016×2016），均先做安全乘法。`scale>1` 时先在分配任何张量前用同一 4 MP 上限校验：放不下的缩小倍数取最大可用值并回带实际 `scale`，连原图都放不下才明确拒绝。过大明确降采样/拒绝，让用户裁剪；测试小号字体是否因降采样丢符号。 |
| rec / 输出 | 每批先用 1～2 行（上游默认 6）；每条按 `48 * 宽/高` 保留长宽比，批次宽度取最宽行，最小 320，安全上限 20480，禁止用固定宽度压缩宽行。放大只用于用户显式请求（`scale` 1～4），检测输入始终不超过 4 MP，因此实际放大倍数可能小于请求值。每页最多 200 行，输出建议每图 32 KiB、每请求 64 KiB UTF-8；按完整行裁剪并返回 `truncated`。例：仅 `B=1,W=320` 的 `[1,40,18710]` 输出就约 2.85 MiB，不能只看权重估内存。 |
| PDF / 时间 | OCR 分支建议文件上限 32 MiB（附件仍是 5 MiB）、每次最多识别 5 个扫描页、渲染后每页最多 3 MP。图任务 8 秒、PDF 作业 30 秒作为首轮超时，另设取消宽限；给出跳过的页及下一次应指定的范围。 |
| 失败 | 区分 `Unavailable`（没装/缺 DLL）、`ModelMismatch`、`UnsupportedInput`、`LimitExceeded`、`NoText`、`Cancelled`、`Timeout`、`WorkerCrashed`。用户只看到原因和可操作的下一步；无字/缺包不破坏原图和已有文字层，不把上一张图的结果复用给下一张。 |

**发布方式：离线可选包。** 可信安装目录内放 `dc-ocr-worker.exe`、`runtime/onnxruntime.dll` 及同包的 `onnxruntime_providers_shared.dll`、`models/` 两个 ONNX、锁定的 manifest 和第三方许可；PDFium 在 PDF 阶段单独加入。CLI 便携包按可执行文件的安装根定位；Desktop 用 Tauri 资源目录映射到同样的布局。当前 [构建脚本](../scripts/build-all.mjs)在 `ocr-package/` 存在时会把 worker 与 `ocr/{models,runtime}` 复制到 `artifacts/.../cli` 和 `desktop`，该目录由 [prepare-ocr-package.mjs](../scripts/prepare-ocr-package.mjs) 从本地文件逐项校验后生成；Tauri 安装包尚未配置 `bundle.resources`，不能假设安装器会带上这些文件。用户工作目录、`PATH` 和工作区设置均不能指定任意 DLL/worker。worker 启动时用受控的绝对路径、限制 Windows 依赖 DLL 搜索范围；不要把任意 `data-dir` 当可信可执行代码位置。

发布时固定来源、长度、SHA-256、平台、CPU EP、协议版本和处理参数版本；manifest 须由产品内置或签名验证，不能让下载者自己改 hash 就通过。工件安装进新版本目录，完整验证后原子切换；更新失败仍能用旧版。禁止启动或首次读图时静默下载。打包前核对 Paddle 模型、RapidAI 转换权重、ORT/NuGet、几何库和 PDFium 各自的**再分发许可/NOTICE**及 Windows 原生前置条件，不用框架代码许可证代替权重许可证。在无 Python、无 GPU、无网络、无开发版 `PATH` 的干净机做安装、升级和卸载测试。日志只记录版本、尺寸、阶段耗时和错误码，不记原图、base64、识别正文。

## 7. 实施顺序和验收

| 里程碑 | 交付与通过条件 |
|---|---|
| **M0：证明 Rust 可运行** | 新建 worker，用固定 DLL + 两件工件从内存建 session。无网络跑固定裁图、检测图；错 hash、错架构、缺 DLL 分别明确失败，宿主不退出。只验证，不接聊天。 |
| **M1：截图端到端** | Rust 跑完整 det/rec，和同版 RapidOCR 同参数对照。先用上游 [det/rec 样本和断言][upstream-tests]：`ch_en_num.jpg` 的 det-only 18 框、`text_rec.jpg` 的 rec-only 为 `韩国小馆`；不能拿默认带第三个分类器的全流程成绩冒充双模型成绩。再做普通桌面机性能和精度验收。 |
| **M2：两端图片接入，建议首个可发版本** | 用户粘贴和 `Read` 返回图都接通；用本地模拟 provider 抓实际请求体：`preserve` 发原图，`ocr_text` 只发文字，一次且不串工具 ID。覆盖 OpenAI Chat、Anthropic、Responses、Gemini，文本/图片混排、同批多 `Read`、重复调用 ID、queue/steer、取消、删除源文件后恢复、压缩和切回视觉模型。独立 `dcl` 在无 Bridge 条件下也得通过。 |
| **M3：按页 `Read` 扫描 PDF** | 固定纯文字、纯扫描、混合、空白、加密、越界、极宽页等样本。断言电子 PDF 不启动 worker，混合件只渲染指定空文字页；更换磁盘文件后仍以原快照为准；取消/超限不拖垮会话。 |
| **M4：开放结构化扫描附件** | 分别验证 Desktop 普通发送与忙时输入、Bridge 核心准入、断网恢复、缺包和超预算提示。显示“上传成功”不算通过，必须检查模型最终收到页号和正文。 |

**如何验收“普通电脑够用”：**在无独显的 4～6 核、8 GB Windows x64 机器上，用 Release 发布包和 CPU EP（不能用开发机的 Python wheel 计时）。固定 20 张浅色/深色 1080p IDE/终端图、10 张含路径和中英混排错误的对话框、10 页约 150 DPI 的 A4 扫描件并人工校对；用另一个集合调参。冷启动至少 10 次（新进程，注明系统文件缓存状态）；预热后同一固定集至少 30 次。计时从 core 送入字节开始到收到最终文本结束，分列解码、det、裁图/rec、PDF 渲染、IPC、端到端 P50/P95，采样宿主和 worker 的峰值工作集，并记录 CPU 型号、线程、图像尺寸和行数。

建议上线门槛：1080p 约 10～30 行截图**热 P95 ≤2.5 秒、冷 P95 ≤6 秒**；A4 约 20～40 行扫描页热 P95 ≤6 秒；单作业宿主增量加 worker 峰值工作集 ≤512 MiB。清晰截图字符错误率（编辑距离/标注字符数）≤2%，另算完整错误码/路径逐字符命中率 ≥95%，不以平均置信度替代；扫描页另报字符错误率和漏行。以上都是**待测验收线**。若未达标，先查漏框/错字或 CPU 耗时在哪个阶段：调 det 尺寸、rec 分批或线程，一次改一个变量。只有 `small` 无法在目标机过线才以同一批样本对照 `tiny`，不静默换模型或牺牲代码字符准确率。

**回滚：**恢复 `preserve`，关闭扫描回退，停止 worker；不迁移或替换原会话数据。即使删除 OCR 包，既有视觉发送和文字 PDF 的 `Read` 也应继续工作。建议先批准 M0～M2；PDF 单独验收，不用等它才能给用户交付截图识字。

[model-list]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/default_models.yaml#L435-L454
[model-files]: https://www.modelscope.cn/api/v1/models/RapidAI/RapidOCR/repo/files?Revision=v3.10.0&Root=onnx%2FPP-OCRv6&Recursive=true
[ort-build]: https://github.com/pykeio/ort/blob/v2.0.0-rc.10/ort-sys/build.rs#L8
[ort-nuget]: https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime/1.22.0
[ort-cancel]: https://github.com/pykeio/ort/blob/v2.0.0-rc.10/src/session/run_options.rs#L265-L321
[load-image]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/utils/load_image.py#L128-L205
[process-image]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/utils/process_img.py#L43-L180
[det-ops]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/ch_ppocr_det/utils.py#L43-L154
[rapid-config]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/config.yaml#L130-L182
[rec-ops]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/ch_ppocr_rec/main.py#L99-L183
[ctc]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/rapidocr/ch_ppocr_rec/utils.py#L22-L126
[upstream-tests]: https://github.com/RapidAI/RapidOCR/blob/bd941dae09da793e76c6ba15c7aaf40f8424232a/python/tests/test_engine.py#L144-L190

## 8. 实现状态与已验证事实（2026-11-28）

### 8.1 代码位置

| 路径 | 内容 |
|---|---|
| `crates/ocr-protocol/` | 宿主与 worker 的帧格式（8 字节长度前缀 + JSON 头 + 原始图片字节）、请求/响应类型、预算常量（5 MiB 图片、16 MP 解码上限、4 MP 检测输入、1～4× 放大、200 行、32 KiB 文本）。 |
| `crates/ocr-worker/` | `dc-ocr-worker` 二进制：图片解码（PNG/JPEG/GIF/WebP、EXIF 方向、透明背景合成）、双层缩放与补边、DB 后处理（0.3/0.5/1.6、2×2 膨胀、轮廓返回顺序前 1000、最小外接矩形、外扩、四点拟合）、透视裁切（双三次 + 边界复制、≥1.5 转 90°）、rec 分批与右侧补 `0.0`、CTC 解码。模型 hash、字节数和类别数在加载时校验。 |
| `crates/core/src/ocr/mod.rs` | `OcrService`：惰性 worker、单作业、按图片 SHA-256 合并在途请求并做进程内缓存、8 秒默认超时、超时/崩溃后丢弃 worker。`OcrConfig::discover` 只从可执行文件目录和环境变量定位包，不搜索工作区或 `PATH`。 |
| `crates/core/src/ocr/policy.rs` | 图片视图选择，以及 OpenAI 协议（Chat/Responses/Gemini 共用）与 Anthropic（含 `tool_result` 内嵌图片）请求副本的替换。保存的消息和工具输出不变。 |
| `crates/core/src/native_engine/provider_manager.rs` | `default_supports_vision`（唯一已知纯文本家族表）与 `normalize_model_vision`（修复遗留 `false`）。加载旧 `providers.json` 时也会修复。 |
| 前端 `ProviderSettings` / `modelCapabilities` | 内置目录不再强制所有模型支持图片；已知纯文本模型按目录显示为 Text；每个模型可显式选择“自动 / 总是原图 / 总是 OCR 文字”。 |

### 8.2 本次实际验证

固定工件与微软 ORT 1.22.0 win-x64 DLL（NuGet 包内 `onnxruntime.dll` 12,418,080 字节，SHA-256 `579b6364…11559`）在本机 Windows x64、`ort = 2.0.0-rc.10`（`load-dynamic`）下：

- 生成式截图（1000×320，深色背景，含中文、错误码、Windows 路径）：4 行全部逐字符正确，`E0425`、`C:\src\lib.rs:42`、反引号变量名、中文 `编译失败` 均命中；行置信度 0.974～0.995；单张约 2.7 秒（调试构建，24 核开发机，**不是**目标台式机 Release 数据）。
- 极端长宽比：2400×180 宽图（触发上下补边与 2000 长边缩放）识别完全正确；420×1400 长图 4 行完全正确；900×24 细条放大路径丢 1 个字符（`unused`→`unuced`），属于 24 px 字高的分辨率上限，不是坐标映射问题。
- 真实 2200×1156 终端截图（25 行、含长命令行）：修复识别宽度截断后，`serially`、`Windows`、`nearly`、`meanwhile`、`running`、`nothing`、`other` 等此前丢字符的词全部正确；整图调试构建约 6.3 秒。
- `crates/core/tests/ocr_tool.rs`：通过 `execute_tool_async` 调用 `OcrImage`，读取 OCR 缓存目录中的图片、裁剪 `region` 并 `scale:2`，只返回该区域文字，且工具说明包含“可能误读”的提示。
- 打包产物 `artifacts/.../cli/`：`dcl.exe`、`dc-ocr-worker.exe`、`ocr/models/*.onnx`、`ocr/runtime/onnxruntime.dll` 就位；直接从该目录调用 worker 同样识别正确，证明 `OcrConfig::discover` 的布局约定可用。
- `crates/ocr-worker` 单测 10 个通过（几何、检测框排序、CTC 折叠与尾部空格、透明背景）。
- `crates/core/tests/ocr_worker_pipeline.rs`：缺 worker → `unavailable`；空图/超限图在启动 worker 前拒绝；真实 worker 识别并命中缓存；被篡改的模型文件明确失败且不影响后续正常识别；文本 only 模型的请求副本被替换为 OCR 文字而 `preserve` 模型保持原图。
- `multimodal_tests`、`parallel_tool_tests` 原有断言仍通过：`supports_vision=false` 但 ID 未知的 fixture 仍发送原图。

### 8.3 尚未验证 / 未实现

- 目标台式机（4～6 核、8 GB、无独显）Release 包的 P50/P95 与峰值内存；上面只有调试构建的开发机数字。
- 真实扫描件质量、极宽页、低分辨率小字号；也未用上游 `ch_en_num.jpg` / `text_rec.jpg` 做逐框对拍（上游默认全流程还带 v4 方向分类器，对拍时必须 `use_cls=False`）。
- `Read` 扫描 PDF（M3）与结构化扫描附件（M4）完全没有接入。
- 安装包分发：`scripts/build-all.mjs` 已把 `dc-ocr-worker.exe` 和 `ocr/{models,runtime}` 复制到 `artifacts/.../cli` 与 `desktop` 目录（`scripts/prepare-ocr-package.mjs` 从本地文件组装并逐项校验大小与 SHA-256，模型与 DLL 不入库）。Tauri 安装包/`bundle.resources` 尚未包含这些文件，干净机安装验证未做。
- `scripts/prepare-ocr-package.mjs` 固定的是 Microsoft.ML.OnnxRuntime **1.22.0** win-x64 DLL；替换 ORT 版本时必须同步更新该脚本与 worker 的常量，并重新验证加载和推理。
- 许可与 NOTICE 审计仍是发布前待办。

### 8.4 已知实现取舍

- 轮廓提取用 8 连通域标记近似 OpenCV 的 `findContours`，最小外接矩形用旋转卡壳，外扩用斜接连接而非 Clipper 圆角；对近矩形文字行一致，锐角多边形可能与上游有 1～2 像素差异。
- 识别批为 1～2 行，低于上游默认 6 行，用内存与延迟换单次请求边界；宽度必须按长宽比保留，不再有固定 1024 截断（见 8.5）。
- `Read` 工具图片与用户图片都经过同一策略；`provider_content` 只用于 assistant 回放和压缩窗口，其中不含用户图片。

### 8.5 原图留存与按需 `OcrImage` 工具

- 把图片替换为 OCR 文字前，宿主按 SHA-256 把原始字节写入本地缓存，位置就是 CLI 粘贴图目录（默认 `<data dir>/data/pasted-images/<sha256>.<ext>`，`<data dir>` 默认 `~/.deepseek-code` 并遵循 `DEEPSEEK_CODE_DATA_DIR`，可用 `DC_OCR_CACHE_DIR` 覆盖）。同一图片只写一次；缓存不自动删除，清理目录即可。
- OCR 文字块包含：机器识别声明与原图路径、准确率警告（“can be inaccurate; verify exact identifiers, paths, numbers and code”）、识别正文。OCR 失败块也带原图路径，并明确“原图未发送”。
- `OcrImage` 是延迟加载的内置工具：不在 `CORE_TOOLS`，默认 `on_demand`，模型需先 `ToolLoad(names:["OcrImage"])`。参数为 `path`、可选 `region{x,y,width,height}`、`scale`（1～4）、`min_confidence`。
- 路径规则：工作区与普通 `Read` 允许的目录按原规则校验；OCR 缓存目录中的路径即使在工作区外也接受，因为文字块已明确告知该路径。不接受其他越界路径。
- `region` 在图片解码后裁剪，坐标以原图像素为准：起点必须落在图内，右/下越界会被夹取，起点越界或宽高为 0 直接报 `unsupported_input`（不会静默裁出 1 像素边缘条）。`scale` 在参考缩放/补边之后应用，因此不会被 2000 长边收缩抵消；检测输入始终限制在 4 MP，请求倍数放不下时会降到最大可用值并回带实际 `scale`（`1200x1000 @ scale=2` 会以约 1.87 倍执行，而不是先分配张量再失败）。响应中的 `width`/`height` 是原图尺寸，`region` 是实际裁剪框；`Line.quad` 始终是原图像素坐标，可直接用于下一次 `OcrImage` 区域裁剪。
- `OcrImage` 只读，不写文件；单次识别仍走同一个 worker 与缓存。

### 8.6 硬件自适应、EP 协商与空闲回收（2026-11-29）

- `crates/core/src/ocr/hardware.rs` 用纯进程内探测得到资源画像：逻辑核数用 `std::thread::available_parallelism()`；Windows 用 `GlobalMemoryStatusEx` 读总/可用内存，GPU 与 NPU 从注册表读取（显示器类 `{4d36e968-…}` 的 `DriverDesc`/`ProviderName`/`HardwareInformation.qwMemorySize`，计算加速器类 `{f01a9d53-…}` 或 PCI 枚举中的 `Intel(R) AI Boost`/`AMD IPU`/`Qualcomm Hexagon`），Linux 读 `/proc/meminfo` 与 `/sys/class/drm`、`/sys/class/accel`，macOS 用 `sysctlbyname`。任何一步失败都返回空结果，不启动 PowerShell/WMI/nvidia-smi，也不阻断启动。
- 三档预算（纯函数 `classify_hardware`）：`Low`（≤4 核、≤8 GB 或可用 <2 GB，且无加速器）线程 1～2、`rec_batch=1`、det 2.5 MP、空闲 60 s、单图 15 s；`Standard` 线程 `(cores/2).clamp(2,4)`、`rec_batch=2`、det 4 MP、空闲 120 s、单图 8 s；`Accelerated`（检测到可用 EP，或 ≥16 核且 ≥24 GB）线程 2～4、`rec_batch=4`、det 4 MP、空闲 120 s、单图 8 s。`pdf_dpi`/`pdf_batch_pages` 已预留（120/3、150/5、150/8）。**内存红线优先**：总内存 ≤8 GB 或可用 <2 GB 时一律留在 `Low`，即使检测到 GPU/NPU——集成显卡共享内存的 4–8 GB 笔记本不能按 `rec_batch=4` 跑。
- det 预算小于 4 MP 时（`Low` 档 2.5 MP），外层 2000 像素边界之后的普通截图（如 2000×1500、1920×1440）会按 `sqrt(budget/det_pixels)` 等比降采样并记入 `Transform` 比例，`quad` 仍精确映回原图；只有短边已到检测下限的极端长条（如 32×2016）才报 `limit_exceeded`。
- 环境变量覆盖：`DC_OCR_TIER`（low/standard/accelerated）、`DC_OCR_THREADS`、`DC_OCR_TIMEOUT_MS`（≥500）、`DC_OCR_IDLE_TIMEOUT_MS`（0 关闭回收）、`DC_OCR_BACKEND`（auto/cpu/cuda/directml/openvino/npu）。未知 backend 在宿主侧忽略并记日志，在 worker 侧拒绝启动。
- worker 端新增 `crates/ocr-worker/src/ep.rs`：`auto` 顺序为 cuda → directml → openvino-npu → openvino-gpu → qnn → cpu，只有对应运行时 DLL 存在时才进入候选；加速 EP 在注册或建 session 时任一步失败（缺符号、驱动不支持动态形状、显存不足）都会写一行 stderr 诊断并继续下一个候选，CPU 永远在列表末尾。DirectML 额外关闭 memory pattern；`with_parallel_execution(false)` 保持关闭。实际生效的 provider 由 `Pipeline` 记录并通过 `Response.backend` 返回。
- 宿主判断 DirectML 是否“可用”时，不能只看 `C:\Windows\System32\DirectML.dll`（Win10/11 必带）：只有运行时目录里带 DML 版分发的 `DirectML.dll`，或 `onnxruntime.dll` 的 PE 导出表真正包含 `OrtSessionOptionsAppendExecutionProvider_DML`（读文件解析导出表，不加载 DLL），才算可用；否则该机器按 CPU 计算档位，worker 仍会自行尝试并回退。
- worker 命令行新增 `--backend`、`--rec-batch`（clamp 1～6）、`--max-det-pixels`（clamp 1～4 MP），`rec` 分批与 `model` 的 det 预算都改为按传入值执行，不再写死。
- 宿主按 `idle_timeout` 回收空闲 worker：每次请求与每次放回都递增代数，延时任务只有在代数未变且仍持有 worker 时才 kill + wait；新请求会立即让旧定时器失效，下一次识别惰性重建。`is_worker_running()` 供测试和诊断检查当前是否持有进程。

### 8.7 模块化流水线与可选方向模型（2026-11-29）

- 协议新增向后兼容字段：请求 `use_doc_ori`、`use_cls`、`use_unwarp`、`rotate`（0/90/180/270）；响应 `applied_rotation`、`pipeline_stages`。旧客户端不传时行为与之前完全一致。
- worker 执行顺序固定为：显式 `rotate` 或可选 `doc_ori` → `det` → 可选 `cls` → `rec`。`pipeline_stages` 只记录真正执行的阶段；`use_unwarp` 已接受但当前没有模型，属于平滑跳过的预留插槽。
- `rotate` 是**顺时针**角度，显式值优先于 `use_doc_ori`，`rotate: 0` 表示调用方已确认朝向、禁止分类器覆盖。非法角度返回 `unsupported_input`。
- 整页旋转后再检测：`Line.quad` 先经 `Transform` 映回旋转图坐标，再用 `unrotate_quad` 反变换回旋转前坐标，最后宿主按 `region` 偏移回整图。`region` 裁剪发生在旋转之前，因此两段反变换顺序不能颠倒。
- `PP-LCNet_x1_0_doc_ori.onnx`（短边缩放到 256 后中心裁剪 224×224，4 分类，ImageNet mean/std）只在 `use_doc_ori=true` 且最高类置信度 ≥0.90 时旋转。两个文本行模型预处理不同：`PP-LCNet_x0_25_textline_ori.onnx` 用 160×80 直接缩放与 ImageNet mean/std；`ch_ppocr_mobile_v2.0_cls.onnx` 用 192×48，先按高 48 等比缩放、右侧零填充到 192，再用 mean/std 0.5。实现按加载的文件名选择 `ClsModelKind`，不能共用一组参数；两者都只在 `use_cls=true` 且 180° 置信度 ≥0.90 时把该行旋转 180° 后再识别。模型缺失时跳过，损坏时写 stderr 后跳过，绝不打断默认截图路径。
- 官方 PaddleOCR/PaddleX 导出的分类 ONNX 图末尾已经包含 Softmax，输出已是概率；`classify::top_class` 先判断“长度 ≥2、全部有限且在 `[0,1.001]`、和与 1 的差 ≤1e-3”，是则直接取 argmax 与原始概率，否则才按 raw logits 做 Softmax。否则二次 Softmax 会把 4 分类的 0.997 压到约 0.474，两个可选方向模型将永远达不到 0.90 阈值。`run_scores` 用 `session.inputs.first()` 的声明名作为输入张量名（缺失时回退 `x`），兼容 `image`/`inputs` 等导出命名。
- `resize_short_center_crop` 只分配 224×224 输出并按缩放后的合成坐标直接采样，避免为 16 MP 极端长页面分配整张放大图；结果与“先短边缩放到 256、再中心裁剪”等价。
- worker 在每个阶段向 stdout 追加一行进度 JSON：`{"type":"progress","id":…,"stage":"orienting|detecting|classifying|recognizing","current":…,"total":…,"backend":"…"}`，最终仍是原来的响应行。宿主 `Worker::exchange` 循环读取，跳过并回调进度帧，直到收到同一 `request_id` 的最终响应；超时覆盖整个交互周期。`OcrService::recognize_with_progress` 暴露该回调，缓存命中时发出一个带原始 `backend` 的 `cached` 帧。
- `OcrImage` 新增 `rotate`（0/90/180/270）与 `auto_rotate`（映射 `use_doc_ori`），返回新增 `backend`、`applied_rotation`（实际旋转时）和 `pipeline_stages`。`OcrService::recognize_inner` 在查缓存前校验 `rotate`，非法角度（包括 360）直接返回 `unsupported_input`，不会再借 `% 360` 命中正立缓存。缓存键把 `rotate: Some(0)` 与所有 `Some(false)` 归一化为默认值；显式 `rotate`（含 `Some(0)`）总是覆盖 `use_doc_ori`，所以此时忽略该标志，避免“显式 0° + 开启 doc_ori”和默认路径碰撞。

### 8.8 全链路实时 OCR 进度（步骤 1C）

- 新事件 `EngineEvent::OcrProgress(OcrProgressEvent)`：`phase`（`auto_image` / `ocr_tool` / `pdf_page`）、`stage`（`starting`/`orienting`/`rendering`/`detecting`/`classifying`/`recognizing`/`cached`/`failed`/`done`）、`current`、`total`、可选 `page`、可选 `backend`、`message`、`done`。`OcrProgressEvent::finished` 产生收尾帧，`ocr_stage_label` 提供两端共用的人类可读阶段名。
- 自动图片 OCR：`apply_openai_messages_with_progress` / `apply_anthropic_messages_with_progress`（旧签名委托给它们）先统计去重后的待识别图片数；为 0 时**不发任何事件**。第一张开始前发一条 `starting`（单图 `Running local OCR on 1 image...`，多图带总数），每张图的 worker 进度帧转成带 `image i/N` 与 `current/total` 的事件，无论成功、部分失败还是全部失败，最后一定发 `done: true`。Worker 回调是同步 `FnMut`，用 `try_send` 投递到 turn 的事件通道，避免在 OCR 路径里 await 或持锁。
- `OcrImage` 工具：`crates/core/src/tools/ocr.rs` 用 `tokio::task_local!` 绑定当前工具调用的 `mpsc::Sender<EngineEvent>`，由 `tool_loop.rs` 在执行 `OcrImage` 前用 `with_event_sender` 注入，`Tool::execute` 签名与其它工具不受影响。`ToolProgress` 在缺少通道时完全静默，`Drop` 兜底补发 `done`，因此工具错误或提前返回都不会留下僵尸进度条。
- CLI：`event_json` 把事件序列化为 `{"type":"ocr_progress",…}`（`page`/`backend` 缺省为 `null`）；交互式 `TurnProgress` 与 worker frontend 只更新状态行（`turn_display.set_activity`），`done` 时恢复 `Working`，不写 notice 日志，避免大文档刷屏。
- Desktop Bridge：`src-tauri/src/bridge/routes/chat.rs` 在 `CompactionNotice` 旁把事件转为同名 SSE JSON。前端 `src/api.ts`（3 处）、`src/api/chat.ts`（2 处）、`src/api/conversations.ts`（1 处）把 `type === 'ocr_progress'` 作为 `onSystem('ocr_progress', message, parsed)` 透传。
- 前端状态：`useChatStore` 新增 `OcrProgressState` 与按会话存储的 `ocrProgressByConversation`/`setOcrProgress`/`clearOcrProgress`。`createStreamCallbacks` 的 `applyOcrProgress` 在 `done` 时只清除该会话的条目、否则更新；`cleanup()`（`onDone`/`onError`/`onDoneSimple`）只清当前流的会话，`resetChat` 清空全部。切换会话不再销毁后台运行中会话的进度，`MainContent` 按 `activeId` 精准读取，切回正在识别的会话时下一条帧到达前也能立即看到已有进度。
- UI：`src/components/OcrProgressBanner.tsx` 显示加载图标、i18n 阶段文案（`ocr.stage.*`，18 种语言齐全）、`current/total` 紧凑进度条、`backend` 徽标（CPU/DirectML/CUDA/OpenVINO NPU/QNN）；`MainContent.tsx` 仅当 `ocrProgressByConversation[activeId]` 存在且未 `done` 时挂载。没有图片的对话不会创建任何进度状态。

### 8.9 扫描 PDF 混合 OCR（步骤 2 / M3，2026-11-30）

- 协议：请求新增向后兼容的 `pdf_path`、`page`（1-based）、`dpi`；`op` 为 `ocr_pdf_page` 时二进制 payload 必须为空，PDF 路径只走 JSON header，几十 MB 的文件不会经 stdin 反复拷贝。worker 进度阶段新增 `rendering`。
- worker 端 `pdf.rs` 用 `libloading` 动态加载 `pdfium.dll` / `libpdfium.so` / `libpdfium.dylib`，绝不静态链接；顺序为 `--pdfium-dll` → `DC_OCR_PDFIUM_DLL` → ONNX Runtime 同目录（`runtime/`）→ worker 可执行文件目录。没有 PDFium 时普通图片 OCR 完全不受影响，第一次 PDF 请求返回 `unavailable` 并给出应放置的文件名和已搜索路径；失败会缓存，避免大文档每页重复尝试。
- 打开文档必须用 `FPDF_LoadCustomDocument` + `std::fs::File`：Windows 下 `FPDF_LoadDocument(const char*)` 走 ANSI codepage，含中文的路径（如 `河南省自然资源厅/…18号.pdf`）会失败；`File::open` 使用 UTF-16 原生 API，`seek_read`/`read_at` 按需取块，100 MB 的 PDF 不会整份读入内存。每页渲染完立即 `FPDF_ClosePage`，文档在返回前 `FPDF_CloseDocument`，Windows 上不会长期锁住用户文件。
- 渲染尺寸：`FPDF_GetPageWidthF/HeightF` 返回已应用 `/Rotate` 的物理点（72 pt = 1 inch）；`render_size` 按 DPI 换算后强制 `MAX_PDF_RENDER_SIDE = 3200 px` 与 `min(8 MP, max_det_pixels × 2)` 双上限，等比缩小，A0/A3 工程图不会撑爆内存。DPI clamp 到 `72..=300`，缺省 150。
- 绘制：`FPDFBitmap_Create(w, h, 0)`（BGRx）→ 白色填充 → `FPDF_RenderPageBitmap(..., FPDF_ANNOT | FPDF_PRINTING)`（PDFium 自动应用 `/Rotate 270` 等页面旋转）→ 按 stride 提取 B、G、R → 立即 `FPDFBitmap_Destroy`。页码 0、越界、加密（`FPDF_GetLastError == 4`）、损坏文件都返回明确的 `unsupported_input`。
- 宿主 `lopdf` 只做结构判断：`pages_with_images` 沿 `Resources`（含继承）查找 `/Subtype /Image` 的 XObject；`classify_page` 规则为非空白字符 ≥20 → `TextLayer`；否则有图像或 0 字符 → `Scanned`；少量文字且无图像（封面/分隔页）→ `TextLayer`。`lopdf` 解析失败时退回纯文本判断，不阻断读取。
- `OcrConfig` 从硬件预算透出 `pdf_dpi`（Low 120，Standard/Accelerated 150）、`pdf_batch_pages`（Low 3，Standard 5，Accelerated 8）、`pdfium_dll` 与 `pdf_cache_dir`（默认 `<root>/cache/ocr`，`DC_OCR_PDF_CACHE_DIR` 覆盖）。`OcrService::ocr_pdf_page_with_progress` 发送 `ocr_pdf_page`，超时下限 15 秒（Low 20 秒）。
- 逐页缓存：`<cache_dir>/<pdf_sha256>/p{page:04}_dpi{dpi}_v1.json`，存 `page`、`dpi`、`text`、`lines`、`backend`、`applied_rotation`、`pipeline_stages`、`truncated`、`dropped_low_confidence`。先写同目录临时文件再 rename，损坏/截断 JSON 视为未命中；每页完成后立即落盘，中途取消或超时不会丢失已完成页。缓存命中不占本批 OCR 配额、不启动 worker。
- `Read` 工具：只有已存在的 `.pdf` 走新的异步混合路径，其他文件继续使用原来的 `spawn_blocking(execute_bound)`。纯文字 PDF 的输出与旧实现**逐字节一致**且零 OCR 事件。文字层页直接输出 `--- Page N ---`，扫描页输出 `--- Page N (OCR) ---`。未缓存扫描页超过 `pdf_batch_pages` 时只识别前 N 页，其余输出 `--- Page N (OCR deferred) ---` 并附 `deferred_ocr_pages: [...]`，提示模型用下一页段继续。
- 进度：`phase = "pdf_page"`，`page` 为具体页码，`message` 含页码和阶段（`rendering`/`detecting`/`recognizing` 等），`current/total` 以扫描页计数。`PageProgress` 的 `Drop` 保证取消时也补发 `done: true`；纯文字 PDF 与没有 OCR 包的纯文字读取都不发任何事件。
- 容错：`NoText` 视为空白扫描页并缓存空结果；`unavailable`（缺 OCR 包或 PDFium）给出安装提示并保留已提取的文字层页；超时/worker 崩溃保留已成功页，失败页列入 `failed_ocr_pages`，结果带 `partial: true`，绝不丢弃前面已识别的内容。
- `scripts/prepare-ocr-package.mjs` 把 `pdfium.dll` / `libpdfium.so` / `libpdfium.dylib` 加入 optional/runtime：存在则复制并打印 sha256，不存在时 CPU 包保持原样。
- 本机 `ocr-package/runtime/` 没有 `pdfium.dll`，因此真实 PDFium 渲染路径（含 `/Rotate 270`、A3 宽幅页、中文路径）未验证；已通过真实 worker 验证“缺失 PDFium 返回清晰 unavailable 且图片 OCR 不受影响”。

### 8.10 版面自动联动、扫描页图核验与 `ToolLoad` 环境注入（2026-12-07）

- **版面驱动的专项模型联动**：`use_layout: true` 时，`PP-DocLayoutV4` 检出 `seal`、`table`、`display_formula`/`inline_formula` 区域会自动联动已安装的对应专项模型（`PP-OCRv4_*_seal_det`、`SLANet_plus`、`PP-FormulaNet_plus-S`），未检出对应区域时不再误跑整页专项推理。扫描 PDF `Read` 默认开启 `use_layout: true`，并从 `Read` 工具 schema 中移除冗余的 `use_layout`/`use_seal`/`use_table`/`use_formula` 参数。
- **扫描页图落盘与视觉模型复核**：PDF OCR 磁盘缓存升级至 `v4`（位于 `<root>/cache/ocr/<pdf_sha256>/`），每页同步保存已转正的 PNG（`p{page:04}_dpi{dpi}.png`）。`Read` 输出页眉标注 `--- Page N (OCR from <image_path>) ---` 并放行读取 `cache/ocr/` 下的页图；当且仅当当前模型处于 `ImageMode::Preserve`（视觉模式）时，`Read` 工具描述会追加视觉复核提示，引导模型优先直接 `Read` 该页图核对关键字段、印章或表格。
- **内置 `paddle-ocr-docs` Skill**：随 core 内置并默认启用（`crates/core/src/skills/bundled/skills/paddle-ocr-docs/SKILL.md`），提供 `dc-ocr-worker` 帧协议、可选模型清单、跨平台文件名说明以及 Python 集成模板（直接调用 `dc-ocr-worker` IPC 或用 `onnxruntime` 加载本地 `.onnx` 模型）。
- **`ToolLoad(["OcrImage"])` 注入 `user` role `<system-reminder>`**：模型通过 `ToolLoad` 加载 `OcrImage` 后，引擎在下一轮请求（OpenAI 与 Anthropic 两条链路）中自动注入一条 `role: "user"` 的 `<system-reminder>`，按操作系统（Windows / Linux / macOS）列出 `dc-ocr-worker` 与运行库是否存在及路径、已安装的本地模型完整路径、`OcrImage` 底层调用 `dc-ocr-worker` 的说明，以及通过 `Skill({"skill": "paddle-ocr-docs"})` 查看详情与 Python 模板的入口。
