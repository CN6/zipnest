//! Tiny i18n: zh/en string tables, Chinese font loading, and image decode.

use eframe::egui;
use std::collections::HashMap;
use std::ops::Deref;

/// The language to start in when the settings file says `"system"`.
///
/// Only two UI languages ship, so every non-Chinese Windows UI language
/// resolves to English. The old version returned `"zh-CN"` unconditionally,
/// which meant an English (or German, or Japanese) Windows opened in Chinese
/// until the user found the setting and changed it.
pub fn os_language() -> &'static str {
    if system_ui_is_chinese() {
        "zh-CN"
    } else {
        "en-US"
    }
}

/// Whether the *user's* Windows UI language is Chinese.
#[cfg(windows)]
fn system_ui_is_chinese() -> bool {
    /// `LANG_CHINESE` from winnt.h. A LANGID is a primary language in the low
    /// 10 bits plus a sub-language above it, so this matches zh-CN, zh-TW and
    /// zh-HK alike: Simplified Chinese is all this build ships, and a Chinese
    /// UI beats an English one for any of them.
    const LANG_CHINESE: u16 = 0x04;

    #[link(name = "kernel32")]
    extern "system" {
        /// `LANGID GetUserDefaultUILanguage(void)`. The user's own choice for
        /// Windows — not the system default or the installer's language — and
        /// it has no failure mode: on a fresh profile it falls back to the
        /// system default itself.
        fn GetUserDefaultUILanguage() -> u16;
    }

    // Safe: no arguments, no pointers, no allocation, and kernel32 is mapped
    // into every process.
    let langid = unsafe { GetUserDefaultUILanguage() };
    (langid & 0x03ff) == LANG_CHINESE
}

/// Not Windows: no registry-free language API to call, and the native UI only
/// ships for Windows anyway. English is the neutral fallback.
#[cfg(not(windows))]
fn system_ui_is_chinese() -> bool {
    false
}

/// Decode a JPEG/PNG into an egui color image. Used for QR codes.
pub fn load_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, &img))
}

pub fn tr(lang: &str, key: &str) -> String {
    let table: &HashMap<&'static str, &'static str> = if lang == "en-US" {
        EN.deref()
    } else {
        ZH.deref()
    };
    table.get(key).copied().unwrap_or(key).to_string()
}

macro_rules! table {
    ($($k:literal => $v:literal),* $(,)?) => {{
        let mut m: HashMap<&'static str, &'static str> = HashMap::new();
        $( m.insert($k, $v); )*
        m
    }};
}

