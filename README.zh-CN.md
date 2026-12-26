# phasegent

[English](README.md)

`phasegent` 是一个命令行工具，用来跟踪 issue，并将它们与 Git 分支和工作树关联。
你可以独立使用，也可以让 OpenCode 智能体通过结构化记录共享进度和评审结果。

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

## 配合 OpenCode 使用

插件负责管理会话使用的工作树，`phasegent` 技能提供任务跟踪流程和角色指引。
如需仅在当前仓库副本中安装，请为两条命令分别加上 `--project`。

```sh
phasegent plugin install
phasegent skill install
```

## 帮助

运行 `phasegent --help` 查看命令列表，或用 `phasegent --help issue create` 查看创建选项。
另见[智能体记录](docs/agent-records.md)和[工作树维护](docs/worktree-maintenance.md)。

**许可证：** [Apache-2.0](LICENSE)
