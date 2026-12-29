---
name: cua-x11-warm-capture
description: Linux X11 连续截图每帧都等 120 ms，或复用重定向后窗口重映射时截到黑块。
---

## Symptom

无合成器的 X11 上，静态小窗口连续截图仍每次等重绘，稳定截图还会再等一帧。直接移除等待可能让被挡住的区域缺失。

## Cause

每帧新建连接并重定向，断开后 XComposite 释放重定向。新 backing store 要等应用响应 Expose，隐藏再显示时，即使窗口 ID 和尺寸不变也可能更换 backing store。

## Fix

一个后端短暂保留一个独立重定向连接。监听客户窗口和祖先的结构事件，复核身份、映射和几何信息，每帧重新命名并释放 pixmap。首次和失效后仍等待重绘。只在确需画面时截图，合并观测时复核窗口后复用最后一张稳定帧。

## Verification

在非 root 的私有 D-Bus、X11 和无合成器 xfwm4 中，用 `crates/runtime/tests/fixtures/cua_linux_x11.py` 运行 `cua_linux_x11` 测试二进制。GTK 同窗四次观测为 147、9、8、8 ms（单机一次样本，不是性能阈值）。同尺寸隐藏重显、改宽度后均得到正确大小，红色浮窗遮挡下连续两张截图采样既非红色也非未绘制的黑色；被遮挡的指针操作仍被拒绝。
