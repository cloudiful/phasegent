# phasegent

[English](README.md)

`phasegent` 是一个命令行工具，用来跟踪 issue，并将它们与 Git 分支和工作树关联。
你可以独立使用，也可以配合 OpenCode、Pi、Claude Code 或 Codex CLI 使用。

## 安装

从源码安装需要 Git、稳定版 Rust 和 Cargo：

```sh
git clone https://forgejo.cloud1ful.com/tools/phasegent.git
cd phasegent
cargo install --path . --features postgres,notify-dingtalk,notify-email
```

Windows x64 用户也可以从[发布页](https://forgejo.cloud1ful.com/tools/phasegent/releases)
下载安装 MSI，然后打开新终端。

## 离线试用

在普通终端中，切换到**不属于任何 Git 仓库的目录**，以免 `issue create` 创建或切换分支。
默认配置下，`local` 使用 SQLite 保存 issue，无需账号或网络连接。

```sh
phasegent --provider local issue create --title "Fix login" --body "Handle expired sessions"
phasegent --provider local issue search --query "Fix login"
```

搜索结果中应能看到刚创建的 issue。将 `phasegent --provider local issue get N`
中的 `N` 换成它的编号，即可查看完整描述。

## 连接远程服务

运行 `phasegent --help admin auth` 查看各服务的配置要求。以 Redmine 为例，
将下面的网址换成你的实例地址，再按提示输入 API 密钥：

```sh
phasegent --provider redmine admin auth setup --api-base https://redmine.example.com
```

只有人类操作员可以运行 `admin` 命令。凭据以明文保存在
[phasegent.jsonc](docs/config-file.md) 中，请勿分享该文件。

## 智能体集成

使用 OpenCode、Pi 或 Codex CLI 时，先在可信终端中运行 `phasegent skill install`。
共享技能只提供操作指引，不授予权限。

| 工具 | 支持的能力 | 入门用法 |
| --- | --- | --- |
| OpenCode | 按角色分派任务、发布结构化记录、管理会话工作树 | 运行 `phasegent plugin install`。如需仅在当前项目安装，为两条安装命令分别加上 `--project`。 |
| [Pi](skills/phasegent/references/pi.md) | 只读访问跟踪服务，经用户确认后应用本地改动 | 运行 `phasegent plugin install --host pi` 全局安装扩展，再在 Pi 中执行 `/reload` 和 `/phasegent authorize`。 |
| Claude Code | 仅在明确指定的项目范围内提供调研、规划或评审建议 | 用 `claude --plugin-dir /absolute/path/to/phasegent/assets/claude` 加载可信源码中的插件，试用 `/phasegent:plan`。 |
| [Codex CLI](skills/phasegent/references/codex.md) | 离线分析 issue，不实时访问跟踪服务，也不具备已验证的角色 | 用 `$phasegent` 提供经你审阅、脱敏并确认可分享的 issue 快照。 |

## 帮助

运行 `phasegent --help` 查看命令列表，或用 `phasegent --help issue create` 查看创建选项。
另见[智能体记录](docs/agent-records.md)和[工作树维护](docs/worktree-maintenance.md)。

**许可证：** [Apache-2.0](LICENSE)
