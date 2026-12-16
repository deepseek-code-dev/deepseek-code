---
name: dcd-buffered-session-header
description: dcd 从 Recents 重开有消息缓存的会话时，正文正确但标题仍为 New Chat 或上个会话，项目也可能不匹配。
---

## Symptom
刚聊过的会话返回首页后从 Recents 重开，标题与侧栏不同。刷新直达同一路由时正常。

## Cause
`MainContent` 的 `messagesBufferRef` 只缓存消息。命中缓存时绕过 `loadConversation`，已有的 `getConversation` 回调只恢复模型和模式，没有恢复标题与项目。

## Fix
在缓存分支的同一个请求中先核对 `viewingIdRef.current`，然后恢复 `data.title` 和 `data.project_id`。无项目时写回 `null`，不替换流式消息。

## Verification
`src/components/ComposerAccessibleNames.test.tsx` 的 `restores the title and project when reopening a buffered conversation` 修复前返回第二个会话的标题，修复后标题与项目均属于第一个会话。macOS 调试版用本地流式模型发送追问，点 New chat 再从 Recents 重开，工作区标题与选中行一致，追问仍在。
