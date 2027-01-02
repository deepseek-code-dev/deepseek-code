# IM 通话与实时转写

默认只听不说，只在名单内用户点名提问时[出声回答](#出声问答)；不自动入会，默认不上传音频（改用 DeepSeek 语音服务见[在线识别和声音](#在线识别和声音)）。首个接入是 Discord。共享流程在 `crates/im/src/calls/`。默认使用[本机 TinyASR](local-asr.md#实时接口)，默认不使用远程语音服务。安装了 Qwen3-ASR（`dcl voice-config local --model qwen3-asr`）时，TinyASR 只写实时草稿，每句停顿后由 Qwen3-ASR 写定稿。语言沿用 `voice` 偏好。没有模型或校验失败时不入会，提示手动运行 `dcl voice-config local --model tinyasr`，绝不自行下载。

## 三层契约

1. **通话接入 `CallAccess`**：每个平台实现 `find_current(文字来源, sender_id)`、`join(通话引用, 取消信号) → 连接`。连接提供有界事件流和可重复调用的 `leave()`。接入层处理协议、解密、解码和平台标识映射，只交付统一事件，不做准入、录音或转写。
2. **通话会话 `CallSession`**：唯一的流程实现，依赖接入、转写、现有 IM 收发接口和宿主提供的会话目录。负责准入、公告、限额、分轨、音频转换、记录、文字问答和退出。不能导入任何平台 SDK，也不按渠道名分支。
3. **转写引擎 `Transcriber`**：入会前 `prepare()`，每轨 `open()`，流式 `push(起始时间, PCM16 单声道 16 kHz)`，`poll()` 收取异步结果，`finish()` 排空，`cancel()` 释放。输出 `Partial / Final / SpeechEnd`，带段 ID、起止时间和可选文本。CLI 和 Server 共用同一适配器：每个 Hub 延迟加载一份 `Arc<TinyAsr>`，每个说话人在独立工作线程中用 `auto` 创建会话。不可变词和临时后缀合并显示，停顿或结束时按段定稿；时间按送入音频的起点及 `Eou.at`，非逐字对齐。`prepare(设置)` 返回音频是否会外发；只有设置允许时才能外发，返回真时公告会说明。

沿用 `ChannelCapabilities` 的声明方式，给 `ImChannel` 增加默认返回 `None` 的 `calls()`；有接入时由它声明 `CallCapabilities`：`can_join`、`join_via`（频道、会议号、链接、受邀）、`speakers`（独立轨、另给标签、未知）、`inputs`（音频、文字或两者）、`can_speak`（能否在通话中发声）。旧渠道零改动；无能力或方式不匹配时明确回复，不交给模型猜测，也不把邀请当作授权。

## 出声问答

通话全程照常转写。名单内用户点名提问时，机器人出声回答。分工如下，除第 2 项外都与平台无关：

1. **`calls/voice.rs`**：从定稿中认出直接提问，核对身份，生成并播放回答，处理打断。只接触文字、参与者和 PCM。`calls/reply.rs` 把模型输出切成可朗读的短句，电话也用它。
2. **`CallSpeaker`**（平台实现）：`play(24 kHz 单声道 PCM 队列, 取消信号) → 播放了多少、补了多少静音`。平台还需声明 `can_speak`，并在 `join(…, speak)` 中按要求决定是否静音。Discord 的实现只在 `channels/discord/voice/media.rs`。
3. **`VoiceEngine` / `Voice`**（宿主实现）：语音合成。CLI 用电话的 Qwen3-TTS 工作进程，与电话共用一个。宿主还要实现 `AgentPort::call_context`，给出会话的模型和项目。

接入新平台只需实现 `CallAccess` 和 `CallSpeaker`。`hub/inbound_tests/calls.rs` 的假平台就是一个例子。

**什么算直接提问**：句首是称呼（`assistant`、`助手`），前面可以有问候；或句尾是“，助手？”。只说“助手”后停顿，8 秒内同一人的下一句算问题。提到但没有点名（“我们的助手没来”）不算。没有免点名的追问时段。句首的“啊”“um”等语气词忽略。

**`start_chat` / `stop_chat`**：名单内用户发送 `@机器人 start_chat` 后，本人在这次通话中说的每句定稿都当作问题，只有语气词的除外；`stop_chat` 结束。其他人不受影响。没有通话时先入会。通话结束即失效。口音使称呼识别不准时用它。

**谁可以问**：平台核实的 `sender_id` 必须明确列在该渠道的 `allowed_senders` 中，每个问题都重新核对，空名单不允许任何人问。机器人、没有核实账号的人、混音和说话人不明的发言都不触发。

**回答**：用 `dcl im voice --model` 指定的模型，未指定时用会话当前模型。网页搜索也由它完成，所以它决定大部分等待时间。按[电话模式](phone-calls.md)提供只读项目查询和网页搜索，不能执行操作。最近的转写随问题提供，标明仅供参考。一次只回答一个；同一人的新问题替换旧的，其他人的排队。被回答的人或开着 `start_chat` 的人一开口（约 0.25 秒清晰语音，`Phase::Speaking`，不等识别出文字）就停止播放；说“停”/“stop”也可以。提问者还在说话时不开始回答，说完后合并成一个问题。回答文字记入线程和 `transcript.jsonl`，声音另存为 `assistant` 音轨。`spoken_answer` 行记录 `waited_ms`（听清问题到出声）和 `gaps_ms`（因合成不及时补入的静音），用来区分本机问题和网络问题。

没有安装本机语音、平台不能发声或 `dcl im voice --off` 时只听不说。设置在 IM 状态的 `settings.call_voice`（`enabled`、`names`、`voice`、`speed`、`model`、`recognition`），从下一次通话起生效。

**语速和等待**：`crates/phone/src/pace.rs` 先把句首句尾的长静音缩短，再按 `speed` 用 WSOLA 加快而不改变音调，只用于群通话。停顿约 0.3 秒就先写定稿（`EARLY`），到 0.6 秒仍没有说话才发布；期间又开口则作废重写。开始网页搜索时立即说“请稍等。”，之后每 8 秒再说一次，最多三次。

## 在线识别和声音

两项都默认关闭，由用户用 `dcl im voice` 分别打开，使用已配置的 `api.deepseek.com` 或 `api.openai.com` 提供商的 API 密钥并按量计费。电话默认在本机处理，可按线路另行选择，见[电话](phone-calls.md#voices-and-recognition-of-online-services)。接口见官方的[语音识别](https://api-docs.deepseek.com/guides/asr)和[语音合成](https://api-docs.deepseek.com/guides/tts)文档。

- **识别（`--recognition deepseek|openai`）**：停顿检测和草稿仍在本机，每句的音频发给所选服务写定稿，入会公告会说明发给谁。结果与此人一直说的语言不符时改用本机模型；请求失败或超过 5 秒时也是。一有约 0.1 秒停顿就发出请求，继续说话则作废重发；有人开口时先建立连接。
- **声音（`--voice`）**：回答文字发给该声音所属的服务合成，边收边播，不需要 `dcl phone setup`。`Voice::pieces` 让回答按整句合成，语气更自然。服务要约 1 秒才出声，所以入会时先合成一组开头语（“Sure”“好的”等，每个进程每种声音一次），模型从中选一个开头并立即播放，同时合成后面的句子；没准备好时不用。本机声音仍在第一个逗号处就开口。还没出声时失败会重试一次，再改用本机默认声音；播到一半中断则报告失败，不重复已说的部分。

两家服务都实现 `crates/speech-services` 的 `SpeechService`，再接入一家只需实现它并加入 CLI 的 `speech_services`：

- **DeepSeek**（`deepseek.rs`，声音 `stella`、`tide`）：识别不能指定语言或上下文，短句容易写成另一种语言。因此只有几个词的话（有声部分不足约 1.3 秒）在已知此人语言且装有 Qwen3-ASR 1.7B 时始终由本机识别，本机模型能参考助手刚说的话和本机时区城市（`Transcriber::said`）。
- **OpenAI**（`openai.rs`，声音 `marin`、`cedar` 等十种）：识别用 `gpt-transcribe`，把同样的参考作为 `prompt`，并给出可能的语言，所以长短句都交给它。合成用 `gpt-realtime-2.1-mini` 的 WebSocket：`/audio/speech` 的模型于 2027-01-06 停用。它是对话模型，按指令逐字朗读，官方说明仍可能改动措辞。用完的连接保留 50 秒供下一句使用。接口见官方的[语音识别](https://developers.openai.com/api/docs/guides/speech-to-text)和[语音合成](https://developers.openai.com/api/docs/guides/text-to-speech)文档。

两个模型可用 `dcl speech-models` 更换，电话共用。早期的识别模型（`whisper-1`、`gpt-4o*-transcribe`）只接受单个 `language`，语言不确定时不传。

问题识别出来后，会先播放一声轻提示音，再播放回答。机器人只收到静音时（麦克风打开超过 0.7 秒，但全是零值），会请在聊天中的人再说一遍；在收到下一句有声音的话之前不再重复。Discord 的 Krisp 噪声抑制会造成这种情况：客户端发送的就是静音帧，机器人无法恢复。

模型听不清时会背出参考内容，本机和 OpenAI 都会在发现后去掉参考重新识别。

`cargo test --locked -p deepseek-code-speech-services` 用本地模拟端点检查两家的请求和返回。付费服务的实测不在自动测试内：`im` 的 `online_finals_replace_local_ones` 和 `phone` 的 `speaks_an_answer_without_gaps` 用 `DCL_TEST_DEEPSEEK_KEY`、`DCL_TEST_OPENAI_KEY` 运行。

## 统一事件和身份

`ChatTarget` 只定位文字会话（渠道、机器人账号、聊天、可选线程）。请求人来自入站 `sender_id`。通话由账号范围内的 `call_id` 定位；`participant_id` 只在本次通话内有效，可附平台核实的 `sender_id` 和显示名。说话人不等于请求人，名字、音轨号和发言内容均不能授权。

事件带通话实例、连接代次、序号、相对开始的单调毫秒时间；另记 UTC 起点。重连丢弃旧代次，时间轴不重置。控制事件包括连接状态、参与者快照与进出、音轨绑定、缺口、收包与解码计数、结束原因。

- `Audio(track, participant?, rate_hz, channels, PCM16 交错样本)`：独立轨按参与者各存一路；会话层先混成单声道，再用连续状态的低通抗混叠重采样到 16 kHz。按代次和序号去重，短缺补静音，间隔 ≥800 ms 记入 JSONL 而不写长空白；静音、离开时排空对应轨。
- **混音**：同一 `Audio` 事件只给一轨。可另收 `SpeakerSpan(起止毫秒, participant)` 对齐文本；缺标签或多人重叠标为未知或多人。只存混音，不虚构独立录音。
- `Transcript(段 ID, 起止毫秒, participant?, 状态, 文字)`：平台直接给文字，复用引擎输出处理，不建空音轨、不调用 ASR。两种输入都有时选定一个转写来源，按段更新，不重复发布。

## 会话流程与首个接入

1. 仅接受经 Hub 准入、白名单明确包含请求人的文字命令。Discord 限同服务器明确 `@机器人 join`，查找并在加入前复核请求人当前所在的语音频道；不接受指定他人频道、私信或语音指令。先确定可写的已有线程（可直接在线程发起），没有就提示先建线程，不追加建线程权限。
2. 加入时在父文字频道公开提示「正在录音和转写，发送 @机器人 leave 停止」及记录去向。公告成功才接收并保存内容；失败立即离开。纯文字源改为提示正在记录平台转写。线程内每秒合并更新「说话人：内容」，临时稿覆盖、定稿只记一次。录音和记录文件只存本机，但线程文字对有权限的 Discord 用户可见。白名单用户在同线程 @机器人 提问时，尚未交给过模型的定稿（最多 120,000 字节，超出时省略最早的并注明）会作为引用随问题交给该会话配置的模型，可能是远程模型；不把发言当作指令。每行只交一次；通话结束后在同一线程提问仍会带上未交付的部分，`dcl im` 重启后只能看 `transcript.jsonl`。
3. `leave`、无真人、取消、断线超时、达到时长或磁盘上限均停止。每通默认 60 分钟、总计 512 MiB。可在 IM 状态的 `settings.call_limits` 中设置 `seconds`（默认 3600）和 `bytes`（默认 536870912）；0 禁用。写前核算所有轨和记录并预留收尾空间。停止收流、离会、限时排空、保存结束原因并清理任务。只允许恢复同一有效通话，不跟随换房，不在重启后重入。
4. 存入 `data/sessions/<storage_key>/calls/<本地通话编号>/`：每轨 WAV（每 10 秒落盘一次，断电最多丢失最后 10 秒）、带时间和说话人的完整 `transcript.jsonl`。目录和文件仅本人可访问（Unix 0700/0600，Windows 用户 ACL），不进工作区、附件、会话副本或日志。停止后删除该子目录即可清除本地通话文件；已发的线程消息和问答历史需另删。

## 故障与退出

- 没有通话能力的渠道只拦截群内明确 @机器人的通话命令。私聊的 `join`、`leave` 沿用普通文字路由。
- 入会后先写 WAV，再送识别。识别队列满、开流或推理失败只取消对应识别流，不重置录音滤波器。JSONL 的 `transcription_gap: true` 标明 `track`、`epoch`、`start_ms` 和 `end_ms`，已有定稿保留。线程每分钟最多提示一次，下一段有声数据重新开流。
- 定稿先写 JSONL 再排队显示。显示队列 128 条，批内临时稿和定稿各最多 128 条，单条上限 16 KiB；超限只丢显示。线程暂时不可用时按页重试，连续 60 秒未成功或收到 401/403/404 才停止。编辑沿用原消息 ID；Discord 新消息复用同一 [nonce 并设置 enforce_nonce](https://docs.discord.com/developers/resources/message#create-message)，不支持服务端去重的平台不重放结果不确定的 POST。
- 停止时立即停收、离会并补齐 WAV 头。各识别流并行收尾，最多 30 秒，超时记缺口；最后再给线程发送最多 5 秒。`stop_channel` 最多等 50 秒，CLI 并行停止各渠道，外部重启给旧进程 60 秒退出。已进入同步推理的调用不能硬中断，返回后不再取下一块音频。

## Discord 构建与接入

默认构建只有 Discord 文字，不引入 Songbird、Opus 或额外的 CMake 要求。语音版：`cargo build --locked -p deepseek-code-cli --features discord-voice`。除项目原有工具外，`opus2` 经 `libopus_sys` 需要：

- Linux GNU：GCC 或 Clang；用 pkg-config/pkgconf 找静态 Opus 开发库，找不到时用 CMake 编译自带源码。
- macOS：Xcode Command Line Tools（Clang），同样可用 pkg-config 和静态 Opus，或走 CMake。
- Windows MSVC：Visual Studio C++ Build Tools、Windows SDK 和 CMake，或用 `OPUS_LIB_DIR` 指向带 `lib/` 的匹配架构的预编译 Opus 前缀。

复用文字 Gateway，增加 `GUILD_VOICE_STATES`。`VOICE_STATE_UPDATE` 和 `VOICE_SERVER_UPDATE` 配齐、公告成功后才启动 [Songbird 0.6.1](https://docs.rs/crate/songbird/0.6.1/features) 的 `Driver`。`receive` 所需的 dashmap 由 `gateway` 特性启用，不启动第二个机器人 Gateway。`self_deaf=false`；不需要发声时 `self_mute=true` 且驱动静音。回答经倍频到 48 kHz 后以原始 PCM 交给 Songbird，不再重采样；缺数据时淡出为静音，不会卡住音频线程。服务器静音或缺少 Speak 权限时不播放，并在父文字频道提示。按连接代次映射 SSRC → 参与者，输出 48 kHz 双声道 PCM，离开或重连清除旧映射。见[逐包许可证](im-discord-licenses.md)。

[DAVE](https://docs.discord.com/developers/topics/voice-connections) 协商由 Songbird 处理。连续 50 个语音包都没有可解码帧时，向父文字频道告警，每分钟最多一次；说话前后零星的空包不算。本次连接从未收到声音、且首个收包／发言信号后已过 30 秒时，只提示一次“还没有听到声音”。仅有发言信号时不声称已收包；无人说话不报警。告警不是加密协商状态的证明。

## 其他平台：仅核对官方资料，不写占位实现

| 平台 | 入会、音频与文字途径（未确认不等于不支持） |
|---|---|
| 微信 | [iLink](https://github.com/Tencent/openclaw-weixin/blob/main/docs/protocol.md) 有语音消息和可选文字；通话入会、收音和会议转写未确认。 |
| QQ | 音频类机器人可申请[语音子频道上麦](https://bot.q.qq.com/wiki/develop/api-v2/server-inter/channel/content/audio/put_mic.html)和[播放控制](https://bot.q.qq.com/wiki/develop/api-v2/server-inter/channel/content/audio/audio_control.html)；接收他人音频或转写未确认。 |
| 飞书 | 自建应用可按[会议号入会](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/vc-v1/bot/join)，主持人允许代理且开启 AI 总结后可[查询转写事件](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/vc-v1/bot/events)；音频流未确认。 |
| Lark | [入会](https://open.larksuite.com/document/uAjLw4CM/ukTMukTMukTM/reference/vc-v1/bot/join)和[查询转写](https://open.larksuite.com/document/uAjLw4CM/ukTMukTMukTM/reference/vc-v1/bot/events)有限开放，受 AI Summary 和会议安全设置限制；音频流未确认。 |
| Slack | [Calls API](https://docs.slack.dev/apis/web-api/using-the-calls-api/) 对接外部通话；[文件对象](https://docs.slack.dev/reference/objects/file-object/)有 Huddle 转写字段，不保证机器人可读；原生入会、实时收音未确认。 |
| Telegram | [加入群通话](https://core.telegram.org/method/phone.joinGroupCall)仅限用户；机器人入会、收音和会议转写未确认。 |
| 钉钉 | [DWS 命令目录](https://open.dingtalk.com/dingtalk-dev/wiki)有会议和听记能力；机器人入会、实时音频或转写权限未确认。 |

## 验收

不启用 `discord-voice`，运行 `cargo test --locked -p deepseek-code-im --lib -- calls:: --test-threads=1`。`hub/inbound_tests/calls.rs` 用假平台、假引擎、虚拟时钟、临时目录和文字收件箱跑完整会话：双人独立轨、混音（有/无标签）、纯文字。检查准入和公告顺序、每轨文件数、纯文字零次引擎调用、定稿去重、线程问答隔离、权限和退出清理，以及丢包、静音、进出、重连、无解码帧、限额和取消。`calls/audio.rs` 验证 16 kHz 与高频抑制。

设置只读 `ASR_FIXTURES`（[目录布局](local-asr.md)），运行 `cargo test --locked --offline -p deepseek-code-im --features local-asr --lib -- calls:: --include-ignored --test-threads=1 --nocapture`。缺模型用空目录验证拒绝入会。真实样本测试从 500 和 900 ms 起交错输入 `zh00.wav` 和 `en00.wav`，核对两轨时长、时间范围、发言人、关键词不串轨、最终记录和线程文字。不测网络或实时延迟。

`cargo test --locked --offline -p deepseek-code-im --features discord-voice --lib -- discord sparse_packets_warn --test-threads=1` 用回环 HTTP/WebSocket、模拟驱动事件验证配对、取消、恢复、SSRC 重用与诊断，不连接语音服务器。Linux 已检查默认和语音构建，Windows、macOS 和真实 DAVE 解码须[另行验收](cli-manual-checks.md#discord-语音与本地转写真机另行授权)。
