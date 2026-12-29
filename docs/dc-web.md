# dc-web

独立静态网页，不需要 Tauri、Bridge、`dc-server` 或 Node 服务。Rust `deepseek-code-core` 在 Web Worker 里通过 WebAssembly 驱动最多 8 轮请求，最后一轮只收答案。不是把完整 CLI 编译进浏览器，也不包含模型权重。

```sh
npm ci
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.122 --locked
npm run build:web
python3 -m http.server 8080 --bind 127.0.0.1 --directory dist/dc-web
```

也可设置 `WASM_BINDGEN` 指向该版本的可执行文件。仅发布 `dist/dc-web/`，保留相对路径，使用独立可信 HTTPS 域名或 localhost，`.wasm` 的 Content-Type 为 `application/wasm`。桌面构建会重建 `dist`，需要同时构建时最后运行 `build:web`。

在「连接设置」填写完整的 OpenAI Chat Completions URL、模型名和可选密钥。服务需允许此来源跨域 POST、Content-Type 和 Authorization；调用文件工具还需支持 function calling。密钥仅在当前页内存中使用，不写入本地数据库。不要在不可信页面输入密钥。切换模型后下一次发送会把当前对话交给新模型；可先清空对话。远程入口仅打开用户提供的 dc-server 网站，**不**迁移聊天、文件或密钥。

文本文件和完成的单个对话保存在当前来源的 IndexedDB。输入文件名让模型读取或写入，每次操作均需确认。一次写入最多 256 KiB，覆盖前请先下载备份。停止会终止 Worker、保留草稿，不撤销已批准写入。导入文件为副本，导出需点下载。没有终端、原生文件系统、语音或本机工具权限。无痕窗口关闭、清除站点数据或浏览器回收存储均可能清除数据。

验收：`npx vitest run src/dc-web/agent.test.ts`；在手机和桌面浏览器连接测试端点，批准写入后刷新并检查文件与历史，确认密钥未恢复；拒绝读取并核对下一轮工具结果；在等待审批和请求中停止；用无效 URL 和错误响应确认可修正后重试。
