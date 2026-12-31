---
name: dc-toolscript-docs
description: ToolScript 调用指南。用 JavaScript 发现可用工具、查参数、组合 Bash、读取配置、修改文件、查询 LSP/MCP，处理部分失败并缩短返回结果。
---

# ToolScript

适合把有依赖的调用、筛选和汇总放进一次请求。只需一次普通读取且有原生工具时可以直接用原生工具。`source` 是异步函数体，不包 `main()`；顶层 `await`，用 `return` 返回模型需要的字段。`args` 来自同名 JSON 对象，`console.log` 进入 `logs`。每次都有新的 JS 环境。

```json
{"source":"const r = await tools.read(args.file, {limit: 5}); return r.content", "args":{"file":"README.md"}, "description":"查看项目说明"}
```

## 先确认工具与参数

```js
const available = (await tools.list()).filter(t => t.nested);
return available.map(({name, shortcut}) => [name, shortcut]);
```

```js
return await tools.has('SQLite') ? await tools.schema('SQLite') : null;
```

`name` 区分大小写；`loaded` 指模型可直接调用，`nested` 指脚本可以尝试，不等于权限已批准。`schema` 返回原生输入 JSON Schema，不可调用时为 `null`。快捷方法接受原生参数对象并自动解析 JSON 结果，普通文本仍是字符串；`await tools.call('Bash', {command:'pwd'})` 保留原始返回值。支持嵌套的快捷方法不需要 `ToolLoad`，也不会改变下一轮的模型工具列表。

## 搜索、选字段、编辑

```js
const [files, matches] = await Promise.all([
  tools.glob('src/**/*.ts'),
  tools.grep('createClient', {path:'src', output_mode:'content', head_limit:8})
]);
return {files, matches:matches.content};
```

```js
const r = await tools.read('package.json', {select:['name','scripts.test','/scripts/test.unit']});
return JSON.parse(r.content);
```

普通 `Read` 返回带行号的 `content`。`select` 返回 `{values,missing}` 的 JSON 字符串，不算编辑前的读取。当前编辑工具取决于模型与配置，先查 `has`。修改前读取所有现有目标，文件变动后重读；写入必须串行。以下示例仅在用户授权相应修改时使用：

```js
if (!(await tools.has('Edit'))) return await tools.schema('ApplyPatch');
await tools.read(args.file);
return await tools.edit(args.file, args.before, args.after);
```

新建文件可用 `tools.write(path, content)` 或 `tools.apply_patch(patch)`（别名 `tools.apply_path`）。只读 `fs` 不能代替编辑前的 Read。本环境不是 Node.js，不提供 npm、`process` 或 `child_process`。

## shell、LSP 和 MCP

```js
const batch = await tools.bash([{command:'git status --short'}, {command:'pwd', cwd:'src'}]);
return batch.results.map(({ok,exit_code,stdout,stderr,error}) => ({ok,exit_code,output:ok ? stdout : error || stderr}));
```

只把独立的前台命令放入数组（1–8 个，按输入顺序返回）；部分失败要逐项检查 `ok`。串行依赖用 `tools.bash('first && second')`。不要在脚本内启动托管后台命令或交互式进程。`fs` 和 `tools.read` 等的相对路径从工作区根目录算起，而 `tools.bash` 从 Shell 的当前目录开始（此前的 `cd` 仍有效）；同一脚本混用两者时给 `tools.bash` 传 `cwd`。

`tools.ssh(name, command, options)` 和 `tools.ssh({name, command, ...})` 都走 SSH 工具，支持 `stdin_file` 等原生参数，自动解析 JSON。先检查退出码和两个截断标记，再使用 stdout、stderr 或解码 base64。输出上限为 64 KiB；大文件用文件传输，含 `[REDACTED]` 的结果不能当原始数据用。

```js
const r = await tools.ssh('fixture', 'wc -c', {stdin_file:'sample.txt'});
if (r.exit_code !== 0 || r.stdout_truncated || r.stderr_truncated) throw Error('Incomplete SSH result');
return r.stdout;
```

```js
if (!(await tools.has('LSP'))) return 'LSP unavailable';
return await tools.lsp({operation:'hover',filePath:args.file,line:args.line,character:args.character});
```

位置从 1 开始，列按 UTF-16 计。`complete:false` 时不要将空结果视为最终结论。MCP 先从目录获取完整名称，例如 `mcp__server__tool`，再按实际 schema 调用：

```js
const schema = await tools.schema(args.name);
if (!schema || !args.input) return schema;
return await tools.mcp(args.name, args.input);
```

也可用 `tools.mcp(server, tool, input)`。只有用户允许委派时才用 `tools.agent({description,prompt})`，仅前台、不可 fork。发现、MCP、LSP、Agent 和消息操作需要所属会话在线。

## 失败与边界

两种调用方式失败都会抛异常，可捕获 `e.code`、`e.tool`、`e.message`；不重试已拒绝的操作。并行读若要保留部分结果，用 `Promise.allSettled`。单次内层参数不超过 32 KiB。长输出先在脚本内提取需要的字段，避免返回整段日志和敏感值。外层任务返回任务 ID 不代表执行完成，不要重复提交。不可递归调用 ToolScript、Workflow、ToolLoad、Skill 或切换计划模式。