#[allow(dead_code)]
static ZH: std::sync::LazyLock<HashMap<&'static str, &'static str>> = std::sync::LazyLock::new(
    || {
        table! {
            "app.open" => "打开压缩包",
            "create.new" => "新建压缩包",
            "browser.empty" => "未打开压缩包",
            "browser.columns.name" => "名称",
            "browser.columns.size" => "大小",
            "browser.columns.mtime" => "修改时间",
            "browser.columns.encrypted" => "加密",
            "browser.count" => "{count} 个项目",
            "browser.count_selected" => "已选 {selected} / 共 {count} 个",
            "browser.empty_dir" => "这个文件夹里没有内容",
            "browser.up" => "返回上一级",
            "browser.root" => "根目录",
            "browser.root_crumb" => "全部文件",
            "browser.up_hint" => "退格键也可以返回上一级",
            "browser.search" => "搜索",
            "browser.search.hint" => "在压缩包里找文件…",
            "browser.search.clear" => "清除搜索",
            "browser.search.none" => "没有匹配的文件",
            "browser.search.hits" => "找到 {count} 个匹配项",
            "browser.busy" => "正在解压或压缩，完成后再翻目录或搜索（可以点取消）",
            "browser.drop_title" => "把压缩包拖到这里",
            "browser.drop_hint" => "或者点下面的按钮打开一个压缩包，先预览里面的文件，再决定解压哪些。",
            "browser.formats" => "支持的格式：ZIP、7Z、RAR、TAR、GZ、BZ2、XZ、ISO",
            "first_run.default_set" => "已设为你电脑上的默认解压软件（随时可以在设置里改回去）",
            "extract.title" => "解压到",
            "extract.dest" => "目标文件夹",
            "extract.browse" => "浏览…",
            "conflict.title" => "文件已存在",
            "conflict.body" => "解压时遇到同名文件要怎么处理？",
            "conflict.overwrite" => "覆盖",
            "conflict.skip" => "跳过",
            "conflict.rename" => "自动重命名",
            "quota.title" => "超出单次解压上限",
            "quota.body" => "这次要解压的内容约 {size}，超过了单次解压上限 {limit}。\n继续的话会在写满 {limit} 时停止并报错（已写出的文件会留在目标文件夹里）；也可以解除限制，把整个内容解完。",
            "quota.continue" => "解除限制并继续",
            "quota.cancel" => "取消",
            "extract.start" => "开始解压",
            "extract.delete" => "解压并删除",
            "extract.delete_hint" => "解压成功后会永久删除原压缩包；仅在整个压缩包一起解压时可用，失败或取消时保留。",
            "extract.all_hint" => "未选择条目：将解压整个压缩包",
            "extract.dest_absolute" => "目标文件夹要填完整路径，例如 D:\\文件\\解压到这里（不能只写一个文件夹名）",
            "extract.scope_all" => "范围：整个压缩包",
            "extract.scope_selected" => "范围：选中的 {n} 个条目",
            "extract.cancel" => "取消",
            "test.start" => "测试",
            "rowmenu.open" => "打开",
            "rowmenu.extract" => "解压选中项到…",
            "rowmenu.copy_path" => "复制路径",
            "rowmenu.copy_paths" => "复制 {n} 个路径",
            "rowmenu.copied" => "路径已复制",
            "rowmenu.remove" => "删除选中条目",
            "edit.add_files" => "添加文件…",
            "edit.add_files.choice_title" => "添加到压缩包",
            "edit.add_files.choice_body" => "要把文件还是整个文件夹加进这个压缩包？",
            "edit.remove" => "删除选中条目",
            "edit.remove.hint" => "先选中要删除的条目",
            "edit.title" => "修改压缩包",
            "edit.remove.title" => "删除这些条目？",
            "edit.remove.body" => "将从压缩包里永久删除 {count} 个条目，原来的内容无法找回（原压缩包会被改写）：",
            "edit.remove.more" => "……还有 {count} 个没有列出",
            "edit.remove.confirm" => "删除",
            "job.update.ok" => "压缩包已更新",
            "job.current_update" => "正在写入：",
            "error.update_unsupported" => "这个格式不能直接改（只有 ZIP 和 7z 支持添加/删除条目）",
            "error.update_empty" => "没有要做的改动",
            "error.update_missing_entry" => "压缩包里找不到要删除的条目",
            "error.update_nothing_to_remove" => "选中的目录里没有可删除的条目",
            "test.title" => "测试压缩包",
            "test.all_hint" => "未选择条目：测试整个压缩包",
            "job.test.ok" => "校验完成：{count} 个文件全部完好",
            "job.current_extract" => "正在解压：",
            "job.extracting" => "正在解压",
            "job.extract_failed" => "解压失败",
            "job.output" => "输出位置",
            "job.progress" => "进度",
            "job.all_written" => "{count} 个项目已全部写入目标文件夹",
            "job.current_create" => "正在打包：",
            "job.test.failed" => "有文件没通过校验",
            "extract.success" => "解压完成",
            "password.title" => "需要密码",
            "password.prompt" => "这个压缩包已加密，请输入密码",
            "password.hint" => "密码",
            "password.wrong" => "密码不对，请再试一次",
            "password.ok" => "确定",
            "password.cancel" => "取消",
            "error.title" => "错误",
            "error.engine" => "操作失败",
            "error.io" => "读写失败（文件被占用、路径无效或磁盘空间不足）",
            "error.create_only_links" => "要打包的内容全是指向别处的链接（符号链接或目录联接），没有可以打进去的文件，因此没有生成压缩包。",
            "error.not_an_archive" => "不是有效的压缩包",
            "error.password_required" => "需要密码",
            "error.password_incorrect" => "密码错误",
            "error.corrupt" => "压缩包内容已损坏，不是密码问题",
            "error.password_unsupported" => "该压缩包不支持密码",
            "error.cancelled" => "已取消",
            "error.security_blocked" => "条目名不安全",
            "error.quota_exceeded" => "解压内容超出大小限制",
            "error.volume_busy" => "这个位置正在被另一个 ZipNest 分卷任务使用，请稍等再试，或换个保存位置。",
            "error.entries_failed" => "有文件没能解压出来 —— 已成功的文件留在目标文件夹里，下面列出的这些没有写出来：",
            "error.archive_delete" => "解压已完成，但原压缩包删除失败（文件可能正被其他程序占用）",
            "error.delete_partial" => "「解压并删除」只能在整个压缩包一起解压时使用；原压缩包已保留",
            "error.delete_skipped" => "有文件因重名被跳过，压缩包里这些文件的新内容还没写出来，因此原压缩包已保留。想删掉压缩包，请改用「覆盖」或「重命名」再解压一次。",
            "error.entry_io" => "无法写入（文件被占用 / 没有权限 / 磁盘空间不足）",
            "error.entry_link" => "路径里出现了符号链接或目录联接，为安全起见拒绝写入",
            "error.entry_path" => "条目名无法映射到安全的路径",
            "error.entry_conflict" => "重名文件太多，无法再生成不冲突的文件名",
            "error.dll_missing" => "缺少解压引擎（7z.dll）",
            "error.settings.invalid" => "设置无效",
            "error.shell.dev_path" => "开发版路径不能注册为默认打开程序，请使用安装后的 ZipNest。",
            "error.shell.associate" => "文件关联注册失败",
            "error.shell.file_menu" => "文件右键菜单注册失败",
            "error.shell.directory_menu" => "文件夹右键菜单注册失败",
            "error.shell.background_menu" => "文件夹背景右键菜单注册失败",
            "settings.title" => "设置",
            "settings.subtitle" => "管理外观、解压行为和系统集成",
            "settings.footer_hint" => "保存后会立即应用，无需重启 ZipNest。",
            "settings.back" => "返回",
            "settings.donate" => "支持我们",
            "settings.donate.title" => "支持 ZipNest",
            "settings.donate.body" => "ZipNest 完全免费。它为你省了时间，你的支持就是最好的回报。",
            "settings.donate.wechat" => "微信支付",
            "settings.donate.alipay" => "支付宝",
            "create.title" => "新建压缩包",
            "create.sources" => "要添加的文件",
            "create.add_files" => "添加文件…",
            "create.add_folder" => "添加文件夹…",
            "create.dest" => "输出压缩包",
            "create.dest_hint" => "点下面的「浏览…」选择保存位置",
            "create.format" => "格式",
            "create.level" => "压缩等级",
            "create.level.store" => "仅存储",
            "create.level.fastest" => "最快",
            "create.level.normal" => "标准",
            "create.level.maximum" => "最大",
            "create.level.ultra" => "极致",
            "create.method" => "压缩方法",
            "create.method.auto" => "自动",
            "create.method.copy" => "不压缩",
            "create.method.deflate" => "Deflate",
            "create.method.lzma2" => "LZMA2",
            "create.method.bzip2" => "BZip2",
            "create.volume" => "分卷大小",
            "create.volume.off" => "关闭",
            "create.volume.10m" => "10 MB",
            "create.volume.100m" => "100 MB",
            "create.volume.1g" => "1 GB",
            "create.volume.custom" => "自定义",
            "create.password" => "密码",
            "create.encrypt_names" => "加密文件名（仅 7z）",
            "create.sfx" => "自解压可执行文件（仅 7z）",
            "create.start" => "开始创建",
            "create.need_sources" => "先添加要打包的文件",
            "create.need_dest" => "先选择保存位置",
            "create.need_password" => "两次密码不一致",
            "create.need_volume" => "分卷大小无效（例如 100m、1g，最小 64k）",
            "pick.all" => "所有文件",
            "pick.archives" => "压缩包",
            "format.zip" => "ZIP 压缩包 (*.zip)",
            "format.7z" => "7z 压缩包 (*.7z)",
            "format.tar" => "TAR 归档 (*.tar)",
            "format.tar.gz" => "TAR.GZ 归档 (*.tar.gz)",
            "format.tar.bz2" => "TAR.BZ2 归档 (*.tar.bz2)",
            "format.tar.xz" => "TAR.XZ 归档 (*.tar.xz)",
            "help.title" => "帮助",
            "help.format" => "压缩包格式。7z 压缩率最高；zip 兼容性最好（任何系统都能直接打开）；TAR 系列常用于 Unix/Linux，TAR 本身不压缩，配合 GZ/BZ2/XZ 才压缩。",
            "help.level" => "压缩等级：等级越高，压缩后文件越小，但打包越慢、越费 CPU。\n· 仅存储：不压缩，原样打包，最快\n· 最快：轻度压缩，速度快\n· 标准：速度和体积均衡（推荐）\n· 最大：压缩更小，速度较慢\n· 极致：体积最小，速度最慢",
            "help.method" => "压缩算法，影响压缩率和速度：\n· 自动：让程序按格式选最合适的\n· 复制：不压缩直接存（用于已压缩的文件）\n· Deflate：ZIP 常用，兼容性好\n· LZMA2：7z 常用，压缩率更高\n· BZip2：压缩率较高，速度较慢",
            "help.password" => "设置密码后，打开和解压这个压缩包都需要密码。留空表示不加密。7z 格式支持 AES-256 强加密。",
            "help.encrypt_names" => "勾选后，压缩包内的文件名也会被加密，看不到内容列表。只有 7z 格式支持。",
            "help.volume" => "把大文件拆成多个指定大小的小分卷，方便复制或上传。\n· 10 MB / 100 MB / 1 GB：固定分卷大小\n· 自定义：按你输入的体积分卷，例如 100m 或 1g\n· 关闭：不拆分，打成一个文件",
            "job.canceled" => "取消",
            "job.ok" => "完成",
            "job.done" => "完成",
            "job.ok_deleted" => "解压完成，原压缩包已删除",
            "job.ok_skipped" => "完成（{count} 个已存在的文件按你的选择跳过）",
            "job.ok_renamed" => "完成（{count} 个怪名字已自动改成 Windows 能用的名字，文件都在）",
            "job.ok_conflict_renamed" => "完成（{count} 个文件和已有的文件重名，已改名保存，内容都在）",
            "job.conflict_renamed.header" => "这些文件因为重名改了名（内容完整，都在目标文件夹里）：",
            "job.ok_create_skipped" => "已生成压缩包，但有 {count} 项指向别处的链接没有打进去",
            "job.create_skipped.header" => "{count} 项是指向别处的链接（符号链接或目录联接），没有打进压缩包：",
            "job.create_skipped.dir" => "（整个文件夹）",
            "job.create_skipped.more" => "……还有 {count} 项没有列出",
            "job.renamed.header" => "这些文件名改了（内容完整，都在目标文件夹里）：",
            "job.open_folder" => "打开所在的文件夹",
            "job.close" => "关闭",
            "create.password_confirm" => "再输一次",
            "create.password_mismatch" => "两次输入的密码不一样",
            "create.overwrite_warning" => "这个位置已经有一个压缩包了：{path}\n继续会把它替换掉，原来的文件找不回来。",
            "create.overwrite_warning_volumes" => "这个位置已经有 {count} 个同名分卷：{path}.001 起\n继续会把这 {count} 个分卷全部替换掉，原来的文件找不回来。",
            "create.overwrite_confirm" => "替换它",
            "create.overwrite_cancel" => "换个位置",
            "settings.language" => "语言",
            "settings.theme" => "外观",
            "settings.theme.system" => "跟随系统",
            "settings.theme.light" => "浅色",
            "settings.theme.dark" => "深色",
            "settings.section.general" => "常规",
            "settings.section.extract" => "解压",
            "settings.section.integration" => "系统集成",
            "settings.section.about" => "关于",
            "settings.section.feedback" => "帮助与反馈",
            "settings.feedback.hint" => "遇到问题？先点「复制诊断信息」，再把它粘贴进邮件发给我。这段文字只包含版本号、Windows 版本号、程序所在路径、几个开关状态和最近的错误代号 —— 不含任何文件名或压缩包内容。",
            "settings.feedback.copy" => "复制诊断信息",
            "settings.feedback.copied" => "已复制到剪贴板",
            "settings.feedback.email" => "反馈邮箱",
            "settings.feedback.copy_email" => "复制邮箱",
            "settings.feedback.mail" => "用邮件发送反馈",
            "settings.feedback.mail_subject" => "问题反馈",
            "settings.default_dir.hint" => "留空 = 解压到压缩包旁边的同名文件夹",
            "settings.language.system" => "跟随系统",
            "settings.language.zh" => "简体中文",
            "settings.language.en" => "English",
            "settings.default_dir" => "默认解压目录",
            "settings.ui_zoom" => "界面缩放",
            "settings.ui_zoom.percent" => "{percent}%",
            "settings.max_extract" => "单次解压上限",
            "settings.max_extract.hint" => "单次解压写入的数据量超过该值就停止，用来防止超大解压（解压炸弹）。默认 65536 MB。选「无限制」则不做检查；选「自定义」可填 1 MB 到 16 TB 之间的任意值。",
            "settings.max_extract.unlimited" => "无限制",
            "settings.max_extract.custom" => "自定义",
            "settings.max_extract.default" => "默认 65536 MB",
            "settings.max_extract.range" => "可填 1 MB ～ 16 TB（16,777,216 MB）",
            "settings.motw" => "解压出的文件保留「来自网络」标记",
            "settings.motw.hint" => "从网上下载的压缩包，解压出来的程序会继续被 SmartScreen / Office 当作下载文件检查，更安全。关掉它，解出来的文件会被当成完全本地的文件。U 盘（FAT32/exFAT）写不了这个标记，那里解压不受影响。",
            "job.motw_unmarked" => "有 {count} 个文件没能带上「来自网络」标记：目标磁盘的文件系统（如 U 盘）不支持。文件本身都在。",
            "settings.auto_update" => "启动时自动检查更新",
            "settings.auto_close" => "完成后自动关闭窗口",
            "settings.auto_close.hint" => "压缩或解压完成后自动关掉窗口。关掉后你就看不到「完成」提示和输出位置了，所以默认不自动关闭。测试和增删条目不会自动关——测试结果正是你要看的东西。",
            "settings.version" => "当前版本",
            "settings.shell.associate" => "默认用 ZipNest 打开压缩包",
            "settings.shell.formats" => "哪些格式归 ZipNest 管（勾上的会成为默认打开程序）",
            "settings.shell.open_with_only" => "只在「打开方式」里出现，不改双击行为",
            "settings.shell.open_with_only.short" => "仅打开",
            "settings.shell.assoc_hint" => "勾上的格式会变成 ZipNest 的默认打开方式，下面可以逐个选；取消勾选会立刻还回去。",
            "settings.shell.blocked" => "系统给 {exts} 记住了别的默认程序，所以要再改回来一次 —— 点下面的按钮就行，不用去系统设置里翻。",
            // Shown once, when the settings file could not be read at startup.
            "settings.corrupt" => "设置文件读不出来，已按默认设置启动；原来那份保存到了 {path}，需要的话可以手动恢复。",
            "settings.shell.claim_ok" => "已改好：压缩包现在默认用 ZipNest 打开",
            "settings.shell.claim_partial" => "大部分格式已经改回来，个别格式没能改（系统仍在保护它）",
            "settings.shell.set_default" => "设为默认解压软件",
            "settings.shell.set_default.hint" => "点一下立刻生效，不用重启；以后你想换成别的程序，在系统「默认应用」里改一次即可。",
            "settings.shell.status_ours" => "当前状态：ZipNest 是压缩包的默认打开程序",
            "settings.shell.status_off" => "当前状态：未启用默认关联（上面那个勾选框是关的）",
            "settings.shell.context_menu" => "右键菜单",
            "settings.save" => "保存",
            "update.check" => "检查更新",
            "update.title" => "检查更新",
            "update.checking" => "正在检查更新…",
            "update.latest" => "当前已是最新版本",
            "update.found" => "发现新版本 {version}",
            "update.size" => "安装包大小",
            "update.download" => "下载并安装",
            "update.browser" => "前往下载页",
            "update.hint" => "点「下载并安装」会直接在软件里下载安装包，下载完会先校验再安装。安装时需要你点一次「是」允许它修改程序（这是 Windows 的规则，安装包需要管理员权限）。",
            "update.portable_hint" => "当前这个 ZipNest 是免安装（便携）版，装不上——用安装版才能一键更新。点「前往下载页」可以自己下新版压缩包，解压后覆盖原来的文件即可。",
            "update.downloading" => "正在下载更新…",
            "update.source" => "线路",
            "update.ready" => "安装包已下载并校验通过。点「立即安装」后 ZipNest 会关闭，安装完成后自动重新打开。",
            "update.install" => "立即安装",
            "update.download_again" => "重新下载",
            "update.installing" => "正在安装，稍等一下…",
            "update.failed" => "更新没有完成",
            "update.error.network" => "连不上更新服务器。可能是网络不通，或者下载线路暂时都用不了；过一会儿再试，或者点「检查更新」重试。",
            "update.error.manifest" => "更新信息读取失败（内容不完整或格式不对）。请稍后重试；如果一直这样，去下载页手动更新。",
            "update.error.signature" => "更新信息的签名校验不通过，已停止。这通常说明下载过程中内容被改动了，或者这个版本的程序里的公钥不对；为了安全不会继续安装。",
            "update.error.incomplete" => "安装包没有下载完整就中断了。可以重试，已经下载的部分会接着下。",
            "update.error.hash" => "安装包校验不通过：下载到的文件和官方发布的不是同一份（可能被镜像篡改或传输出错）。已停止，不会安装。",
            "update.error.source" => "所有下载线路都没能提供更新包。请稍后重试，或者去下载页手动更新。",
            "update.error.cancelled" => "已取消。",
            "update.error.io" => "读写文件失败（可能磁盘空间不足，或被安全软件占用）。",
            "update.error.install" => "找不到已下载的安装包，可能被清理掉了。请重新点「下载并安装」。",
            "update.error.portable" => "当前是免安装（便携）版，不能用软件内更新。请到下载页手动更新。",
            "update.installed" => "已更新到 v{version}，现在运行的就是新版本。",
            "update.installed.shell_failed" => "已经更新完成，只有 Windows 11 右键菜单这一项没装上（不影响解压和压缩）。重新运行一次安装包可以补上。",
            "update.failed.running" => "安装程序没能关掉正在运行的 ZipNest，安装中止了。完全退出 ZipNest（包括托盘和右键菜单打开的其他窗口）后再试一次。",
            "update.error.busy" => "现在还有解压或压缩任务在跑，先等它完成（或取消）再更新——安装程序替换不了正在使用的 ZipNest。",
            "update.failed.busy" => "有文件正被占用，没能替换成新版本（通常是刚退出的进程或安全软件正在扫描）。请过几秒再点一次「检查更新」。",
            "update.failed.installer" => "安装程序没有正常完成。可以再试一次；如果一直不行，去下载页手动安装。",
            "update.pending" => "更新正在进行：安装程序已经启动（可能会弹出 Windows 授权提示）。装好后 ZipNest 会自己重新打开。",
        }
    },
);

