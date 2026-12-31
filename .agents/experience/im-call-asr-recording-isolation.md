---
name: IM 通话中识别流失败不能打断录音
description: 隔离识别队列或推理故障，避免停止整个通话或重置 WAV 轨的滤波状态。
---

## Symptom

本地识别跟不上收音时，单轨报错导致所有人的录音提前结束。即使捕获错误，若按完整音轨结束处理，重开识别时录音仍可能有突变。

## Cause

会话把识别结果和录音写入错误通过同一返回路径传播。音轨的正常结束还会清除低通滤波器历史和采样时钟，但识别流故障并不意味着音频中断。

## Fix

先写 WAV，失败的识别流单独取消，保留转换器状态。按识别代次记录未定稿区间，延迟返回的收尾失败不能清掉下一代临时稿。缺口自身写盘失败仍按存储故障处理。

## Verification

`crates/im/src/hub/inbound_tests/calls.rs` 的 `recognition_failures_mark_timed_gaps_and_reopen_without_losing_audio` 注入开流、推送、轮询和收尾错误，核对缺口、提示和完整采样数。`failed_recognizer_does_not_reset_wav_filter_or_other_speaker` 为两人送入相同 PCM，只令一轨失败，比较两个 WAV 逐字节一致。
