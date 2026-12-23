# ZipNest UI 方向 A · 澄空 / Fluent Air

方向 A 的视觉稿与实现对照。应用内已经按这套视觉语言落地，代码在
`apps/zipnest-native`；这里保留稿子作为设计参考。

## 文件

- `a-fluent-air.html` / `.png` — 主界面：打开压缩包后的文件列表
- `a-empty.html` / `.png` — 空状态：未打开压缩包时的拖放引导
- `a-extract-progress.html` / `.png` — 解压进行中的模态进度卡
- `a-extract-done.html` / `.png` — 解压完成的结果卡
- `a-settings.html` / `.png` — 设置页（页面，而非弹窗）

## 设计要点

- 背景 `#EEF2F7`，主表面 `#FFFFFF`，发丝线 `#E0E7F0`，正文 `#17202A`，次要文字 `#667085`。
- 唯一强调色是 Windows 蓝 `#0A64C2`，只用于主按钮和选中态；其他颜色只用于文件类型的识别。
- 字体 `Segoe UI Variable Text` / `Microsoft YaHei UI`，正文 13–13.5px，标题 20–24px。
- 文件列表是白色大卡片：52px 行高、1px 分隔线、24px 类型徽章；悬停和选中分别用 `#F3F7FC` 和 `#E9F2FC`。
- 设置页是独立页面：顶部返回行 + 居中的三段设置卡，底部固定保存/取消页脚。

所有稿子都是 1440×940，浏览器窗口和控件都能在 egui 里用实心填充、圆角矩形、1px 描边和简单阴影还原，没有依赖模糊或复杂特效。
