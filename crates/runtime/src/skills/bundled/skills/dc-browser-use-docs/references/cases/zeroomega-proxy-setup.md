# ZeroOmega 安装与自动切换（dcl 的 Browser 或 browser-use 命令）

用于给 browser-use 控制的 Chrome 配置用户已有的网络代理。扩展本身不提供网络服务。文档和输出只用中性描述：扩展安装、网络代理、自动切换和连接验证；不把私人规则列表、访问记录或环境信息写出来。

扩展由用户在命令行给某个持久 profile 装上，脚本不能自己安装。dcl 里用 `dcl browser extensions add --profile 名字 目录`，之后 Browser 调用带 `profile: "名字"`；独立命令用 `browser-use start --extension 目录`。两种方式里扩展和它的设置在浏览器重启后都还在。

## 1. 准备扩展包

- 核对扩展名称：旧 SwitchyOmega 和 ZeroOmega 不混用。这里用支持 Manifest V3 的 ZeroOmega。
- 先检查本地是否已有解压好的目录。需要下载时用本文件同目录 `zeroomega-proxy-setup/` 里的脚本，默认固定已验证的 v3.5.2 并校验 SHA-256。升级版本前先从可信的官方发布记录核实新版本的 SHA-256。
- 中国大陆环境可以用已有的本地代理 `--proxy http://127.0.0.1:10808`，或用户、组织指定的完整 HTTPS 地址 `--url`，镜像内容仍要匹配可信 SHA-256。没有网络时用 `--archive` 指定离线包。不要自动挑选来历不明的镜像，不要关闭 TLS 校验。

```bash
python3 scripts/prepare.py package --destination "$HOME/BrowserTools/ZeroOmega/3.5.2" --proxy http://127.0.0.1:10808
python3 scripts/prepare.py package --destination "$HOME/BrowserTools/ZeroOmega/3.5.2" --archive "$HOME/Downloads/chromium-release.zip"
```

以上二选一。脚本只打印版本和校验结果，出错时不回显路径、URL 或配置内容。解压目录要长期保留，不覆盖已有目录；失败时换一个新目录重试。这个脚本只做准备工作，不参与控制浏览器。

## 2. 生成配置副本

```bash
python3 scripts/prepare.py config --input "$HOME/Private/OmegaOptions.bak" --output "$HOME/Private/upload/OmegaOptions.local.bak" --host 127.0.0.1 --port 10808
```

脚本只改 `+GAE-Proxy.fallbackProxy` 的 host、port 和 `-startupProfileName`，保留原有协议和其他配置；配置里必须有 `GAE-Proxy自动切换`，输出文件不会覆盖原文件。端口同时支持 HTTP 和 SOCKS 时不擅自换协议。

配置副本包含私人数据，留在用户指定的本地目录，不提交、不上传到外部服务。只看脚本给出的摘要，不要 `cat`、`head` 整个备份文件：单行 JSON 一打印就是十几万字符，还会带出规则和订阅地址。把副本单独放进一个只用于上传的目录（上例的 `upload/`），这个目录就是下一步的 `--upload-dir`。

## 3. 启动带扩展的浏览器

dcl 里（扩展在这个 profile 的浏览器下次启动时加载，之后一直保留）：

```bash
dcl browser extensions add --profile proxy "$HOME/BrowserTools/ZeroOmega/3.5.2"
dcl browser extensions list --profile proxy
```

然后 Browser 调用都带 `"profile":"proxy"`，用 `browserUse.extensions()` 取扩展 ID，`browserUse.openExtensionPage({id, page: 'options'})` 打开选项页。这个 profile 里有未被信任的扩展时，带 Vault 参数的调用会被拒绝（`VAULT_EXTENSIONS`）；确实要在这里填凭据，由用户执行 `dcl browser extensions trust --profile proxy 扩展ID`。

独立命令：

