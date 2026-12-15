# 开发交接：给 Agent 使用的通用模型权重工具 `model-tool`

**交付目标**：让 Agent 不加载推理框架、不启动模型，就能从本地权重定位张量、读取任意小块、查异常、比较两个版本，并把选中的数据交给脚本。交付独立 Rust 库、同名 CLI、自动化测试和一份能照着执行的 README。本文是开发约定，不代表工具已经实现。

建议项目名 `deepseek-model-tools`，放在独立 Cargo 项目中。第一版只做本地 SafeTensors。Qwen3-TTS 是真实验收样本，不是实现依赖；不得修改 `deepseek-code` 的推理路径、构建选项或原始权重。无需 GPU、账号、联网下载、Python 环境或常驻服务。

## 1. 从使用方式倒推接口

Agent 先用 `info` 和 `list` 找到名字，再用 `read` 或 `stats` 缩小范围。比较版本用 `compare`。需要做 SVD、画图或验证新算法时，用 `export` 给临时脚本，不把整块矩阵塞进对话。

```bash
# 在工具项目根目录执行。示例输入由第 6 节要求的夹具生成器创建。
set -euo pipefail
cargo build --locked --release
tool=./target/release/model-tool
mkdir -p temp
work=$(mktemp -d temp/model-tool.XXXXXXXX)
cargo run --locked --example make_fixture -- "$work"
model="$work/single.safetensors"
"$tool" info "$model"
"$tool" list "$model" --prefix 'block.' --limit 2
"$tool" read "$model" --tensor block.a --slice '0:2,1:3'
"$tool" read "$model" --tensor block.a --sample 3
"$tool" stats "$model" --tensor block.a
"$tool" compare "$model" "$work/sharded" --tensor block.a --other-tensor block.b
"$tool" export "$model" --tensor block.a --slice '0:2,1:3' --output "$work/part.npy"
"$tool" export "$model" --tensor block.a --output "$work/part.safetensors"
"$tool" compare "$model" "$work/part.safetensors" --tensor block.a
```

可选的下游脚本示例（仅这段需要 NumPy，在上面的同一 shell 中执行）：

```bash
python3 - "$work/part.npy" <<'PY'
import sys
import numpy as np
x = np.load(sys.argv[1], mmap_mode="r", allow_pickle=False)
assert x.dtype == np.dtype("<f4") and x.shape == (2, 2)
assert x.tolist() == [[1, 2], [5, 6]]
PY
```

## 2. 稳定的 CLI 与 JSON 协议

下表中的 `MODEL` 是本地单文件、分片索引或目录。名称按 UTF-8 精确匹配，区分大小写。所有操作默认输出 JSON，也接受全局 `--json`。除 `--help`、`--version` 外，每次调用只向 stdout 写一个 UTF-8 JSON 对象和换行，失败也一样。诊断信息走 stderr，默认不记录权重值。调用方按 `schema_version` 和 `error.code` 判断结果，不解析自然语言。

| 库能力 | CLI | `data` 必须包含的内容 |
| --- | --- | --- |
| `ModelInfo` | `info MODEL` | `format`、`file_count`、`tensor_count`、`element_count`、`data_bytes`、`by_dtype`（按 dtype 统计张量数、元素数、数据字节数）。不把存储元素数称作可训练参数量。 |
| `TensorList` | `list MODEL [--prefix P] [--contains S] [--dtype D] [--offset N] [--limit N]` | `total`、`items`、`next_offset`。每项含 `name, dtype, shape, element_count, data_bytes, file, file_offset`。`file` 相对模型根目录，`file_offset` 是从文件开头算起的首字节位置。 |
| `TensorRead` | `read MODEL --tensor NAME [--slice SPEC] [--sample N]` | `name, dtype, shape, selection_shape, count, values`。`shape` 是原形状，`count` 是实际返回的元素数。抽样时额外返回 `flat_indices`。 |
| `TensorStats` | `stats MODEL --tensor NAME [--slice SPEC]` | `name, dtype, selection_shape, count, finite_count, zero_count, nan_count, pos_inf_count, neg_inf_count, min, max, mean, std, rms, zero_fraction, max_abs_index`。 |
| `TensorCompare` | `compare LEFT RIGHT --tensor NAME [--other-tensor NAME] [--slice SPEC]` | `left_name, right_name, left_dtype, right_dtype, selection_shape, count, equal_count, max_abs_diff, mean_abs_diff, rmse, cosine, max_abs_diff_index`。默认右侧同名；允许两侧是同一文件。 |
| `TensorExport` | `export MODEL --tensor NAME [--slice SPEC] --output PATH` | `output, format, name, shape, source_dtype, output_dtype, file_bytes`。`shape` 为导出形状，`file_bytes` 含头部。返回文件信息，不回显数据。 |

