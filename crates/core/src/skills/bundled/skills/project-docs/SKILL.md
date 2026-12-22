---
name: project-docs
description: "编写、维护和发布 VitePress 项目文档：文档层级、四级侧边栏、锚点校验、GitHub 关联 Cloudflare Pages 自动构建、cf CLI 绑定域名和上线验证。"
whenToUse: "创建或更新项目文档站、增补章节、调整导航、校验链接，或将文档仓库接入 Cloudflare Pages、配置自定义域名及验证 Git 推送自动部署时使用。"
user-invocable: true
disable-model-invocation: false
---

# 项目文档

写文档前先找约定文件（本机示例：`D:\code\markdown\nexus-docs\文档层级命名约定.md`；其他机器按 `<nexus-docs>\文档层级命名约定.md` 查找）。它定义称呼与层级，本技能只给可执行步骤；两者冲突时以约定为准。

## 层级

```text
书 ⊃ 部 ⊃ 章 ⊃ 篇 ⊃ 节
```

| 级 | 站点实体 | 规则 |
| --- | --- | --- |
| 部 | 侧边栏顶层分组 | 手写标签，语义与章内容相符 |
| 章 | `docs/zh/NN_topic/` 目录 + `readme.md` 导读 | 两位数字 + 下划线 + 短名 |
| 篇 | `docs/zh/NN_topic/NN.md` | 一个页面；标题取自 H1 |
| 节 | 页内 `##` / `###` | 最小目录级；段及以下不入目录 |

侧边栏固定四级（部 → 章 → 篇 → 节），全部默认展开。侧边栏文字就是实际标题，不要加「第 X 部 / 第 X 章」前缀。

## 文件布局

```text
docs/
├─ index.md                 首页
├─ zh/
│  ├─ index.md              中文入口
│  └─ 01_guide/
│     ├─ readme.md          章导读（H1 = 章名）
│     └─ 01.md … 06.md      篇（H1 = 篇名）
└─ .vitepress/config.mts    四级侧边栏生成
```

## 侧边栏

- 在 `config.mts` 里扫描 `docs/zh/NN_*` 目录与 `NN.md` 文件，读取 H1、`##`、`###` 生成四级条目。
- 每一级都写 `collapsed: false`；篇条目同时带 `link` 与 `items`，节链接到 `页面#锚点`。
- 锚点必须与 VitePress 完全一致：

```js
const rControl = /[\u0000-\u001f]/g
const rSpecial = /[\s~`!@#$%^&*()\-_+=[\]{}|\\;:"'“”‘’<>,.?/]+/g
const rCombining = /[\u0300-\u036F]/g
const slug = (str) => str.normalize('NFKD')
  .replace(rCombining, '')
  .replace(rControl, '')
  .replace(rSpecial, '-')
  .replace(/-{2,}/g, '-')
  .replace(/^-+|-+$/g, '')
  .replace(/^(\d)/, '_$1')
  .toLowerCase()
```

全角标点会先被 `NFKD` 归一成 ASCII，再替换成 `-`；直接用 `toLowerCase().replace(/\s+/g,'-')` 会生成错误锚点。

## 新增一篇

1. 在章目录里取下一个编号：`07.md`。
2. 写 H1（篇名）与 `##` / `###`（节），不要用编号前缀。
3. 在章 `readme.md` 的篇列表里补一行。
4. 如果需要顶部导航，更新 `themeConfig.nav`。
5. 构建并检查（见下）。

## 新增一章

1. 新建 `docs/zh/NN_topic/`，写 `readme.md`（H1 = 章名）。
2. 写 `01.md`、`02.md`……，每篇一个 H1。
3. 若需要新的部，在 `config.mts` 的 `guide()` 里增加分组；否则自动归入现有部。
4. 更新 `docs/zh/index.md` 的入口表与 `readme.md` 的结构说明。

## 验证