#[allow(dead_code)]
static EN: std::sync::LazyLock<HashMap<&'static str, &'static str>> = std::sync::LazyLock::new(
    || {
        table! {
            "app.open" => "Open archive",
            "create.new" => "New archive",
            "browser.empty" => "No archive open",
            "browser.columns.name" => "Name",
            "browser.columns.size" => "Size",
            "browser.columns.mtime" => "Modified",
            "browser.columns.encrypted" => "Encrypted",
            "browser.count" => "{count} items",
            "browser.count_selected" => "{selected} selected / {count} items",
            "browser.empty_dir" => "This folder is empty",
            "browser.up" => "Up one level",
            "browser.root" => "Root",
            "browser.root_crumb" => "All files",
            "browser.up_hint" => "Backspace does the same",
            "browser.search" => "Search",
            "browser.search.hint" => "Find a file in this archive…",
            "browser.search.clear" => "Clear search",
            "browser.search.none" => "No matching files",
            "browser.search.hits" => "{count} matches",
            "browser.busy" => "An extract or create job is running — browse or search once it finishes (Cancel still works)",
            "browser.drop_title" => "Drop an archive here",
            "browser.drop_hint" => "or use the button below to open one, preview what is inside, then choose what to extract.",
            "browser.formats" => "Supported formats: ZIP, 7Z, RAR, TAR, GZ, BZ2, XZ, ISO",
            "first_run.default_set" => "ZipNest is now your default archive app — you can change that in Settings any time",
            "extract.title" => "Extract to",
            "extract.dest" => "Destination folder",
            "extract.browse" => "Browse…",
            "conflict.title" => "Files already exist",
            "conflict.body" => "What should happen to files that are already in the destination?",
            "conflict.overwrite" => "Overwrite",
            "conflict.skip" => "Skip",
            "conflict.rename" => "Rename automatically",
            "quota.title" => "Extract limit exceeded",
            "quota.body" => "This extraction is about {size}, which is over the extract limit of {limit}.\nContinuing will stop with an error once {limit} is written; you can also turn the limit off and unpack the whole thing.",
            "quota.continue" => "Remove limit and continue",
            "quota.cancel" => "Cancel",
            "extract.start" => "Extract",
            "extract.delete" => "Extract and delete",
            "extract.delete_hint" => "Deletes the source archive after a successful extraction. Only available when extracting the whole archive; failed or cancelled runs keep it.",
            "extract.all_hint" => "Nothing selected: extract the whole archive",
            "extract.dest_absolute" => "The destination needs a full path, e.g. D:\\Files\\Extract here (a bare folder name is not enough)",
            "extract.scope_all" => "Scope: the whole archive",
            "extract.scope_selected" => "Scope: {n} selected entries",
            "extract.cancel" => "Cancel",
            "test.start" => "Test",
            "rowmenu.open" => "Open",
            "rowmenu.extract" => "Extract selected to…",
            "rowmenu.copy_path" => "Copy path",
            "rowmenu.copy_paths" => "Copy {n} paths",
            "rowmenu.copied" => "Paths copied",
            "rowmenu.remove" => "Delete selected",
            "edit.add_files" => "Add files…",
            "edit.add_files.choice_title" => "Add to archive",
            "edit.add_files.choice_body" => "Add files, or a whole folder?",
            "edit.remove" => "Delete selected",
            "edit.remove.hint" => "Select the entries to delete first",
            "edit.title" => "Edit archive",
            "edit.remove.title" => "Delete these entries?",
            "edit.remove.body" => "Permanently removes {count} entries from the archive. The original contents cannot be recovered (the archive is rewritten):",
            "edit.remove.more" => "…and {count} more not listed",
            "edit.remove.confirm" => "Delete",
            "job.update.ok" => "Archive updated",
            "job.current_update" => "Writing: ",
            "error.update_unsupported" => "This format cannot be edited in place (only ZIP and 7z can gain or lose entries)",
            "error.update_empty" => "Nothing to change",
            "error.update_missing_entry" => "The entry to delete is not in the archive",
            "error.update_nothing_to_remove" => "The selected folder holds nothing that can be deleted",
            "test.title" => "Test archive",
            "test.all_hint" => "Nothing selected: test the whole archive",
            "job.test.ok" => "Checked {count} files — all intact",
            "job.current_extract" => "Extracting: ",
            "job.extracting" => "Extracting",
            "job.extract_failed" => "Extraction failed",
            "job.output" => "Output location",
            "job.progress" => "Progress",
            "job.all_written" => "{count} items written to the destination folder",
            "job.current_create" => "Packing: ",
            "job.test.failed" => "Some files failed the check",
            "extract.success" => "Extraction complete",
            "password.title" => "Password required",
            "password.prompt" => "This archive is encrypted. Enter its password.",
            "password.hint" => "Password",
            "password.wrong" => "Wrong password, try again",
            "password.ok" => "OK",
            "password.cancel" => "Cancel",
            "error.title" => "Error",
            "error.engine" => "Operation failed",
            "error.io" => "Read/write failed (file in use, invalid path, or out of disk space)",
            "error.create_only_links" => "Everything chosen points elsewhere (symbolic links or directory junctions), so there was nothing to put in an archive and none was created.",
            "error.not_an_archive" => "Not a valid archive",
            "error.password_required" => "Password required",
            "error.password_incorrect" => "Wrong password",
            "error.corrupt" => "The archive's contents are damaged — this is not a password problem",
            "error.password_unsupported" => "This archive does not support passwords",
            "error.cancelled" => "Cancelled",
            "error.security_blocked" => "Entry name is unsafe",
            "error.quota_exceeded" => "Extracted content exceeds the size limit",
            "error.volume_busy" => "Another ZipNest split-archive job is using this location. Wait a moment and try again, or pick a different destination.",
            "error.entries_failed" => "Some entries could not be extracted. The files that worked are in the destination; these are not:",
            "error.archive_delete" => "Extraction finished, but the source archive could not be deleted (another program may have it open)",
            "error.delete_partial" => "\"Extract and delete\" only works when extracting the whole archive; the source was kept",
            "error.delete_skipped" => "Some files were skipped because the destination already had them, so the archive's version of those files never reached the disk. The source archive was kept — re-extract with \"overwrite\" or \"rename\" to delete it.",
            "error.entry_io" => "cannot be written (in use / no permission / disk full)",
            "error.entry_link" => "a symlink or directory junction is in the way, so writing there is refused",
            "error.entry_path" => "the entry name cannot be mapped to a safe path",
            "error.entry_conflict" => "too many files with that name to find a free one",
            "error.dll_missing" => "Missing unpacking engine (7z.dll)",
            "error.settings.invalid" => "Invalid settings",
            "error.shell.dev_path" => "A development build cannot be registered as the default handler. Use the installed ZipNest.",
            "error.shell.associate" => "Failed to register file associations",
            "error.shell.file_menu" => "Failed to register the file context menu",
            "error.shell.directory_menu" => "Failed to register the folder context menu",
            "error.shell.background_menu" => "Failed to register the folder background menu",
            "settings.title" => "Settings",
            "settings.subtitle" => "Manage appearance, extraction and system integration",
            "settings.footer_hint" => "Saved settings apply immediately; no restart needed.",
            "settings.back" => "Back",
            "settings.donate" => "Support us",
            "settings.donate.title" => "Support ZipNest",
            "settings.donate.body" => "ZipNest is completely free. If it saved you time, your support is the best reward.",
            "settings.donate.wechat" => "WeChat Pay",
            "settings.donate.alipay" => "Alipay",
            "create.title" => "New archive",
            "create.sources" => "Files to add",
            "create.add_files" => "Add files…",
            "create.add_folder" => "Add folder…",
            "create.dest" => "Output archive",
            "create.dest_hint" => "Click Browse… below to choose where to save it",
            "create.format" => "Format",
            "create.level" => "Level",
            "create.level.store" => "Store",
            "create.level.fastest" => "Fastest",
            "create.level.normal" => "Normal",
            "create.level.maximum" => "Maximum",
            "create.level.ultra" => "Ultra",
            "create.method" => "Method",
            "create.method.auto" => "Auto",
            "create.method.copy" => "Copy",
            "create.method.deflate" => "Deflate",
            "create.method.lzma2" => "LZMA2",
            "create.method.bzip2" => "BZip2",
            "create.volume" => "Split size",
            "create.volume.off" => "Off",
            "create.volume.10m" => "10 MB",
            "create.volume.100m" => "100 MB",
            "create.volume.1g" => "1 GB",
            "create.volume.custom" => "Custom",
            "create.password" => "Password",
            "create.encrypt_names" => "Encrypt file names (7z only)",
        "create.sfx" => "Self-extracting (7z only)",
            "create.start" => "Create",
            "create.need_sources" => "Add something to pack first",
            "create.need_dest" => "Choose where to save it",
            "create.need_password" => "The two passwords differ",
            "create.need_volume" => "Invalid volume size (e.g. 100m or 1g; at least 64k)",
            "pick.all" => "All files",
            "pick.archives" => "Archives",
            "format.zip" => "ZIP archive (*.zip)",
            "format.7z" => "7z archive (*.7z)",
            "format.tar" => "TAR archive (*.tar)",
            "format.tar.gz" => "TAR.GZ archive (*.tar.gz)",
            "format.tar.bz2" => "TAR.BZ2 archive (*.tar.bz2)",
            "format.tar.xz" => "TAR.XZ archive (*.tar.xz)",
            "help.title" => "Help",
            "help.format" => "Archive format. 7z squeezes the most; zip opens everywhere; TAR is common on Unix/Linux and only packs (GZ/BZ2/XZ add compression).",
            "help.level" => "Compression level: higher = smaller file, slower & more CPU.\n· Store: no compression, fastest\n· Fastest: light compression, fast\n· Normal: balanced (recommended)\n· Maximum: smaller, slower\n· Ultra: smallest, slowest",
            "help.method" => "Algorithm behind compression: Auto picks per format, Copy stores as-is, Deflate is zip-classic, LZMA2 is best for 7z, BZip2 compresses well but slower.",
            "help.password" => "Locks the archive with a password (7z uses AES-256). Leave empty for no encryption.",
            "help.encrypt_names" => "Also hides file names inside the archive (7z only).",
            "help.volume" => "Splits into smaller parts for copying/uploading: 10/100 MB, 1 GB, or custom like 100m/1g. Off = single file.",
            "job.canceled" => "Cancel",
            "job.ok" => "Done",
            "job.done" => "Done",
            "job.ok_deleted" => "Extraction complete, source archive deleted",
            "job.ok_skipped" => "Done ({count} existing files left alone as you chose)",
            "job.ok_renamed" => "Done ({count} odd names were rewritten so Windows could store them — nothing is missing)",
            "job.ok_conflict_renamed" => "Done ({count} files had the same name as an existing one and were saved under a new name — nothing is missing)",
            "job.conflict_renamed.header" => "These files were renamed because the name was already taken (content is complete, all in the destination):",
            "job.ok_create_skipped" => "Archive created, but {count} links pointing elsewhere were left out",
            "job.create_skipped.header" => "{count} of these point elsewhere (symbolic links or directory junctions) and were not packed:",
            "job.create_skipped.dir" => "(whole folder)",
            "job.create_skipped.more" => "…and {count} more not listed",
            "job.renamed.header" => "These names changed (content is complete, all in the destination):",
            "job.open_folder" => "Open the folder",
            "job.close" => "Close",
            "create.password_confirm" => "Type it again",
            "create.password_mismatch" => "The two passwords are not the same",
            "create.overwrite_warning" => "An archive already exists at {path}.\nContinuing replaces it, and the old one cannot be brought back.",
            "create.overwrite_warning_volumes" => "There are already {count} matching volumes here, starting at {path}.001.\nContinuing replaces them all, and the old files cannot be brought back.",
            "create.overwrite_confirm" => "Replace it",
            "create.overwrite_cancel" => "Pick another place",
            "settings.language" => "Language",
            "settings.theme" => "Appearance",
            "settings.theme.system" => "System",
            "settings.theme.light" => "Light",
            "settings.theme.dark" => "Dark",
            "settings.section.general" => "General",
            "settings.section.extract" => "Extraction",
            "settings.section.integration" => "Windows integration",
            "settings.section.about" => "About",
            "settings.section.feedback" => "Help & feedback",
            "settings.feedback.hint" => "Something not working? Copy the diagnostics first, then paste them into an email. The text only holds the version, your Windows build, where the program lives, a few toggle states and the last error code — no file names and no archive contents.",
            "settings.feedback.copy" => "Copy diagnostics",
            "settings.feedback.copied" => "Copied to clipboard",
            "settings.feedback.email" => "Feedback email",
            "settings.feedback.copy_email" => "Copy address",
            "settings.feedback.mail" => "Send feedback by email",
            "settings.feedback.mail_subject" => "problem report",
            "settings.default_dir.hint" => "Empty = a folder named after the archive, next to it",
            "settings.language.system" => "System",
            "settings.language.zh" => "Simplified Chinese",
            "settings.language.en" => "English",
            "settings.default_dir" => "Default extract folder",
            "settings.ui_zoom" => "UI zoom",
            "settings.ui_zoom.percent" => "{percent}%",
            "settings.max_extract" => "Extract limit",
            "settings.max_extract.hint" => "Extraction stops once a single run writes more than this — the zip-bomb guard. Default: 65536 MB. Choose \"Unlimited\" to turn the check off, or \"Custom\" for any value from 1 MB to 16 TB.",
            "settings.max_extract.unlimited" => "Unlimited",
            "settings.max_extract.custom" => "Custom",
            "settings.max_extract.default" => "Default 65536 MB",
            "settings.max_extract.range" => "1 MB – 16 TB (16,777,216 MB)",
            "settings.motw" => "Keep the downloaded-file mark on extracted files",
            "settings.motw.hint" => "Files from a downloaded archive stay subject to SmartScreen and Office Protected View, as they were before unpacking. Turn it off and they are treated as fully local. A USB stick (FAT32/exFAT) cannot hold the mark; extraction there is unaffected.",
            "job.motw_unmarked" => "{count} files could not carry the downloaded-file mark: the destination filesystem (a USB stick, say) does not support it. The files themselves are all there.",
            "settings.auto_update" => "Check for updates on startup",
            "settings.auto_close" => "Close the window when a job finishes",
            "settings.auto_close.hint" => "Close the window by itself after a create or extract job. Its completion message and output path go with it, so this is off by default. A test or an in-place edit never closes it: the test result is what you are there to read.",
            "settings.version" => "Current version",
            "settings.shell.associate" => "Open archives with ZipNest by default",
            "settings.shell.formats" => "Formats ZipNest manages (ticked ones become the default handler)",
            "settings.shell.open_with_only" => "listed under Open with only; double-click behaviour unchanged",
            "settings.shell.open_with_only.short" => "Open only",
            "settings.shell.assoc_hint" => "Ticked formats become ZipNest's default handler — pick them individually below; unticking hands one straight back.",
            "settings.shell.blocked" => "Windows has another default app recorded for {exts}, so it needs changing back once — the button below does that, with no trip to Windows Settings.",
            "settings.corrupt" => "Your settings file could not be read, so ZipNest started with defaults. The old file was kept at {path} if you want it back.",
            "settings.shell.claim_ok" => "Done — archives open with ZipNest by default now",
            "settings.shell.claim_partial" => "Most formats were taken over; Windows still protects the rest",
            "settings.shell.set_default" => "Make ZipNest the default",
            "settings.shell.set_default.hint" => "Takes effect immediately, no restart. You can still hand any format to another program in Windows' own Default apps page later.",
            "settings.shell.status_ours" => "Current: ZipNest is the default for archives",
            "settings.shell.status_off" => "Current: default associations are switched off (the box above is unticked)",
            "settings.shell.context_menu" => "Context menu",
            "settings.save" => "Save",
            "update.check" => "Check for updates",
            "update.title" => "Update",
            "update.checking" => "Checking for updates…",
            "update.latest" => "You're up to date",
            "update.found" => "Version {version} is available",
            "update.size" => "Installer size",
            "update.download" => "Download and install",
            "update.browser" => "Open download page",
            "update.hint" => "Download and install fetches the installer inside the app and checks it before running anything. Installing needs one “Yes” from you so Windows lets the installer modify the program — that is Windows' rule for installers, not something ZipNest can skip.",
            "update.portable_hint" => "This ZipNest is the portable build, which cannot be updated in place — only an installed copy can. Use Open download page to get the new zip and unpack it over the old files.",
            "update.downloading" => "Downloading the update…",
            "update.source" => "Route",
            "update.ready" => "Downloaded and verified. Install closes ZipNest, runs the installer, and reopens the app when it is done.",
            "update.install" => "Install now",
            "update.download_again" => "Download again",
            "update.installing" => "Installing — hang on…",
            "update.failed" => "The update did not finish",
            "update.error.network" => "Could not reach the update server — the network may be down, or every download route is unavailable right now. Try again later, or press Check for updates.",
            "update.error.manifest" => "The update information could not be read (incomplete or malformed). Try again in a while; if it keeps happening, update by hand from the download page.",
            "update.error.signature" => "The update information failed its signature check, so it was refused. That usually means the content changed in transit, or this build carries the wrong public key. Nothing was installed, on purpose.",
            "update.error.incomplete" => "The installer download stopped before it finished. Retrying continues from what was already downloaded.",
            "update.error.hash" => "The downloaded installer does not match the published one (a mirror may have altered it, or the transfer went wrong). It was refused and will not be installed.",
            "update.error.source" => "No download route could supply the update. Try again later, or update by hand from the download page.",
            "update.error.cancelled" => "Cancelled.",
            "update.error.io" => "Writing the file failed — the disk may be full, or security software is holding it.",
            "update.error.install" => "The downloaded installer is gone, probably cleaned up. Press Download and install again.",
            "update.error.portable" => "This is the portable build, which cannot update itself. Please update by hand from the download page.",
            "update.installed" => "Updated to v{version} — this is the new version running now.",
            "update.installed.shell_failed" => "The update is in place; only the Windows 11 context menu was not registered (extraction and compression are unaffected). Running the installer once more fixes it.",
            "update.failed.running" => "The installer could not close the running ZipNest, so it stopped. Quit ZipNest completely — including other windows opened from the tray or the context menu — and try again.",
            "update.error.busy" => "An extract or create task is still running. Wait for it to finish (or cancel it) before updating — the installer cannot replace a ZipNest that is in use.",
            "update.failed.busy" => "Some files were still in use, so they were not replaced (usually a just-exited process or a virus scan). Wait a few seconds and press Check for updates again.",
            "update.failed.installer" => "The installer did not finish normally. You can try again; if it keeps failing, install by hand from the download page.",
            "update.pending" => "The update is running: the installer has started (Windows may be showing a permission prompt). ZipNest will reopen by itself when it finishes.",
        }
    },
);