第 1 节切片的完整成功示例：

```json
{"schema_version":1,"ok":true,"op":"read","data":{"name":"block.a","dtype":"BF16","shape":[3,4],"selection_shape":[2,2],"count":4,"values":[1,2,5,6]}}
```

失败示例（`--slice '0:4,:'` 超过第 0 轴）：

```json
{"schema_version":1,"ok":false,"op":"read","error":{"code":"SLICE_OUT_OF_BOUNDS","message":"axis 0: end 4 exceeds size 3","details":{"axis":0,"end":4,"size":3}}}
```

| 退出码 | 情况与稳定错误码 |
| --- | --- |
| 0 | 成功。比较出差异也是成功。 |
| 2 | 参数或选择不合法：`INVALID_ARGUMENT`、`INVALID_SLICE`、`SLICE_OUT_OF_BOUNDS`、`OUTPUT_LIMIT`。未知子命令的 `op` 为 `null`。 |
| 3 | 输入或数据错误：`MODEL_NOT_FOUND`、`AMBIGUOUS_MODEL`、`INVALID_FORMAT`、`UNSAFE_PATH`、`MISSING_SHARD`、`DUPLICATE_TENSOR`、`TENSOR_NOT_FOUND`、`UNSUPPORTED_DTYPE`、`SHAPE_MISMATCH`、`NON_FINITE`。 |
| 4 | 文件读写失败：`IO_ERROR`、`OUTPUT_EXISTS`。不得将部分结果当作成功。 |

新增可选字段不改版本；改含义或删除字段要升版本。参数解析失败也要走同一错误封装，不能只输出 CLI 解析库的 usage 文本。

## 3. 读哪些数据、怎样算

- **分页**：多个过滤条件取交集，按名称字节序升序，再分页。`offset` 默认 0，`limit` 默认 50、范围 1–500。`total` 是过滤后、分页前的数量。末页 `next_offset=null`，超出末页返回空数组。
- **切片**：零基、左闭右开，每轴一项，用逗号分开；支持 `:`、`start:end`、省略单边界和单个整数。整数保留长度为 1 的轴。省略 `--slice` 选整个张量；标量 `[]` 仅允许整个读取。拒绝负数、步长、轴数不符、反向和越界，不隐式截断。按行主序展平；例如 `[3,4]` 的 `0:2,1:3` 要读两段，不能从第 1 个偏移连续读四个值。
- **输出预算**：`read` 默认最多返回 256 个值，可用 `--max-values N` 调至 1–4096。超限先报 `OUTPUT_LIMIT`，在 `details` 给出选中数量、上限及 `--sample`/`export` 提示。不能偷偷截断。`--sample N` 在切片内等距取样，`1 ≤ N ≤ min(选中数量, 上限)`，第 `i` 项索引为 `floor((2i+1) × 选中数量 / (2N))`，从 0 开始。用宽整数防溢出，不为抽样扫描全部数据。
- **类型**：首版必须正确解码小端 `BF16`、`F16`、`F32`，不要把 BF16 当 F16。其他类型在可验证其布局时允许列出元数据，数值操作明确拒绝，不猜量化规则。`read` 中非有限值表示为字符串 `"NaN"`、`"+Inf"`、`"-Inf"`，不得生成非法 JSON。
- **统计**：用 f64 分块累计，方差使用 Welford 或等价稳定算法。只对有限值计算最小、最大、均值、总体标准差、均方根和零比例；正负零均算零。无有限值时这些结果和索引为 `null`，计数仍准确。`max_abs_index` 是最大绝对值首次出现的原张量多维坐标。
- **比较**：两侧应用相同切片，要求选中形状相同，不广播、不隐式重排。允许不同浮点类型，解码后用 f64 计算。`equal_count` 按数值精确相等计数，非逐字节比较。差值 `d=x-y`，`rmse=sqrt(mean(d²))`，`cosine=dot(x,y)/(norm(x)×norm(y))`，零范数时为 `null`。最大差值并列取左侧首个原坐标。有非有限值时返回 `NON_FINITE` 及位置，不跳过。空选择的计数为 0，指标和坐标为 `null`。
- **导出**：按扩展名选格式。`.safetensors` 保留原名、原 dtype 和选中元素的原始位模式，重建单张量文件；`.npy` 固定输出小端 C 顺序 `<f4`，将 BF16/F16 明确提升为 F32，禁止对象数组。两者都保持选中形状。拒绝其他扩展名。目标必须是新文件，不提供覆盖开关；同目录临时文件写完后以不覆盖方式发布，失败或取消清理临时文件。

