//! macOS application and File menus. Use the same window commands as the keyboard.
use super::*;

actions!(
    mzip_menu,
    [Preferences, NewTab, OpenFile, CloseTab, HideApp, QuitApp]
);

pub fn install(window: WindowHandle<Mzip>, cx: &mut App) {
    cx.set_menus([
        Menu::new("mzip").items([
            MenuItem::action("设置…", Preferences),
            MenuItem::separator(),
            MenuItem::os_submenu("服务", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("隐藏 mzip", HideApp),
            MenuItem::action("退出 mzip", QuitApp),
        ]),
        Menu::new("文件").items([
            MenuItem::action("新建标签页", NewTab),
            MenuItem::action("打开…", OpenFile),
            MenuItem::action("关闭标签页", CloseTab),
        ]),
    ]);
    cx.on_action(|_: &HideApp, cx| cx.hide());
    macro_rules! command {
        ($action:ty,$key:literal) => {
            cx.on_action(move |_: &$action, cx| {
                let _ = window.update(cx, |s, w, cx| {
                    if s.task.is_none() && s.dialog.is_none() && s.message.is_none() {
                        s.popup = None;
                        s.menu_command($key, w, cx);
                    }
                });
            });
        };
    }
    command!(Preferences, ",");
    command!(OpenFile, "o");
    command!(NewTab, "t");
    command!(CloseTab, "w");
    command!(QuitApp, "q");
}

impl Mzip {
    pub(super) fn menu_command(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match key {
            "q" => cx.quit(),
            "," => self.show_settings(Some(1), w, cx),
            "w" if self.settings.is_some() => self.show_settings(None, w, cx),
            "w" if self.tabs.len() == 1 => w.remove_window(),
            "w" => self.close_tab(self.active, cx),
            "o" => {
                self.show_settings(None, w, cx);
                self.pick(cx);
            }
            "t" => {
                self.show_settings(None, w, cx);
                self.open(home(self.p.home), true, cx);
            }
            "f" if self.settings.is_some() => self.lookup.focus_handle(cx).focus(w, cx),
            "f" => self.search.focus_handle(cx).focus(w, cx),
            "l" if self.settings.is_none() => self.address.focus_handle(cx).focus(w, cx),
            _ => return false,
        }
        cx.notify();
        true
    }
}
