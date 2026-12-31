---
name: Discord 语音收包前的解码诊断
description: Songbird 0.6.1 的 DAVE 接收路径可能在 RtpPacket 回调前丢帧，单看收包计数会漏报。
---

## Symptom

机器人已在语音频道，有人发言却没有转写。仅在收到大量 RTP 包时检查解码数，可能始终没有提示。

## Cause

Songbird 0.6.1 的 UDP 接收路径在分发 RtpPacket 前处理 DAVE；未就绪时可能提前丢帧。发言信号和实际可见的语音包是不同证据，前者不能证明已经收包或加密失败。

## Fix

在适配器将活跃 SpeakingStateUpdate 单独报告为 VoiceActivity。会话层从首次信号或收包开始计时，收到真正解码帧则清零，不将丢包补偿计为成功。50 包或 5 秒仍未解码时按证据区分提示并限频，无活动不提示。

## Verification

`crates/im/src/channels/discord/voice/media.rs` 的 `muted_driver_speaking_ssrc_reuse_loss_reconnect_and_diagnostics` 验证事件转换。`crates/im/src/hub/inbound_tests/calls.rs` 的 `early_packet_drop_silence_and_clock_jitter`、`sparse_packets_warn_only_when_no_frames_decode` 和 `time_disk_cancel_reconnect_and_decode_diagnostic` 覆盖仅有信号、稀疏包、解码成功和限频。均为模拟测试，不能替代真机 DAVE 协商验收。