## 4. 模型发现与资源约束

1. 直接指定 `.safetensors` 只看该文件；指定 `*.safetensors.index.json` 按 `weight_map` 解析。目录只看本层：有唯一索引则用它，否则要求恰好一个 `.safetensors`；多个索引或无索引的多个候选返回 `AMBIGUOUS_MODEL`。不递归合并不同子模型。
2. 分片路径以索引目录为根，拒绝绝对路径、父目录跳转和解析后逃出根目录的符号链接。只打开本地普通文件。同一分片只建一次目录。逐项核对索引与实际头部：缺片、重复键、重名张量、映射到错误分片或漏登记都要报错，不允许后者覆盖前者。
3. 将文件和索引视为不可信数据。先验证 8 字节小端头长度、头部上限、JSON、形状乘积、类型宽度、偏移区间、重叠和文件边界；`__metadata__` 不计为张量。所有长度运算检查溢出，先验再分配。SafeTensors 的 `data_offsets` 相对数据区，`file_offset = 8 + header_len + data_offsets[0]`，不要重复加偏移。
4. `info/list` 只读索引和头；`read` 只读命中的区间；`stats/compare/export` 共用分块读取器，额外数值缓冲区总计不超过 32 MiB，不含元数据和有界 JSON 输出。禁止整模型 `read_to_end`、全量转 F32、为每个元素分配对象或一次打开所有分片。优先只读随机访问；如用映射，要说明文件并发改写的安全前提。
5. 不执行模型目录里的脚本，不加载 pickle，不从文件名、`config.json` 或张量名称推断架构。无需解析 tokenizer、下载模型、加载 CUDA/Metal、训练或修改权重。GGUF、量化解码、逐轴统计、直方图、权重编辑与 MCP 均不在本次验收范围。

## 5. 实现顺序与交付边界

用一个 Cargo 包的 `src/lib.rs` 和 `src/main.rs` 即可。核心层接受路径、查询条件和切片，返回类型化结果或错误；CLI 只负责解析参数、序列化和退出码。把 **格式解析 → 张量目录与区间读取 → 数值操作/导出** 分开。未来其他格式可以复用后两层，不要先写插件系统。

| 里程碑 | 独立可验收的成果 | 必须提供的证据 |
| --- | --- | --- |
| M1 定位与读取 | `info/list/read`、夹具生成器、单文件及分片解析、JSON 错误 | 运行 CLI 读取跨行切片、分页和抽样；证明损坏输入拒绝、切片没有全量读取。 |
| M2 分析与比较 | `stats/compare` 及共用分块计算 | 对照已知值、混合精度、零范数、空张量、非有限值和形状错误；验证同一数据换分块结果在容差内。 |
| M3 导出和交接 | 两种导出、命令文档、端到端测试、资源实测 | 用独立读取器回读产物，对照数值和位模式；验证拒绝覆盖和失败清理，报告真实模型验证情况。 |

每阶段先交付可以从终端运行的结果，再进入下一阶段。不要在这三个阶段中添加宿主内置工具或 UI。后续接入 Agent 时复用库或 CLI，不维护第二套解析器。

## 6. 无需下载的强制验收

实现 `examples/make_fixture.rs`，参数是一个空目录。在其中生成 `single.safetensors` 和 `sharded/model.safetensors.index.json` 及其两个分片。两种布局逻辑内容相同，每个分片放一个张量，索引顺序刻意与名字排序不同。直接使用下面的已知常量生成，不依赖被测读取逻辑推导期望值。

| 名字 | dtype | shape | 行主序数据 |
| --- | --- | --- | --- |
| `block.a` | BF16 | `[3,4]` | `0,1,2,3,4,5,6,7,8,9,10,11` |
| `block.b` | F32 | `[3,4]` | `0,1,2,3,4,5,6,7,8,9,10,13` |

把第 1 节的调用写入进程级集成测试，逐条断言退出码、stdout 只有一个 JSON、字段和结果。测试至少覆盖：

