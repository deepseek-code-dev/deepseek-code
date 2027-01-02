# 本地中英文转写

本地引擎：TinyASR（约 75 MB，最快，默认）、Whisper Small（约 190 MB）、Qwen3-ASR 0.6B Q8_0（连同通话所需的 TinyASR 共约 925 MB，运行时约 1.5 GB 内存，最准确）。Whisper 与 Qwen3-ASR 都经 [transcribe-cpp](https://crates.io/crates/transcribe-cpp) 在 CPU 上运行。`deepseek-code-asr` 可在终端单独转写 WAV，`--live` 模拟通话逐句输出。

Qwen3-ASR 1.7B Q5_K_M（`qwen3-asr-1.7b`，共约 1.6 GB，运行时约 2 GB 内存）对口音和短句更准，逐句定稿耗时与 0.6B 接近。装有它时，通话转写优先用它；电话仍优先用 0.6B，以免与语音合成争用内存。

通话中按人记住说过的语言（`CallLanguage`，每次通话清空，不含文字）：只说过英文的人，短于 3 秒的话按英文识别，只说过中文的人同理；两种都说过的人仍自动判断。模型判为其他语言时，在中英文中重选。同一人停顿后会换新的识别流，语言记录由 `calls::Speaker` 带过去。

Ryzen 7 8745H 实测（`--live`，每句停顿后到定稿的耗时；中英文各 10 条 FLEURS，另 20 条中国人说的英文）：英文 11/195 = 5.6%，中文 6/344 = 1.7%，带口音英文 19/111 = 17.1%；定稿中位 0.58 秒，最长 1.44 秒。短句语言不明时，只有本句起音和同一说话人的前文都判为英文才提示英文。以下各节的旧数据只涉及 TinyASR 和 Whisper Small。

`dcl voice-config local --model tinyasr --language auto` 或 Desktop「设置 → 服务与团队 → 本地 → TinyASR → 下载并保存」。再用 `dcl voice --file recording.wav`。`--model whisper` 选择 Whisper Small。省略模型时沿用已保存的本地模型；新本地配置选择 TinyASR。两者使用原有 `voice` 机器偏好，`endpoint` 仍为 `local`，`model` 分别为 `tinyasr` 和 `ggml-small-q5_1.bin`。远程 URL 的 `model` 仍是服务端模型名，默认 `whisper-1`，不会因重名而切换成本地识别。

## 安装与边界

- 仅显式配置时按需下载。路径为数据目录下 `resources/voice/`。每个文件先写同目录临时文件；TinyASR 先检查 gzip 长度和 SHA-256，再限长展开；两引擎都检查最终文件长度和 SHA-256，刷盘后才改名。中断后可复用已完成的文件。所有文件成功才切换偏好。也可在离线计算机预置相同的已展开文件。识别时重新验证实际读取的字节，缺失或损坏报错，不自动下载、不切换到远程。
- [固定版本和双层校验清单](../crates/asr/src/weights.rs)：[TinyASR 模型](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models) `zh.tzf`、`en-es-it-pt.tzf`、`silero_vad.onnx`、`tinylid.bin`，压缩合计 75,265,155 字节，展开 93,423,173 字节。不用可选的 TinyPar。[Whisper Small Q5_1](https://huggingface.co/ggerganov/whisper.cpp/blob/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin) 190,085,487 字节。
- **许可证与来源。** 仅链接 [crates/tinyasr](../crates/tinyasr/README.md) 本地 Rust 推理库，源码取自官方 [c2e03f26442ab2e4b9e14c3919a85eede2f86d84](https://github.com/dkaraush/tinyasr/blob/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/README.md#license)，保留原 [Apache-2.0 LICENSE](../crates/tinyasr/LICENSE)。该提交无 NOTICE，带入的 Rust 文件未发现另行声明的许可证。构建不使用同版本号的 crates.io 包，也不克隆上游模型仓库。另行下载的 TinyASR 权重为 Apache-2.0，[Silero VAD](https://github.com/snakers4/silero-vad) 为 MIT。上游提及的 [YODAS v3](https://huggingface.co/datasets/espnet/yodas3)（CC BY 3.0）是训练数据，未随本仓库分发。
- `auto` 用 Silero VAD 处理 32 ms 帧，连续约 608 ms 非语音才切开，保留最多 192 ms 起音前音频。TinyLID 的 `detect` 每段只在 `zh-Hans`、`en` 中选一个，传给单语言解码器。固定 `zh`/`en` 不判语。句内换语言、短词、人名、停顿过短都可能出错。文件解码每次送入最多 1 秒音频，逐块读取可用结果，末块调用 `finish()` 后取余文。媒体转写的时间相对原 WAV 而非各段开头。
- CLI Ctrl+C 或 Desktop 取消会丢弃识别 future，通知后台线程。PCM 转换、校验、VAD、加载和分段解码之间检查取消；上游同步模型调用本身不能强停，要等当前调用返回。Whisper 保留 abort 回调。

## 实时接口

`deepseek_code_asr::TinyAsr::load(dir)` 只读本地文件。多说话人共享一个 `Arc<TinyAsr>`，在每个说话人的工作线程里创建 `models.session(Some("auto"))?`。上游 `Session` 含非 `Send` 的时钟回调类型，不能在线程间移动；不要在异步执行器上直接做同步推理。示例见 [simultaneous_speakers_share_models_not_state](../crates/asr/tests/local.rs)。

- `session.push(&[f32])?`：任意长度的 16 kHz 单声道、有限且在 `[-1, 1]` 范围的 PCM。不合法的块不消费。自动模式先缓存约 2 秒（短句到停顿或结束为止）判语，再回放给解码器，下一段重新判语。固定语言不等判语。
- 按返回顺序处理 `StreamEvent`。`Commit` 是不可修改的新增文本，`Partial` **替换**临时后缀，空字符串清空后缀。`Eou` 在停顿或显式结束时提交完余文后产生，`at` 是本会话的秒数，`probability` 是上游最近一次可用的结束概率而非分段条件。各段之间由调用方按展示需要添加空格或换行。
- `session.finish()?` 取最后一批事件并消耗会话。取消直接 drop，不强制提交；不影响其他会话。未接入 Discord，也不负责从混音中分离说话人。

## 本次实测和复现口径

Linux x86_64，Ryzen 7 8745H，Rust 1.99.1，Cargo **test** 配置（TinyASR Rust 内核 opt-level 2；Whisper 使用原生库既有构建设置），每引擎最多 4 个推理线程。没有编译 release。每个引擎一个独立测试进程，每条 WAV 都走 `Engine::recognize(..., Some("auto"))`，含 PCM 处理、权重重新校验、加载、判语和推理，不含磁盘读取 WAV、下载和编译。耗时为每次调用的整毫秒之和，RSS 是 `/usr/bin/time -f %M` 的整个进程峰值，不是常驻模型净大小。不能据此估算发布版或实时并发性能。

样本：[Google FLEURS test](https://huggingface.co/datasets/google/fleurs/tree/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data)，从 `cmn_hans_cn`、`en_us` 的 `test.tsv` 顺序取第 6 列不超过 192000、第 1 列不重复的前 10 条，中文另排除第 3 列含 ASCII 字母的句子。取对应 `audio/test.tar.gz` 中的 WAV，用 ffmpeg 转成 16 kHz 单声道 PCM s16le。总计中文 97.70 秒、英文 81.76 秒。小样本只用于本次选择，不能代表所有口音或通话质量。

- 以第 4 列为参考，两侧做 NFKC 和 casefold。中文用 ICU 72.1 `uconv -x Traditional-Simplified` 统一繁简后仅保留字母和数字，按字符算 CER；英文弯引号换直引号，按 `[a-z0-9]+(?:'[a-z0-9]+)*` 分词算 WER。未把数字改写为文字。分别累计逐条 Levenshtein 距离除以总参考单位数。
- TinyASR（本地 Apache-2.0 源码 `c2e03f2`）：中文 **14/344 = 4.07%**，17.494 秒；英文 **18/195 = 9.23%**，13.475 秒；合计 30.969 秒，峰值 167,056 KiB（163.14 MiB）。
- Whisper Small：中文 **23/344 = 6.69%**，144.643 秒；英文 **9/195 = 4.62%**，113.957 秒；合计 258.600 秒，峰值 534,036 KiB（521.52 MiB）。若不统一繁简，中文分别为 14/344、53/344，不能把字形差异全算作听错。
- 与替换依赖前相比，四项错误率均不变。TinyASR 有 19/20 条原文完全一致，只有 `en08` 的 `introduct` 变为 `interredwork`，两者都错。Whisper 的 20 条原文完全一致。两轮的耗时、峰值内存分别为 TinyASR 35.108 → 30.969 秒、187.84 → 163.14 MiB，Whisper 228.329 → 258.600 秒、520.10 → 521.52 MiB。每轮仅测一次，机器负载可能不同，不能将耗时变化归因于换库。
- 换用本地源码前的英文权重选型：上述 10 条英文在固定 `en`、已加载、beam 4、整段 `Transcription` 下，`en-es-it-pt` 和 `en-ru-uk` 均为 16/195，分别用时 0.950、1.157 秒，下载 32,201,841、33,400,935 字节。选前者。这是初次选型记录，不是本次 `auto` 复测的得分。
- 因中文 CER、耗时、内存、下载量，**新本地配置默认 TinyASR**。主要识别英文且重视准确度时推荐保留或选择 Whisper。

**混说另测，不计入上述错误率。** 首条中文 `13272278541372870938.wav` 后加 1 秒静音，再接首条英文 `9055240296608129734.wav`。整段 `auto` 得到中文 1.024–10.704 s、英文 13.408–19.088 s，实时流也先中文后英文。复测时拼接录音的实时英文把 `with 100% certainty` 写成了 `was 100% certainty`，整段识别仍为 `with`。额外一条真实中文 `5911371549960676194.wav` 中两处 `TogiNet Radio` 分别写为 `Talknet Radio`、`Talkinet Radio`，`Radio` 正确，专名均错。

测试夹具只放临时目录。`ASR_FIXTURES` 指向该目录的绝对路径，`weights/` 放四个已解压文件，`whisper/` 放 Whisper 文件，`samples/` 依顺序放 `zh00.wav`…`zh09.wav`、`en00.wav`…`en09.wav`、`mixed.wav`（拼接）、`inline.wav`（句内混说）。运行：

```sh
cargo test --locked -p deepseek-code-asr -p tinyasr --lib --tests -- --test-threads=1
cargo test --locked -p deepseek-code-asr --test local -- --ignored --test-threads=1 --nocapture
```

测 RSS 时分别用 `/usr/bin/time -f %M` 直接运行 Cargo 输出的测试可执行文件，参数 `--ignored --nocapture --exact tinyasr_auto_corpus` 或 `--ignored --nocapture --exact whisper_auto_corpus`，不计 Cargo。本机执行 Cargo 前需先应用共享构建环境。上述测试不下载、不录音、不发送音频。

## 验证范围

- 来源检查：`cargo metadata --locked --offline --no-deps --format-version 1` 中 `tinyasr` 只有工作区路径，`source` 为 `null`，无外部依赖；锁文件中无对应的 registry 来源和校验码。对照固定提交的 Git 对象，16 个 Rust 文件中 13 个与上游逐字节一致，另 3 个只裁剪非推理内容并标注改动。Linux x86_64 下本地 `tinyasr` 库的 28 项测试通过。
- 引擎和安装：`deepseek-code-asr` 的 8 个单元测试和 1 个不需模型的集成测试通过。覆盖 PCM 转换、静音、非法模型和语言、停顿、词间空格、两层长度与哈希、截断、取消和模拟写满。另单独运行了 4 个 `#[ignore]` 测试：上面两个语料测试、`mixed_turns_are_timed_and_inline_words_are_reported` 和 `simultaneous_speakers_share_models_not_state`。并发测试用 317 个样本一块，同时转写中文、英文和拼接录音；另一个会话收到 NaN 后丢弃，静音会话不发事件。
- 换库前的[命令行场景](cli-manual-checks.md#本地中英文语音)：独立 `--data-dir` 下显式安装，逐个比对 4 个文件。另一次在 `zh.tzf.gz` 写入 16 KiB 时发 SIGINT，只保留先前验证过的 VAD 和 TinyLID。把 HTTPS 代理指向拒绝连接的本地端口后，切换模型下载失败仍能用原配置；同长度损坏文件被 SHA-256 拒绝。预置 Whisper 后只改语言仍用 Whisper。长 WAV 转写中发送 SIGINT，非交互退出码 1，约 0.28 秒退出，无转写输出，下一次转写成功。这个时间是一次进程退出观测，不是每个推理步骤的最坏延迟。
- 换库后 Desktop 再次通过 `cargo check --locked -p deepseek-code-desktop --all-targets`。换库前另通过了 CLI 的 `voice` 测试筛选（跳过 `native_microphone_capture_releases_the_device`，通过 3 项）、`npx tsc --noEmit` 和[两组组件测试](desktop-regression-tests.md#本地语音识别)（16 项，模拟 Tauri 和音频设备，并非全部是 ASR 测试）。未做图形桌面、真实麦克风或远程服务验收。
- `deepseek-code-runtime` 库测试留给内存足够的机器：`cargo test --locked -p deepseek-code-runtime --lib -- services::voice::tests transcript_uses_absolute_times_and_caches_only_for_this_range_and_service`。覆盖本地凭据隔离、旧偏好、媒体时间和缓存范围。未在本机编译这些测试。