以 `package.json` 的 `packageManager`、`scripts` 和锁文件为准。pnpm 项目运行 `pnpm install --frozen-lockfile`、`pnpm docs:build`；有 `package-lock.json` 的 npm 项目用 `npm ci`、`npm run docs:build`。只在定义了 `docs:check` 时执行对应脚本，有些站点已将检查串入构建命令。

在实际输出目录（通常为 `docs/.vitepress/dist`）核对每个 `##`/`###` 的锚点和页内相对链接。检查首页、正文、canonical、站点地图、robots.txt 和已启用的检索索引，确保指向同一正式域名。

再抽查构建后的 HTML：

- 侧边栏包含 `VPSidebarItem level-0` 到 `level-3` 四层；
- 没有 `collapsed` 类（表示默认展开）；
- 抽查一个中文标点标题的 `id` 与配置生成的链接一致。

## 内容规则

- 只写验证过的行为；引用源码时给出文件路径与类/方法/行号，不写猜测。
- 命令示例默认只读；涉及数据库用只读连接，不输出密钥。
- 每页 H1 只有一个；`##` 是节，`###` 是节的下级，不再往侧边栏加 `####`。
- 每次结构性修改都追加到 `docs-maintenance.md`：日期、改了什么、验证命令与结果。

## 发布：GitHub → Cloudflare Pages → 自定义域名

只有用户要求发布时才执行。先把源码提交并推送到目标仓库，再让 Pages 连接该仓库，生产构建成功后才绑定域名。已有站点复用关联；后续更新只需推送生产分支并验证，不用 `cf pages deploy` 或 `wrangler pages deploy` 上传本地产物。

### 1. 先推源码

核实组织、仓库可见性、分支和域名。下面用 Tio WebVNC 说明，其他项目替换变量、构建命令和输出路径。新仓库用 `git init -b main`；已有仓库沿用约定，不擅自改名或覆盖远端。检查 `git status`、`git diff` 和暂存内容，只提交源码、配置和锁文件，不提交凭据、日志、`node_modules/`、`.vitepress/dist/`、`.vitepress/cache/`。经授权创建或复用 GitHub 仓库，核实 `origin` 后提交并推送（示例 `git push -u origin main`）。

```bash
owner=io-nexus
repo=tio-webvnc-docs
project=tio-webvnc-docs
branch=main
zone=io.nexus
host=tio-webvnc.io.nexus
sha=$(git rev-parse HEAD)
git ls-remote origin "refs/heads/$branch"
```

远程分支的完整 SHA 必须等于 `$sha`。本机 Cloudflare CLI 的命令名是 `cf`；先看 `cf --version`、`cf auth whoami --json` 的认证状态及目标账号，确认 GitHub 的 Cloudflare Pages 集成有权读取仓库。不要打印密钥、完整项目配置或环境变量。下列写操作默认带 `--dry-run`；只在满足对应条件时去掉该参数实际执行一次，超时先回读。

### 2. 连接仓库并验证自动部署

先用 `cf pages get "$project"` 检查来源。只在明确项目不存在时创建；认证、权限或网络错误不能当作不存在。已有项目指向其他仓库或是 Direct Upload 时，先核实迁移方案，不能直接删除重建。

```bash
cf pages create --name "$project" --production-branch "$branch" \
  --source-type github --source-config-owner "$owner" --source-config-repo-name "$repo" \
  --source-config-production-branch "$branch" --source-config-deployments-enabled \
  --source-config-production-deployments-enabled --build-config-build-command 'pnpm docs:build' \
  --build-config-destination-dir docs/.vitepress/dist --dry-run

cf pages get "$project" | jq '(.result // .) | {subdomain,production_branch,
  source:.source.type,git:(.source.config|{owner,repo_name,production_branch,deployments_enabled,production_deployments_enabled}),
  build:(.build_config|{root_dir,build_command,destination_dir}),
  production:(.canonical_deployment|{environment,url,sha:.deployment_trigger.metadata.commit_hash,
    trigger:.deployment_trigger.type,status:.latest_stage.status})}'
cf pages deployments list --project-name "$project" --env production --per-page 2 | jq 'map({url,status:.latest_stage.status})'
```

