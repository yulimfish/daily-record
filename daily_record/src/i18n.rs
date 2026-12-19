//! Watch UI internationalization (English, Simplified Chinese, Traditional Chinese).
//!
//! When the `i18n` feature is enabled (default), UI strings follow the system
//! language configuration read from Canopus `system->get_property`
//! (`persist.locale`, `ro.system.language`, `persist.sys.locale`).

use core::sync::atomic::{AtomicU8, Ordering};

/// Supported Watch UI languages.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    En = 0,
    ZhHans = 1,
    ZhHant = 2,
}

static CURRENT_LANG: AtomicU8 = AtomicU8::new(Language::En as u8);

impl Language {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ZhHans,
            2 => Self::ZhHant,
            _ => Self::En,
        }
    }

    /// Parses common Vela / Android / POSIX locale strings such as
    /// `zh-CN`, `zh_CN`, `zh-Hans`, `zh-TW`, `zh_TW`, `zh-HK`, `zh-Hant`, `en-US`.
    pub fn parse_locale(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut buf = [0u8; 32];
        let mut len = 0usize;
        for &b in trimmed.as_bytes() {
            if len >= buf.len() {
                break;
            }
            buf[len] = match b {
                b'A'..=b'Z' => b + 32,
                b'_' => b'-',
                _ => b,
            };
            len += 1;
        }
        let norm = core::str::from_utf8(&buf[..len]).ok()?;
        if norm.starts_with("en") {
            return Some(Self::En);
        }
        if norm.starts_with("zh") || norm == "cn" || norm == "tw" || norm == "hk" {
            if norm.contains("hant")
                || norm.contains("-tw")
                || norm.contains("-hk")
                || norm.contains("-mo")
                || norm.contains("-rtw")
                || norm.contains("-rhk")
                || norm == "tw"
                || norm == "hk"
            {
                return Some(Self::ZhHant);
            }
            return Some(Self::ZhHans);
        }
        None
    }
}

/// Returns the active UI language (`En` when `i18n` feature is disabled).
pub fn current_language() -> Language {
    if cfg!(feature = "i18n") {
        Language::from_u8(CURRENT_LANG.load(Ordering::Acquire))
    } else {
        Language::En
    }
}

/// Overrides the active UI language (used by system detection and unit tests).
pub fn set_language(lang: Language) {
    let effective = if cfg!(feature = "i18n") {
        lang
    } else {
        Language::En
    };
    CURRENT_LANG.store(effective as u8, Ordering::Release);
}

/// Detects the system language via `ctx->system->get_property` and updates `CURRENT_LANG`.
/// Returns `true` if the active language changed.
#[cfg(feature = "device")]
pub fn sync_system_language(ctx: *const canopus_abi::CanopusContext) -> bool {
    if !cfg!(feature = "i18n") || ctx.is_null() {
        return false;
    }
    let prev = current_language();
    // Q66CN firmware defaults to Simplified Chinese when persist.locale is unset.
    let detected = unsafe { read_system_language(ctx) }.unwrap_or(Language::ZhHans);
    set_language(detected);
    detected != prev
}

