---
name: Settings 内嵌 Customize 时保留主导航
description: 点击 Customize 后像离开 Settings，但路由并没有切换。
---

## Symptom
从 Settings 点击 Customize 后，无法直接切回其他设置。

## Cause
SettingsPage 在 Customize 激活时卸载了设置导航，CustomizePage 又使用独立页面的侧栏。仅检查子页面内容无法发现主导航已经消失。

## Fix
保持设置导航挂载，内嵌时让六个入口横排在详情上方。仅独立入口的概览返回按钮使用路由历史。

## Verification
修复前点击后原设置按钮的 `aria-current` 为 null。修复后 `npm run test:run -- src/components/SettingsPage.test.tsx src/components/CustomizePage.test.tsx` 通过 29 项，覆盖设置主导航、切换分区、直接切回 General 和独立入口返回。未验证原生窗口布局。