- 核实 `github`、仓库、生产分支和两个自动部署开关。首次推送早于项目关联，可能没有部署记录。确认没有排队或在建版本，才用 `cf pages deployments create "$project" --branch "$branch" --dry-run` 预演并按需触发首构建。已有失败记录先查构建日志。
- 手动构建成功不能证明自动部署。用关联后的一次实际文档变更推送验证：GitHub 对应 SHA 的 Cloudflare Pages 检查成功，`canonical_deployment` 为 `production`、`success`、`github:push`，提交等于 `$sha`。不要用预览或仍在构建的 `latest_deployment` 代替生产版本。打开返回的 `pages.dev` 地址，确认能看到本次改动。

### 3. 绑定域名并核对 DNS

```bash
cf pages domains list --project-name "$project" | jq 'map({name,status})'
cf dns records list --zone "$zone" --name "$host" | jq 'map({type,name,content,proxied})'
cf pages domains create "$project" --name "$host" --dry-run
```

只添加尚未绑定、没有冲突的域名。**先关联 Pages，再回读 DNS**。同名记录已正确则复用，冲突则停止，不覆盖。仅当记录为空时，使用项目返回的 `subdomain` 作为 CNAME 目标，不使用某次部署的临时地址。以下示例用于 Cloudflare 托管区内的子域名。

```bash
target=$(cf pages get "$project" | jq -er '(.result // .).subdomain')
cf dns records create --zone "$zone" --body "$(jq -nc --arg n "$host" --arg t "$target" \
  '{type:"CNAME",name:$n,content:$t,proxied:true,ttl:1}')" --dry-run
cf pages domains get "$host" --project-name "$project" | jq '(.result // .) | {name,status,
  verification:.verification_data.status,validation:.validation_data.status}'
```

### 4. 验收并更新入口

- 分别检查域名 `active`、DNS 记录及 HTTPS 正文。出现 522 时先核实生产部署、Pages 绑定和 CNAME；默认地址正常而域名仍 `pending` 时，检查验证状态、证书验证路径和 CAA，勿反复重建项目或 DNS。浏览器能打开也不能替代平台状态检查。
- 用正式域名验证首页 → 正文、站内搜索、深链接、静态资源及启用的 `llms.txt`、`ai/index.json`。核对实际内容和 canonical，不只看 HTTP 200。
- 按发布范围同步 GitHub 主页、README 和门户。IO Nexus 站点还要检查 `io-nexus-docs` 的 `docs/index.md` 与 `docs/projects.md`，推送后核验门户的生产提交及实际跳转。换域名先验新入口，再按授权处理旧入口。记录提交、部署 URL、域名状态及回滚版本。

## 已知坑

- PowerShell `Set-Content -Encoding UTF8` 会写 BOM。Node 的 `readFileSync(..., 'utf8')` 会保留开头的 `\uFEFF`，`/^#\s+/` 匹配不到 H1，侧边栏就回退成文件名（`03.md`、`04.md`）。读取 Markdown 一律先 `replace(/^\uFEFF/, '')`，批量改文件优先用不会写 BOM 的工具。
- 全角标点会先被 `NFKD` 归一成 ASCII，再按 `rSpecial` 转 `-`；不要用简化的 `toLowerCase().replace(/\s+/g, '-')`，否则中文标点标题的锚点对不上。
- `readme.md` 不是 VitePress 的目录索引（只有 `index.md` 是）；章导读链接写 `/zh/NN_topic/readme`。
- 改 `.vitepress/config.mts` 后开发服务器通常会自动重启；侧边栏没变化时先重启 `npm run docs:dev` 再判断。

## 参考实现

- 当前站点（本机示例）：`D:\code\project\project-llm-proxy\java-llm-proxy-docs`
- 约定来源：`<nexus-docs>\文档层级命名约定.md`（本机示例 `D:\code\markdown\nexus-docs\...`）
- 同构站点（本机示例）：`D:\code\markdown\nexus-docs\tio-boot-docs`