```bash
browser-use start --session zeroomega \
  --extension "$HOME/BrowserTools/ZeroOmega/3.5.2" \
  --upload-dir "$HOME/Private/upload"
```

- 返回的 `extensions` 是扩展 ID，后面用它打开扩展页面。`browser-use status --session zeroomega` 也能看到。
- 扩展通过 CDP 的 `Extensions.loadUnpacked` 加载，新版正式版 Chrome 不再认 `--load-extension` 也没关系。`stop` 后再 `start` 会自动重新加载上次的扩展，设置保留在 profile 里；`start --no-extensions` 不带扩展启动。
- 会话已经在运行时不能追加扩展或上传目录，`start` 会报错。不要为此停掉别的任务正在用的会话，换一个 `--session` 名字即可。
- 要配置用户自己的 Chrome（`--endpoint`）：browser-use 不往别人的浏览器里装扩展。请用户在 `chrome://extensions/` 打开开发者模式，选“加载已解压的扩展程序”，然后从扩展详情里读 ID，之后每次运行加 `--allow-extension ID --upload-dir 目录`。上传要求浏览器和 browser-use 在同一台机器上。

## 4. 导入并切到自动切换

把 `EXTENSION_ID` 换成上一步返回的 ID。上传只写文件名，路径相对 `--upload-dir`；目录外的文件（包括 `..` 和指向目录外的链接）会被拒绝。

```bash
browser-use --session zeroomega --arg id=EXTENSION_ID <<'EOF'
await page.goto(`chrome-extension://${browserUse.args.id}/options.html#!/io`);
await page.locator('#restore-local-file').setInputFiles('OmegaOptions.local.bak');
await expect(page.getByText('Options imported.')).toBeVisible({timeout: 10000});
return true;
EOF
```

看到 `Options imported.` 才算导入成功；文件框随后被页面清空不代表失败。导入会替换扩展原有的选项，已有配置的浏览器先按用户授权的范围在本地备份。按页面状态决定是否点 Apply changes，不要重复导入。

```bash
browser-use --session zeroomega --new-tab --arg id=EXTENSION_ID <<'EOF'
await page.goto(`chrome-extension://${browserUse.args.id}/popup/index.html`);
await page.getByText('GAE-Proxy自动切换', {exact: true}).click();
return true;
EOF
```

选择后弹窗页面可能自己关闭，回复里会说明页面已结束，这是正常的。再用一个新标签只读验证：

```bash
browser-use --session zeroomega --new-tab --arg id=EXTENSION_ID <<'EOF'
await page.goto(`chrome-extension://${browserUse.args.id}/popup/index.html`);
return await page.evaluate(() => Array.from(document.querySelectorAll('li.om-active, li.active'))
  .some((item) => item.innerText.trim() === 'GAE-Proxy自动切换'));
EOF
```

新版的活动项是 `li.om-active`，旧版可能是 `li.active`；不要拿链接本身有没有 class 判断。选择器按 ZeroOmega 3.5.2 写，版本不同时先用 `browserUse.getBrowserState({includeElements: true})` 确认。启动配置和当前激活配置都要是目标模式：只写入 `-startupProfileName` 不代表当前已经切换。

## 5. 验收与输出

- 回读扩展 ID、GAE-Proxy 的地址和端口、当前模式、启动模式。联网验证用用户指定的测试站点，只报告标题和成功或失败。页面能打开只说明可达，不能证明走了代理还是直连；需要证明路由时再看扩展的匹配结果或代理日志的脱敏摘要。
- 重启验证：关掉这个任务自己的浏览器（`browserUse.close({})` 或 `browser-use stop --session zeroomega`），再打开，确认扩展还在、模式没变。不能为了验证去关别的任务的浏览器。交付时说明解压目录要保留。
- 脚本只 `return` 需要的几个字段，不要返回整页内容或完整配置。
- 最后给用户 3 到 5 行结果，不显示完整 profile 路径、内部地址、私人规则、认证字段、下载地址的查询参数或大段响应。