#[cfg(test)]
mod tests {
    use super::{EN, ZH};
    use std::ops::Deref;

    /// Every error key the Rust side can hand to the UI (engine constants from
    /// `archive-core/src/error.rs`, the IPC layer's own keys, and the shell
    /// integration warnings). `tr()` falls back to printing the key itself, so
    /// a missing one shows the user `error.io` — this list is the guard.
    const ERROR_KEYS: [&str; 32] = [
        "error.archive_delete",
        "error.cancelled",
        "error.corrupt",
        "error.create_only_links",
        "error.delete_partial",
        "error.delete_skipped",
        "error.dll_missing",
        "error.engine",
        "error.entries_failed",
        "error.entry_conflict",
        "error.entry_io",
        "error.entry_link",
        "error.entry_path",
        "error.io",
        "error.not_an_archive",
        "error.password_incorrect",
        "error.password_required",
        "error.password_unsupported",
        "error.quota_exceeded",
        "error.security_blocked",
        "error.settings.invalid",
        "error.shell.associate",
        "error.shell.background_menu",
        "error.shell.dev_path",
        "error.shell.directory_menu",
        "error.shell.file_menu",
        "error.title",
        "error.update_empty",
        "error.update_missing_entry",
        "error.update_nothing_to_remove",
        "error.update_unsupported",
        "error.volume_busy",
    ];

