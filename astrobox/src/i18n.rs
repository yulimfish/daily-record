use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    En = 0,
    ZhHans = 1,
    ZhHant = 2,
}

impl Language {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ZhHans,
            2 => Self::ZhHant,
            _ => Self::En,
        }
    }

    pub fn parse_locale(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if lower.starts_with("zh") {
            if lower.contains("hant")
                || lower.contains("-tw")
                || lower.contains("_tw")
                || lower.contains("-hk")
                || lower.contains("_hk")
                || lower.contains("-mo")
                || lower.contains("_mo")
                || lower.contains("rtw")
                || lower.contains("rhk")
            {
                return Some(Self::ZhHant);
            }
            return Some(Self::ZhHans);
        }
        if lower.starts_with("en") {
            return Some(Self::En);
        }
        None
    }
}

static CURRENT_LANG: AtomicU8 = AtomicU8::new(Language::En as u8);

pub fn current_language() -> Language {
    Language::from_u8(CURRENT_LANG.load(Ordering::Acquire))
}

pub fn set_language(lang: Language) {
    CURRENT_LANG.store(lang as u8, Ordering::Release);
}

pub async fn refresh_language() -> Language {
    let ab_lang = crate::astrobox::psys_host_v4::os::astrobox_language().await;
    let parsed = Language::parse_locale(&ab_lang);
    let lang = if let Some(l) = parsed {
        l
    } else {
        let os_locale = crate::astrobox::psys_host_v4::os::locale().await;
        Language::parse_locale(&os_locale).unwrap_or(Language::En)
    };
    set_language(lang);
    lang
}

pub struct Strings {
    pub app_title: &'static str,
    pub connected_watch: &'static str,
    pub no_connected_watch: &'static str,
    pub refresh: &'static str,
    pub syncing: &'static str,
    pub sync_from_watch: &'static str,
    pub auto_sync_on: &'static str,
    pub auto_sync_off: &'static str,
    pub export_stitched_wav: &'static str,
    pub segs_unit: &'static str,
    pub error_prefix: &'static str,
    pub segment_prefix: &'static str,
    pub no_recordings: &'static str,
    pub on_watch: &'static str,
    pub downloaded_segments: &'static str,
    pub downloaded_badge: &'static str,
    pub export_wav: &'static str,
    // Sync status strings
    pub status_ready: &'static str,
    pub status_no_device: &'static str,
    pub err_no_device_selected: &'static str,
    pub status_connecting: &'static str,
    pub status_listing: &'static str,
    pub status_auto_sync_waiting: &'static str,
    pub status_auto_sync_10s: &'static str,
    pub status_auto_sync_off: &'static str,
    pub status_seg_not_downloaded: &'static str,
    pub err_seg_not_downloaded: &'static str,
    pub status_export_cancelled: &'static str,
    pub status_export_write_failed: &'static str,
    pub status_export_finish_failed: &'static str,
    pub status_watch_timed_out: &'static str,
    pub err_watch_list_timed_out: &'static str,
    pub status_transfer_timed_out: &'static str,
}

const EN: Strings = Strings {
    app_title: "Daily Record",
    connected_watch: "Connected Watch",
    no_connected_watch: "No connected watch",
    refresh: "Refresh",
    syncing: "Syncing...",
    sync_from_watch: "Sync from Watch",
    auto_sync_on: "Auto-Sync: ON",
    auto_sync_off: "Auto-Sync: OFF",
    export_stitched_wav: "Export Stitched WAV",
    segs_unit: "segs",
    error_prefix: "Error: ",
    segment_prefix: "Segment #",
    no_recordings: "No recordings loaded yet. Click Sync from Watch.",
    on_watch: "On Watch",
    downloaded_segments: "Downloaded Segments",
    downloaded_badge: "Downloaded",
    export_wav: "Export WAV",
    status_ready: "Ready",
    status_no_device: "No device connected",
    err_no_device_selected: "No connected device selected",
    status_connecting: "Connecting to watch...",
    status_listing: "Listing recordings...",
    status_auto_sync_waiting: "Auto-Sync ON (waiting for watch)",
    status_auto_sync_10s: "Auto-Sync ON (10s)",
    status_auto_sync_off: "Auto-Sync OFF",
    status_seg_not_downloaded: "Segment not downloaded",
    err_seg_not_downloaded: "Segment not downloaded yet",
    status_export_cancelled: "Export cancelled",
    status_export_write_failed: "Export write failed",
    status_export_finish_failed: "Export finish failed",
    status_watch_timed_out: "Watch timed out",
    err_watch_list_timed_out: "Watch did not respond. Try toggling Export OFF/ON in Watch Sync Settings and retry.",
    status_transfer_timed_out: "Transfer timed out",
};

