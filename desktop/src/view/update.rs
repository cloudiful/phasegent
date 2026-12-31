use super::*;
use crate::update::State;

impl View<'_> {
    pub(super) fn update_banner(&self) -> Option<El> {
        if self.s.setup.screen != Screen::Tasks {
            return None;
        }
        let version = &self.s.update_release.as_ref()?.version;
        let (message, primary_label, later_label) = match &self.s.update_state {
            State::Available => (
                format!("发现新版本 {version}"),
                Some(("下载更新", "update-download")),
                Some(("稍后", "update-later")),
            ),
            State::Downloading { progress } => {
                (format!("正在下载更新 {version} · {progress}%"), None, None)
            }
            State::Ready {
                confirm: false,
                failed: false,
            } => (
                format!("更新 {version} 已下载"),
                Some(("重启并安装", "update-install")),
                Some(("稍后", "update-later")),
            ),
            State::Ready {
                confirm: false,
                failed: true,
            } => (
                format!("更新 {version} 已下载，安装失败"),
                Some(("重启并安装", "update-install")),
                Some(("稍后", "update-later")),
            ),
            State::Ready {
                confirm: true,
                failed: _,
            } => (
                format!("将退出应用并重启，以安装更新 {version}"),
                Some(("确认安装并重启", "update-confirm")),
                Some(("取消", "update-cancel")),
            ),
            State::DownloadFailed => (
                format!("更新 {version} 下载失败"),
                Some(("重试", "update-download")),
                Some(("稍后", "update-later")),
            ),
            State::Applying => (format!("正在退出并安装更新 {version}…"), None, None),
            State::Idle | State::Checking | State::Disabled | State::Dismissed => return None,
        };
        let text = self
            .label(message, 13., 600., self.t.ink)
            .wrap()
            .wrap_anywhere()
            .min_w(0.)
            .shrink();
        let mut actions = row().gap(space::SM);
        if let Some((label, key)) = primary_label {
            let action = match key {
                "update-download" => primary(label)
                    .key(key)
                    .disabled(self.s.setup.job.is_some())
                    .on_press(|s: &mut Workspace| s.download_update())
                    .build(&self.k),
                "update-install" => primary(label)
                    .key(key)
                    .disabled(self.s.setup.job.is_some())
                    .on_press(|s: &mut Workspace| s.prepare_install_update())
                    .build(&self.k),
                _ => primary(label)
                    .key(key)
                    .disabled(self.s.setup.job.is_some())
                    .on_press(|s: &mut Workspace| s.confirm_install_update())
                    .build(&self.k),
            };
            actions = actions.child(action);
        }
        if let Some((label, key)) = later_label {
            let action = if key == "update-cancel" {
                secondary(label)
                    .key(key)
                    .on_press(|s: &mut Workspace| s.cancel_install_update())
                    .build(&self.k)
            } else {
                secondary(label)
                    .key(key)
                    .on_press(|s: &mut Workspace| s.dismiss_update())
                    .build(&self.k)
            };
            actions = actions.child(action);
        }
        let content = if primary_label.is_none() && later_label.is_none() {
            row().items_center().child(text)
        } else if self.compact {
            col().gap(space::XS).child(text).child(actions)
        } else {
            row()
                .items_center()
                .gap(space::SM)
                .child(text.grow(1.))
                .child(actions)
        };
        Some(content.key("update").fill(self.t.active).padding(space::SM))
    }
}