#[cfg(feature = "device")]
unsafe fn read_system_language(ctx: *const canopus_abi::CanopusContext) -> Option<Language> {
    if !unsafe { canopus_runtime::services_has(ctx.cast(), canopus_abi::SVC_SYSTEM, 1) } {
        return None;
    }
    let sys = unsafe { (*ctx).system };
    if sys.is_null() {
        return None;
    }
    let get_prop = unsafe { (*sys).get_property };
    let keys = [
        c"persist.locale",
        c"persist.selected_local",
        c"ro.system.language",
        c"persist.sys.locale",
        c"ro.system.region",
        c"persist.miwear_companion_region",
    ];
    let mut buf = [0u8; 32];
    for key in keys {
        buf.fill(0);
        let rc = unsafe { get_prop(ctx.cast(), key.as_ptr(), buf.as_mut_ptr().cast(), buf.len() as u32) };
        if rc > 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(val) = core::str::from_utf8(&buf[..end]) {
                if let Some(lang) = Language::parse_locale(val) {
                    return Some(lang);
                }
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
pub struct Strings {
    pub app_title: &'static str,
    pub banner_title: &'static str,
    pub recovery_tail: &'static str,
    pub recovery_closed: &'static str,
    pub recovery_error: &'static str,
    pub recovery_default: &'static str,
    pub state_prefix: &'static str,
    pub state_idle: &'static str,
    pub state_starting: &'static str,
    pub state_recording: &'static str,
    pub state_saving: &'static str,
    pub state_error: &'static str,
    pub state_space_full: &'static str,
    pub state_recovered: &'static str,
    pub state_mic_error: &'static str,
    pub seg_unit: &'static str,
    pub time_missing: &'static str,
    pub space_low_prefix: &'static str,
    pub space_free_prefix: &'static str,
    pub space_unknown: &'static str,
    pub sleep_awake: &'static str,
    pub sleep_paused: &'static str,
    pub export_idle: &'static str,
    pub export_consent: &'static str,
    pub export_sending: &'static str,
    pub export_verified: &'static str,
    pub export_denied: &'static str,
    pub pending_suffix: &'static str,
    pub btn_stop: &'static str,
    pub btn_saving: &'static str,
    pub btn_restart: &'static str,
    pub btn_record: &'static str,
    pub toggle_export_on: &'static str,
    pub toggle_export_off: &'static str,
    pub toggle_sleep_on: &'static str,
    pub toggle_sleep_off: &'static str,
    pub toggle_autofree_on: &'static str,
    pub toggle_autofree_off: &'static str,
    pub switch_export_title: &'static str,
    pub switch_export_sub: &'static str,
    pub switch_sleep_title: &'static str,
    pub switch_sleep_sub: &'static str,
    pub switch_autofree_title: &'static str,
    pub switch_autofree_sub: &'static str,
    pub jump_sync_title: &'static str,
    pub jump_sync_sub: &'static str,
    pub jump_advanced_title: &'static str,
    pub jump_advanced_sub: &'static str,
    pub jump_about_title: &'static str,
    pub jump_about_sub: &'static str,
    pub jump_segments_title: &'static str,
    pub jump_segments_sub: &'static str,
    pub segments_empty: &'static str,
    pub del_dialog_title: &'static str,
    pub del_dialog_msg_prefix: &'static str,
    pub del_dialog_msg_suffix: &'static str,
    pub quality_title: &'static str,
    pub quality_high: &'static str,
    pub quality_std: &'static str,
    pub quality_long: &'static str,
    pub quality_long16: &'static str,
    pub quality_left_prefix: &'static str,
    pub dur_sec_unit: &'static str,
    pub dur_min_unit: &'static str,
    pub ota_reserve_title: &'static str,
    pub ota_reserve_prefix: &'static str,
    pub about_version_title: &'static str,
    pub about_author_title: &'static str,
    pub about_build_title: &'static str,
    pub about_canopus_sub: &'static str,
}

const EN: Strings = Strings {
    app_title: "Daily Record",
    banner_title: "All-Day Record",
    recovery_tail: "Recovered tail",
    recovery_closed: "Session closed",
    recovery_error: "Recovery error",
    recovery_default: "Q66CN 16kHz",
    state_prefix: "State: ",
    state_idle: "Idle",
    state_starting: "Starting",
    state_recording: "Recording",
    state_saving: "Saving",
    state_error: "Error",
    state_space_full: "Storage full",
    state_recovered: "Recovered",
    state_mic_error: "Mic error",
    seg_unit: "seg",
    time_missing: "Time missing",
    space_low_prefix: "Low: ",
    space_free_prefix: "Free: ",
    space_unknown: "Free: --",
    sleep_awake: "Awake",
    sleep_paused: "SleepPause",
    export_idle: "Idle",
    export_consent: "Consent?",
    export_sending: "Sending",
    export_verified: "Verified",
    export_denied: "Denied",
    pending_suffix: "w",
    btn_stop: "Stop",
    btn_saving: "Saving...",
    btn_restart: "Restart needed",
    btn_record: "Record",
    toggle_export_on: "Export: ON",
    toggle_export_off: "Export: OFF",
    toggle_sleep_on: "Sleep[Exp]: ON",
    toggle_sleep_off: "Sleep[Exp]: OFF",
    toggle_autofree_on: "AutoFree: ON",
    toggle_autofree_off: "AutoFree: OFF",
    switch_export_title: "Export",
    switch_export_sub: "Phone sync",
    switch_sleep_title: "Sleep [Exp]",
    switch_sleep_sub: "Pause in sleep",
    switch_autofree_title: "AutoFree",
    switch_autofree_sub: "Reclaim synced",
    jump_sync_title: "Sync",
    jump_sync_sub: "Export",
    jump_advanced_title: "Advanced",
    jump_advanced_sub: "Mic & OTA",
    jump_about_title: "About",
    jump_about_sub: "v0.1.0",
    jump_segments_title: "Segments",
    jump_segments_sub: "Select & delete",
    segments_empty: "No segments",
    del_dialog_title: "Delete",
    del_dialog_msg_prefix: "Delete\n",
    del_dialog_msg_suffix: " item(s)?",
    quality_title: "Quality",
    quality_high: "High 16kHz",
    quality_std: "Standard 8kHz",
    quality_long: "Long 8kHz",
    quality_long16: "Long 16kHz",
    quality_left_prefix: "Est. ",
    dur_sec_unit: "s",
    dur_min_unit: "m",
    ota_reserve_title: "OTA Reserve",
    ota_reserve_prefix: "Keep ",
    about_version_title: "Version",
    about_author_title: "Author",
    about_build_title: "Build Time",
    about_canopus_sub: "Native module",
};

const ZH_HANS: Strings = Strings {
    app_title: "全天候记",
    banner_title: "全天候录音",
    recovery_tail: "已恢复尾段",
    recovery_closed: "会话已关闭",
    recovery_error: "恢复异常",
    recovery_default: "Q66CN 16kHz",
    state_prefix: "状态: ",
    state_idle: "空闲",
    state_starting: "启动中",
    state_recording: "录音中",
    state_saving: "保存中",
    state_error: "错误",
    state_space_full: "存储已满",
    state_recovered: "已恢复",
    state_mic_error: "麦克风异常",
    seg_unit: "段",
    time_missing: "时间缺失",
    space_low_prefix: "空间低: ",
    space_free_prefix: "可用: ",
    space_unknown: "可用: --",
    sleep_awake: "清醒",
    sleep_paused: "睡眠暂停",
    export_idle: "未导出",
    export_consent: "待授权",
    export_sending: "传输中",
    export_verified: "已校验",
    export_denied: "已拒绝",
    pending_suffix: "待传",
    btn_stop: "停止",
    btn_saving: "保存中...",
    btn_restart: "请重启",
    btn_record: "开始录音",
    toggle_export_on: "导出: 开",
    toggle_export_off: "导出: 关",
    toggle_sleep_on: "睡眠[实验]: 开",
    toggle_sleep_off: "睡眠[实验]: 关",
    toggle_autofree_on: "自动释放: 开",
    toggle_autofree_off: "自动释放: 关",
    switch_export_title: "导出",
    switch_export_sub: "允许同步到手机",
    switch_sleep_title: "睡眠 [实验]",
    switch_sleep_sub: "入睡自动暂停",
    switch_autofree_title: "自动释放",
    switch_autofree_sub: "同步后删除原件",
    jump_sync_title: "同步设置",
    jump_sync_sub: "导出与释放",
    jump_advanced_title: "高级功能",
    jump_advanced_sub: "音质与预留",
    jump_about_title: "关于",
    jump_about_sub: "版本 0.1.0",
    jump_segments_title: "录音片段",
    jump_segments_sub: "勾选删除",
    segments_empty: "暂无录音片段",
    del_dialog_title: "确认删除",
    del_dialog_msg_prefix: "确定删除已选的\n",
    del_dialog_msg_suffix: " 个片段？",
    quality_title: "录音质量",
    quality_high: "高音质 16kHz",
    quality_std: "标准 8kHz",
    quality_long: "超长 8kHz",
    quality_long16: "超长 16kHz",
    quality_left_prefix: "可录 ",
    dur_sec_unit: "秒",
    dur_min_unit: "分",
    ota_reserve_title: "固件更新预留",
    ota_reserve_prefix: "预留 ",
    about_version_title: "版本号",
    about_author_title: "作者",
    about_build_title: "编译时间",
    about_canopus_sub: "基于 Canopus 构建",
};

const ZH_HANT: Strings = Strings {
    app_title: "全天候記",
    banner_title: "全天候錄音",
    recovery_tail: "已恢復尾段",
    recovery_closed: "會話已關閉",
    recovery_error: "恢復異常",
    recovery_default: "Q66CN 16kHz",
    state_prefix: "狀態: ",
    state_idle: "閒置",
    state_starting: "啟動中",
    state_recording: "錄音中",
    state_saving: "儲存中",
    state_error: "錯誤",
    state_space_full: "儲存已滿",
    state_recovered: "已恢復",
    state_mic_error: "麥克風異常",
    seg_unit: "段",
    time_missing: "時間缺失",
    space_low_prefix: "空間低: ",
    space_free_prefix: "可用: ",
    space_unknown: "可用: --",
    sleep_awake: "清醒",
    sleep_paused: "睡眠暫停",
    export_idle: "未匯出",
    export_consent: "待授權",
    export_sending: "傳輸中",
    export_verified: "已校驗",
    export_denied: "已拒絕",
    pending_suffix: "待傳",
    btn_stop: "停止",
    btn_saving: "儲存中...",
    btn_restart: "請重啟",
    btn_record: "開始錄音",
    toggle_export_on: "匯出: 開",
    toggle_export_off: "匯出: 關",
    toggle_sleep_on: "睡眠[實驗]: 開",
    toggle_sleep_off: "睡眠[實驗]: 關",
    toggle_autofree_on: "自動釋放: 開",
    toggle_autofree_off: "自動釋放: 關",
    switch_export_title: "匯出",
    switch_export_sub: "允許同步至手機",
    switch_sleep_title: "睡眠 [實驗]",
    switch_sleep_sub: "入睡自動暫停",
    switch_autofree_title: "自動釋放",
    switch_autofree_sub: "同步後刪除原件",
    jump_sync_title: "同步設定",
    jump_sync_sub: "匯出與釋放",
    jump_advanced_title: "進階功能",
    jump_advanced_sub: "音質與預留",
    jump_about_title: "關於",
    jump_about_sub: "版本 0.1.0",
    jump_segments_title: "錄音片段",
    jump_segments_sub: "勾選刪除",
    segments_empty: "暫無錄音片段",
    del_dialog_title: "確認刪除",
    del_dialog_msg_prefix: "確定刪除已選的\n",
    del_dialog_msg_suffix: " 個片段？",
    quality_title: "錄音品質",
    quality_high: "高音質 16kHz",
    quality_std: "標準 8kHz",
    quality_long: "超長 8kHz",
    quality_long16: "超長 16kHz",
    quality_left_prefix: "可錄 ",
    dur_sec_unit: "秒",
    dur_min_unit: "分",
    ota_reserve_title: "韌體更新預留",
    ota_reserve_prefix: "預留 ",
    about_version_title: "版本號",
    about_author_title: "作者",
    about_build_title: "編譯時間",
    about_canopus_sub: "基於 Canopus 構建",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_locale_handles_en_zh_hans_and_zh_hant() {
        assert_eq!(Language::parse_locale("en"), Some(Language::En));
        assert_eq!(Language::parse_locale("en_US"), Some(Language::En));
        assert_eq!(Language::parse_locale("en-GB"), Some(Language::En));

        assert_eq!(Language::parse_locale("zh"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh-CN"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh_CN"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh-Hans"), Some(Language::ZhHans));
        assert_eq!(Language::parse_locale("zh_SG"), Some(Language::ZhHans));

        assert_eq!(Language::parse_locale("zh-TW"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh_TW"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh-HK"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh-Hant"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh_Hant_TW"), Some(Language::ZhHant));
        assert_eq!(Language::parse_locale("zh-rTW"), Some(Language::ZhHant));

        assert_eq!(Language::parse_locale(""), None);
        assert_eq!(Language::parse_locale("fr-FR"), None);
    }
}