const ZH_HANS: Strings = Strings {
    app_title: "全天候记",
    connected_watch: "已连接手表",
    no_connected_watch: "未连接手表",
    refresh: "刷新",
    syncing: "同步中...",
    sync_from_watch: "从手表同步",
    auto_sync_on: "自动同步: 开",
    auto_sync_off: "自动同步: 关",
    export_stitched_wav: "导出拼接 WAV",
    segs_unit: "段",
    error_prefix: "错误: ",
    segment_prefix: "片段 #",
    no_recordings: "暂无已加载的录音，请点击「从手表同步」。",
    on_watch: "手表端",
    downloaded_segments: "已下载片段",
    downloaded_badge: "已下载",
    export_wav: "导出 WAV",
    status_ready: "就绪",
    status_no_device: "未连接设备",
    err_no_device_selected: "未选择已连接的设备",
    status_connecting: "正在连接手表...",
    status_listing: "正在获取录音列表...",
    status_auto_sync_waiting: "自动同步已开启（等待手表）",
    status_auto_sync_10s: "自动同步已开启（10秒）",
    status_auto_sync_off: "自动同步已关闭",
    status_seg_not_downloaded: "片段尚未下载",
    err_seg_not_downloaded: "该片段尚未下载到本地",
    status_export_cancelled: "导出已取消",
    status_export_write_failed: "导出写入失败",
    status_export_finish_failed: "导出完成失败",
    status_watch_timed_out: "手表响应超时",
    err_watch_list_timed_out: "手表未响应，请在手表「同步设置」中重新开关「导出」后再试",
    status_transfer_timed_out: "传输超时",
};

const ZH_HANT: Strings = Strings {
    app_title: "全天候記",
    connected_watch: "已連接手錶",
    no_connected_watch: "未連接手錶",
    refresh: "重新整理",
    syncing: "同步中...",
    sync_from_watch: "從手錶同步",
    auto_sync_on: "自動同步: 開",
    auto_sync_off: "自動同步: 關",
    export_stitched_wav: "匯出拼接 WAV",
    segs_unit: "段",
    error_prefix: "錯誤: ",
    segment_prefix: "片段 #",
    no_recordings: "暫無已載入的錄音，請點擊「從手錶同步」。",
    on_watch: "手錶端",
    downloaded_segments: "已下載片段",
    downloaded_badge: "已下載",
    export_wav: "匯出 WAV",
    status_ready: "就緒",
    status_no_device: "未連接裝置",
    err_no_device_selected: "未選擇已連接的裝置",
    status_connecting: "正在連接手錶...",
    status_listing: "正在取得錄音列表...",
    status_auto_sync_waiting: "自動同步已開啟（等待手錶）",
    status_auto_sync_10s: "自動同步已開啟（10秒）",
    status_auto_sync_off: "自動同步已關閉",
    status_seg_not_downloaded: "片段尚未下載",
    err_seg_not_downloaded: "該片段尚未下載至本地",
    status_export_cancelled: "匯出已取消",
    status_export_write_failed: "匯出寫入失敗",
    status_export_finish_failed: "匯出完成失敗",
    status_watch_timed_out: "手錶回應逾時",
    err_watch_list_timed_out: "手錶未回應，請在手錶「同步設定」中重新開關「匯出」後再試",
    status_transfer_timed_out: "傳輸逾時",
};

