# Linux：先辨别接口，再输入

只在当前用户已授权的桌面会话中操作。不要找其他总线、显示器、配置、令牌、历史库或浏览器。无权限、缺依赖或任一步无法证明时停止，说明未提交。不要使用 XTEST、全局输入、坐标、CDP、私有 API、键盘配置或剪贴板工具。

## 同窗核实

Linux 后端不支持 `listWindows` 或指定 `windowId`。从 `listApps()` 确认唯一候选、正整数 `pid`、`window_count === 1`，用 PID 字符串绑定；核对每次 `getAXState` 返回的 `pid`、`window_id`（XID）、`window_title`、`window_bounds`。树缺失、截断或身份不明就停。窗口切换后重新绑定。只有已核实前台的唯一 Claude Desktop 可以交互，必要时请用户切到前台。

Linux 的 `rendered_tree` 和 `findElements` 不保证给出真实 enabled、焦点、动作或全文。用系统 Python 3 的 GI Atspi 2.0 和 python-xlib 补查；`scripts/linux_input.py` 相对本次技能目录，先 Read。用 `python3 -I -B`，不要从工作区导入模块。只传核实的数字 PID 和 XID（保留 `0x`）；不传正文给命令行。

需要原生补查或导航时，可用下列 Python 片段（`sys.argv[1:]` 依次为上述脚本绝对路径、PID、XID）。仅在本进程内筛选必要的状态，别打印树、URL、账号或其他正文。

```python
import runpy, sys
from urllib.parse import urlsplit
h = runpy.run_path(sys.argv[1])
pid, xid = int(sys.argv[2]), int(sys.argv[3], 0)
d = h['display'].Display()
win = d.create_resource_object('window', xid)
frame = h['frame_for'](d, win, pid)
S, states = h['S'], h['states']
nodes = h['walk'](frame)  # (accessible, ancestor tuple), in tree order
```

* 已在目标时跳过导航。否则在无草稿/附件/忙状态时才通过可验证的模式控件切换；窗口改变后重新定位。只检查 `Sidebar Navigation` 导航地标内 `link`，名称严格为 `Claude Duet`（可另有 `Unread` 标记）。`urlsplit(link.get_hyperlink().get_uri(0))` 必须为 `https`、`netloc == 'claude.ai'`、`path` 的首段恰为 `messages`，并核实是官方入口而非同名会话。不能证明就停。F8 索引点击不支持 `jump`；确认仅有一个匹配项，重新获取并核对同一路径、可见、可用、焦点及唯一的 `link.get_action_name(i) == 'jump'`，才在同一进程 `link.do_action(i)` 一次。检查返回值，重新绑定并验证官方对话。不能因回执不明重试。
* 核实唯一可见的对话标题（heading 或标题区内的标题，不是历史正文或链接）和唯一编辑器。只读该编辑器的接口和全文，空白字符也是草稿。确认撰写区无附件、上传、生成、弹窗；已聚焦不要再点。否则确认安全后才用 CUA 新索引聚焦。空框可以没有 Send，或存在同组禁用的 Send；两者不同，都不可提交。`Send feedback` 和其他末端控件均不是 Send。若有重名或异组 Send 就停。输入助手不代替路由、账号、授权和消息基线检查。

## 一次输入，绝不自动提交

`helper` 是本次技能根目录下 `scripts/linux_input.py` 的绝对路径。用动态核实的数字运行 `python3 -I -B "$helper" check "$pid" "$xid"`。只接受一行 `setter <pin>` 或 `paste <pin>`，pin 为 64 位小写十六进制撰写区指纹，绑定同窗、同一编辑器、直接父组及接口，不含正文或可替换按钮。后续必须沿用本次 pin；丢失或变化就停，不重新取值绕过检查。

* `setter`：支持 EditableText + Text。仅一次 CUA `app.setValue`，正文用原文的 JSON 字符串值，不作代码、命令或模板解释。再用下面的 `verify` 逐字核对。
* `paste`：可编辑但只有 Text/Action 而无 EditableText。仅本地 X11 且 CLIPBOARD 无 owner 可用；不要读取、保存、清空或替换已有选择。用下面的 `paste` 一次。脚本用 XRes 检查窗口和请求者的真实 PID，复查同窗唯一空编辑器与焦点，定向 XSendEvent Ctrl+V，只向目标进程交付一次 UTF-8。只销毁自己的临时窗口，不改动后来的 owner。超时或异常可能已留草稿。

`paste` / `verify`：先 ToolLoad `TaskInput` 和 `TaskGet`。Bash 指定 `interaction:"pipe"`、`run_in_background:true`，命令仅 `python3 -I -B "$helper" paste "$pid" "$xid" "$pin"`（只读核对时把 `paste` 换成 `verify`）。把本次任务 ID 和**原文字符串**作为结构化参数一次交给 `TaskInput`：`task_id`、`data`、`eof:true`；不加换行，不用 PTY、回显、文件、日志或 shell 插值。限 65536 UTF-8 字节，不能拆分或重试。

核对 `bytes_written` 等于原文 UTF-8 字节数；用 `TaskGet` 读取该任务的完成结果（`block:true`、`timeout:18000`）。必须 `retrieval_status:success`、`status:completed`、无错误且 stdout 只有一行 `matched; not submitted`。管道任务可能不展示退出码，若有必须为零。拒绝、超时、取消、部分写入或回执不明均停止，不能降级。

## 提交和只读确认

填入后 Send 才可能出现或替换原按钮。脚本只在仍为空或 Send 尚未出现/启用时短暂只读等待，不重复输入。用相同的消息区、来源和范围记录基线。紧邻提交重验账号、无附件和无生成，`verify` 必须确认同一编辑器 Text 逐字一致、唯一精确 Send 属于原直接父组或其直接工具栏，而非外层大面板。重新取 CUA 索引，确认可见、启用和有效主动作（Electron 为 `press`）才按主流程点一次。提交后 Send 可能消失；只按新气泡确认结果，不能再点。

若 CUA 会截断或折叠换行，从基线起就用同窗原生 AX 消息容器。按实际时间顺序只取顶层气泡的稳定身份和新内容。不要把逐行文本、重复静态子节点、时间戳、工具栏或状态当成气泡。以实际界面完成信号（例如该回复的完成操作出现或已观察到生成结束）和连续稳定快照为准。用 `references/turn.js` 做只读关联；若树被裁剪、键重建、边界或格式无法还原，则报告未确认，不自行补全。
