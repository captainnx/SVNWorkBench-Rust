# 本地补丁

基于 crates.io 发布的 `cpui 0.3.0`（Apache-2.0），仅包含两项向后兼容的界面补丁：

- `Dialog::w(width)`：为居中模态对话框指定宽度（逻辑像素）；未调用时保持上游 512px 默认值。
  `Ui::dialog` 内部新增可选 `width` 字段，`Dialog::children` 将宽度交给已有的 `dialog_panel`，
  面板仍受窗口宽度减边距的上限约束，滚动、遮罩、焦点与无障碍语义不变。
- 模态弹窗标题字号改用 `theme.font_size_heading`（原先为正文与标题字号的平均值），在放大正文后保持标题层级。
- `DropdownMenu::w(width)`：为下拉菜单指定宽度，未调用时保持按内容宽度且最小 192px 的行为；
  用于让仓库浏览「最近」下拉框从地址输入框左缘延伸到「最近」按钮右缘。
- macOS Dock 图标支持：主窗口创建时，若运行环境不是已声明 `CFBundleIconFile` / `CFBundleIconName`
  的 `.app` 包，将 `Options::icon` 通过 `NSApplication::setApplicationIconImage:` 设置为 Dock 图标。