pub fn strings() -> &'static Strings {
    strings_for(current_language())
}

pub const fn strings_for(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &EN,
        Language::ZhHans => &ZH_HANS,
        Language::ZhHant => &ZH_HANT,
    }
}

pub fn fmt_synced(count: usize) -> String {
    match current_language() {
        Language::En => format!("Synced {count} segments"),
        Language::ZhHans => format!("已同步 {count} 个片段"),
        Language::ZhHant => format!("已同步 {count} 個片段"),
    }
}

pub fn fmt_synced_limit(count: usize) -> String {
    match current_language() {
        Language::En => format!("Synced {count} segments (batch limit reached)"),
        Language::ZhHans => format!("已同步 {count} 个片段（已达单次上限）"),
        Language::ZhHant => format!("已同步 {count} 個片段（已達單次上限）"),
    }
}

pub fn fmt_up_to_date(saved: usize) -> String {
    match current_language() {
        Language::En => format!("Up to date ({saved} saved)"),
        Language::ZhHans => format!("已是最新（已存 {saved} 段）"),
        Language::ZhHant => format!("已是最新（已存 {saved} 段）"),
    }
}

pub fn fmt_up_to_date_segments(count: usize) -> String {
    match current_language() {
        Language::En => format!("Up to date ({count} segments)"),
        Language::ZhHans => format!("已是最新（共 {count} 段）"),
        Language::ZhHant => format!("已是最新（共 {count} 段）"),
    }
}

pub fn fmt_watch_busy(seq: u64) -> String {
    match current_language() {
        Language::En => format!("Watch busy (segment {seq})..."),
        Language::ZhHans => format!("手表忙碌中（片段 {seq}）..."),
        Language::ZhHant => format!("手錶忙碌中（片段 {seq}）..."),
    }
}

pub fn fmt_checking_next_batch(synced: usize) -> String {
    match current_language() {
        Language::En => format!("Checking next batch ({synced} synced)..."),
        Language::ZhHans => format!("正在检查下一批（已同步 {synced} 段）..."),
        Language::ZhHant => format!("正在檢查下一批（已同步 {synced} 段）..."),
    }
}

pub fn fmt_downloading(seq: u64) -> String {
    match current_language() {
        Language::En => format!("Downloading segment #{seq}..."),
        Language::ZhHans => format!("正在下载片段 #{seq}..."),
        Language::ZhHant => format!("正在下載片段 #{seq}..."),
    }
}

pub fn fmt_saving(name: &str) -> String {
    match current_language() {
        Language::En => format!("Saving {name}..."),
        Language::ZhHans => format!("正在保存 {name}..."),
        Language::ZhHant => format!("正在儲存 {name}..."),
    }
}

pub fn fmt_exported(name: &str, written: u64) -> String {
    match current_language() {
        Language::En => format!("Exported {name} ({written} B)"),
        Language::ZhHans => format!("已导出 {name} ({written} B)"),
        Language::ZhHant => format!("已匯出 {name} ({written} B)"),
    }
}

pub fn fmt_stitch_failed(err: &str) -> String {
    match current_language() {
        Language::En => format!("Stitch failed: {err}"),
        Language::ZhHans => format!("拼接失败: {err}"),
        Language::ZhHant => format!("拼接失敗: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_locale_handles_astrobox_languages() {
        assert_eq!(Language::parse_locale("en"), Some(Language::En));
        assert_eq!(Language::parse_locale("en-US"), Some(Language::En));
        assert_eq!(Language::parse_locale("zh-CN"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh_CN"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh-Hans"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh-TW"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh_HK"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh-Hant"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale(""), None);
        assert_eq!(Language::parse_locale("ja-JP"), None);
    }

    #[test]
    fn strings_switch_across_languages() {
        assert_eq!(strings_for(Language::En).app_title, "Daily Record");
        assert_eq!(strings_for(Language::ZhHans).app_title, "全天候记");
        assert_eq!(strings_for(Language::ZhHant).app_title, "全天候記");
    }
}