- 两种布局都为 2 个张量、24 个元素、72 字节数据；`file_count` 只计权重文件，分别是 1 和 2。`--limit 1` 两页依次为 `block.a`、`block.b`。
- `block.a` 的跨行切片值 `[1,2,5,6]`，`--sample 3` 的索引和值均为 `[2,6,10]`。全量均值 `5.5`、总体方差 `143/12`、RMS `sqrt(506/12)`、零比例 `1/12`。比较 a 与 b：相等 11 项，最大绝对差 `2` 在 `[2,3]`，平均绝对差 `1/6`，RMSE `sqrt(1/3)`，余弦 `528/sqrt(506×554)`。这些浮点指标绝对误差不超过 `1e-9`。
- 用独立构造的 F16、负数、标量、零长度轴、`±0`、`NaN`、`±Inf` 和不支持的 dtype 测边界。另造截断头、溢出形状、重叠 data_offsets、缺片、重名、路径逃逸、越界、过大输出、已存在目标和中途写入失败。验证输入和已有目标的字节不变。
- 用可计数的读取器断言 `info/list` 读取 0 字节张量数据、上述 BF16 跨行切片只请求 8 字节有效载荷（不计 OS 预读）。用大于缓冲区的输入强制跨块处理，记录最大缓冲区用量。导出的 SafeTensors 用独立实现回读并比原始字节；NPY 用独立读取器验证形状、dtype 和数据，不只用自己的导出器和读取器互证。

交付时提交 `Cargo.lock`。在新工具项目中运行下列命令，再运行第 1 节示例，记录测试名称、通过/忽略数及失败原因：

```bash
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

## 7. 可选真实模型验收：Qwen3-TTS

以下是对已有权重独立读取的参考值，不是 `model-tool` 的运行结果。仅在本机已有相同文件时执行，不为测试下载。默认缓存路径可用 `MODEL_DIR` 覆盖。主文件与语音编解码器分开打开，不应递归合并。

```bash
set -euo pipefail
tool=./target/release/model-tool
root=${MODEL_DIR:-"$HOME/.deepseek-code/cache/tts/Qwen3-TTS-12Hz-0.6B-CustomVoice"}
main="$root/model.safetensors"
codec="$root/speech_tokenizer/model.safetensors"
name=talker.code_predictor.lm_head.0.weight
sha256sum "$main" "$codec"
"$tool" info "$root"
"$tool" info "$codec"
"$tool" list "$main" --prefix 'talker.code_predictor.lm_head.'
"$tool" read "$main" --tensor "$name" --slice '0:2,0:4'
"$tool" stats "$main" --tensor "$name"
"$tool" read "$codec" --tensor decoder.decoder.0.conv.weight --sample 4
```

文件指纹也可在 [TTS 权重清单](../crates/tts/src/model.rs#L77-L86) 核对。若 SHA-256 不同，报告版本差异，不套用下面的数值。

| 文件 | SHA-256 | 张量数 | 存储元素数 |
| --- | --- | ---: | ---: |
| `model.safetensors` | `bc3c7e785eb961179c25450d1acff03f839e0002f2f3a5aeb67b5735c0fa2adb` | 402 | 905788672 BF16 |
| `speech_tokenizer/model.safetensors` | `836b7b357f5ea43e889936a3709af68dfe3751881acefe4ecf0dbd30ba571258` | 496 | 170557441 F32 |

主文件该前缀命中 15 项。第 0 个输出头形状 `[2048,1024]`，`file_offset=49232`。切片 `0:2,0:4` 的 `values` 应完全等于：

```json
[-0.0140380859375,0.0059814453125,0.042724609375,-0.0013427734375,0.00927734375,0.0031280517578125,0.016845703125,-0.00018978118896484375]
```

完整输出头共 `2097152` 个值，全部有限，`min=-0.095703125`、`max=0.1005859375`、`mean≈-0.00011658078603546591`、`rms≈0.01888089633704014`，均值和 RMS 绝对误差不超过 `1e-9`。报告 Release 版 `info`、该切片和该完整张量 `stats` 的墙钟时间、峰值 RSS、测试平台与缓存条件；不要把映射文件大小当作常驻内存。

**交接报告**：逐项列出 M1–M3 的实现位置、实际执行命令、结果和证据路径，分别标出未实现、已实现未验证、已验证。没有真实权重时明确写“真实模型未验证”，不影响离线验收；不能用离线夹具冒充真实模型结果。不要提交模型、导出数据或本机缓存。