    #[test]
    fn both_tables_carry_exactly_the_same_keys() {
        // A key added to one language only used to be invisible: the missing
        // side silently rendered the raw key.
        let zh = ZH.deref();
        let en = EN.deref();
        let mut only_zh: Vec<_> = zh.keys().filter(|k| !en.contains_key(*k)).collect();
        let mut only_en: Vec<_> = en.keys().filter(|k| !zh.contains_key(*k)).collect();
        only_zh.sort();
        only_en.sort();
        assert!(only_zh.is_empty(), "only in zh-CN: {only_zh:?}");
        assert!(only_en.is_empty(), "only in en-US: {only_en:?}");
        assert!(
            zh.len() > 100,
            "the table looks truncated: {} keys",
            zh.len()
        );
    }

    #[test]
    fn every_error_key_is_translated_in_both_languages() {
        for key in ERROR_KEYS {
            assert!(ZH.deref().contains_key(key), "zh-CN is missing {key}");
            assert!(EN.deref().contains_key(key), "en-US is missing {key}");
        }
    }

    #[test]
    fn the_dynamically_built_keys_all_exist() {
        // These are assembled with `format!` at the call site, so a typo or a
        // removed option shows up as a raw key rather than a compile error.
        for level in ["store", "fastest", "normal", "maximum", "ultra"] {
            let key = format!("create.level.{level}");
            assert!(ZH.deref().contains_key(key.as_str()), "zh-CN lacks {key}");
            assert!(EN.deref().contains_key(key.as_str()), "en-US lacks {key}");
        }
        for method in ["auto", "copy", "deflate", "lzma2", "bzip2"] {
            let key = format!("create.method.{method}");
            assert!(ZH.deref().contains_key(key.as_str()), "zh-CN lacks {key}");
            assert!(EN.deref().contains_key(key.as_str()), "en-US lacks {key}");
        }
        for volume in ["off", "10m", "100m", "1g", "custom"] {
            let key = format!("create.volume.{volume}");
            assert!(ZH.deref().contains_key(key.as_str()), "zh-CN lacks {key}");
            assert!(EN.deref().contains_key(key.as_str()), "en-US lacks {key}");
        }
        for theme in ["system", "light", "dark"] {
            let key = format!("settings.theme.{theme}");
            assert!(ZH.deref().contains_key(key.as_str()), "zh-CN lacks {key}");
            assert!(EN.deref().contains_key(key.as_str()), "en-US lacks {key}");
        }
        // The file-dialog filters (new in v0.4.11: they used to be English-only
        // literals in main.rs).
        for format in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz"] {
            let key = format!("format.{format}");
            assert!(ZH.deref().contains_key(key.as_str()), "zh-CN lacks {key}");
            assert!(EN.deref().contains_key(key.as_str()), "en-US lacks {key}");
        }
    }

    #[test]
    fn os_language_reports_one_of_the_shipped_languages() {
        // Whatever Windows answers, the result has to be a tag the settings
        // file accepts and a table exists for — otherwise `tr()` would print
        // raw keys for the whole UI.
        let lang = super::os_language();
        assert!(
            matches!(lang, "zh-CN" | "en-US"),
            "os_language() returned {lang}, which has no string table"
        );
        assert_ne!(
            super::tr(lang, "settings.title"),
            "settings.title",
            "the detected language has no string table"
        );
    }

    #[test]
    fn a_missing_key_still_comes_back_as_itself() {
        // Documented fallback: better a visible key than an empty label.
        assert_eq!(super::tr("zh-CN", "nope.not.here"), "nope.not.here");
        assert_eq!(super::tr("en-US", "nope.not.here"), "nope.not.here");
    }
}
