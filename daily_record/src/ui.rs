//! Aeris UI integration for `daily_record` on Q66CN 4.100.179 (212x520 single-column).
//!
//! All LVGL / Aeris UI operations run strictly on the serialized firmware UI owner
//! thread (`page_on_create`, `page_on_resume`, `page_on_pause`, `page_on_destroy`,
//! widget callbacks, and the LVGL refresh timer).

use core::fmt::Write;
use core::sync::atomic::{AtomicU8, Ordering};

/// High-level recording state surfaced in the Watch UI.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingUiState {
    Idle = 0,
    Starting = 1,
    Recording = 2,
    Saving = 3,
    Error = 4,
    InterruptedRecovery = 5,
    RestartRequired = 6,
    SpaceFull = 7,
}

impl RecordingUiState {
    pub fn as_str(self) -> &'static str {
        let s = crate::i18n::strings();
        match self {
            Self::Idle => s.state_idle,
            Self::Starting => s.state_starting,
            Self::Recording => s.state_recording,
            Self::Saving => s.state_saving,
            Self::Error => s.state_error,
            Self::InterruptedRecovery => s.state_recovered,
            Self::RestartRequired => s.state_mic_error,
            Self::SpaceFull => s.state_space_full,
        }
    }
}

/// Sleep-pause hook state (updated by Track 2 sleep detection when integrated).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepPauseState {
    Awake = 0,
    PausedForSleep = 1,
}

impl SleepPauseState {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PausedForSleep,
            _ => Self::Awake,
        }
    }

    pub fn as_str(self) -> &'static str {
        let s = crate::i18n::strings();
        match self {
            Self::Awake => s.sleep_awake,
            Self::PausedForSleep => s.sleep_paused,
        }
    }
}

/// Export consent/status hook state (updated by Track 3 transfer when integrated).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportUiState {
    Idle = 0,
    AwaitingConsent = 1,
    Transferring = 2,
    Verified = 3,
    Denied = 4,
}

impl ExportUiState {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::AwaitingConsent,
            2 => Self::Transferring,
            3 => Self::Verified,
            4 => Self::Denied,
            _ => Self::Idle,
        }
    }

    pub fn as_str(self) -> &'static str {
        let s = crate::i18n::strings();
        match self {
            Self::Idle => s.export_idle,
            Self::AwaitingConsent => s.export_consent,
            Self::Transferring => s.export_sending,
            Self::Verified => s.export_verified,
            Self::Denied => s.export_denied,
        }
    }
}

/// Snapshot of all Watch UI fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiSnapshot {
    pub recording: RecordingUiState,
    pub sleep_pause: SleepPauseState,
    pub export: ExportUiState,
    pub duration_secs: u32,
    pub segment_count: u32,
    pub free_kb: Option<u64>,
    pub low_space: bool,
    pub time_missing: bool,
    pub startup_recovery: u32,
}

// UI-visible transition phase: 0 = none, 1 = Starting, 3 = Saving, 4 = Error, 5 = SpaceFull.
static UI_PHASE: AtomicU8 = AtomicU8::new(0);
static SLEEP_PAUSED: AtomicU8 = AtomicU8::new(0);
static EXPORT_STATE: AtomicU8 = AtomicU8::new(0);

/// Hook for sleep detection: marks whether recording is paused for sleep.
pub fn set_sleep_paused(paused: bool) {
    SLEEP_PAUSED.store(u8::from(paused), Ordering::Release);
}

pub fn sleep_paused() -> bool {
    SLEEP_PAUSED.load(Ordering::Acquire) != 0
}

/// Hook for transfer/export consent & status.
pub fn set_export_state(state: ExportUiState) {
    EXPORT_STATE.store(state as u8, Ordering::Release);
}

pub fn export_state() -> ExportUiState {
    ExportUiState::from_u8(EXPORT_STATE.load(Ordering::Acquire))
}

pub(crate) fn set_ui_phase(phase: u8) {
    UI_PHASE.store(phase, Ordering::Release);
}

/// Derives the current `RecordingUiState` from pipeline + lifecycle + transition phase.
pub const fn derive_recording_state(
    running: bool,
    startup_recovery: u32,
    ui_phase: u8,
) -> RecordingUiState {
    match ui_phase {
        1 => RecordingUiState::Starting,
        3 => RecordingUiState::Saving,
        4 => RecordingUiState::Error,
        5 => RecordingUiState::SpaceFull,
        _ if running => RecordingUiState::Recording,
        _ if startup_recovery == 3 => RecordingUiState::Error,
        _ if startup_recovery != 0 => RecordingUiState::InterruptedRecovery,
        _ => RecordingUiState::Idle,
    }
}

/// Collects a thread-safe snapshot of recording, storage, sleep, and export status.
pub fn snapshot() -> UiSnapshot {
    let st = crate::pipeline_status();
    let active = crate::has_active_recording();
    let rec_code = crate::startup_recovery_code();
    let phase = UI_PHASE.load(Ordering::Acquire);
    let recording = if crate::mic::release_unconfirmed() {
        RecordingUiState::RestartRequired
    } else {
        derive_recording_state(active, rec_code, phase)
    };

    let frames = st.written_frames;
    let duration_secs = (frames / u64::from(crate::active_sample_rate_hz().max(1))) as u32;
    let segment_count = st.segment_count;

    let space = crate::fs_space::SpaceQuery::query_data_space(&crate::fs_space::Q66cn179SpaceQuery::new());
    let (free_kb, low_space) = match space {
        Some(rep) => (
            Some(rep.avail_bytes / 1024),
            rep.is_low_space(crate::current_reserve_bytes(Some(rep)), 0),
        ),
        None => (None, false),
    };

    UiSnapshot {
        recording,
        sleep_pause: SleepPauseState::from_u8(SLEEP_PAUSED.load(Ordering::Acquire)),
        export: export_state(),
        duration_secs,
        segment_count,
        free_kb,
        low_space,
        time_missing: crate::capture_pipeline::time_missing(),
        startup_recovery: rec_code,
    }
}

struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> BufWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn finish_cstr(self) -> &'a str {
        let end = self.pos.min(self.buf.len().saturating_sub(1));
        if !self.buf.is_empty() {
            self.buf[end] = 0;
        }
        core::str::from_utf8(&self.buf[..end]).unwrap_or("")
    }
}

impl Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let avail = self.buf.len().saturating_sub(1).saturating_sub(self.pos);
        let bytes = s.as_bytes();
        let mut n = bytes.len().min(avail);
        while n > 0 && !s.is_char_boundary(n) {
            n -= 1;
        }
        self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
        self.pos += n;
        Ok(())
    }
}

pub fn format_state_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let _ = write!(w, "{}{}", crate::i18n::strings().state_prefix, snap.recording.as_str());
    w.finish_cstr()
}

pub fn format_stats_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let seg_unit = crate::i18n::strings().seg_unit;
    if snap.duration_secs >= 3600 {
        let hours = snap.duration_secs / 3600;
        let mins = (snap.duration_secs % 3600) / 60;
        let secs = snap.duration_secs % 60;
        let _ = write!(w, "{:02}:{:02}:{:02} | {} {}", hours, mins, secs, snap.segment_count, seg_unit);
    } else {
        let mins = snap.duration_secs / 60;
        let secs = snap.duration_secs % 60;
        let _ = write!(w, "{:02}:{:02}  |  {} {}", mins, secs, snap.segment_count, seg_unit);
    }
    w.finish_cstr()
}

pub fn format_space_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let s = crate::i18n::strings();
    if snap.time_missing && !snap.low_space {
        let _ = write!(w, "{}", s.time_missing);
        return w.finish_cstr();
    }
    match snap.free_kb {
        Some(kb) => {
            let mb_tenths = (kb * 10) / 1024;
            let whole = mb_tenths / 10;
            let frac = mb_tenths % 10;
            if snap.low_space {
                let _ = write!(w, "{}{}.{} MB", s.space_low_prefix, whole, frac);
            } else {
                let _ = write!(w, "{}{}.{} MB", s.space_free_prefix, whole, frac);
            }
        }
        None => {
            let _ = write!(w, "{}", s.space_unknown);
        }
    }
    w.finish_cstr()
}

pub fn format_hooks_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let _ = write!(w, "{} | {}", snap.sleep_pause.as_str(), snap.export.as_str());
    w.finish_cstr()
}

pub fn format_hooks_pending_line<'a>(
    snap: &UiSnapshot,
    pending_wavs: u32,
    buf: &'a mut [u8; 48],
) -> &'a str {
    let mut w = BufWriter::new(buf);
    if pending_wavs > 0 {
        let _ = write!(
            w,
            "{} | {} ({}{})",
            snap.sleep_pause.as_str(),
            snap.export.as_str(),
            pending_wavs,
            crate::i18n::strings().pending_suffix
        );
    } else {
        let _ = write!(w, "{} | {}", snap.sleep_pause.as_str(), snap.export.as_str());
    }
    w.finish_cstr()
}

pub const fn is_primary_button_active(recording: RecordingUiState) -> bool {
    matches!(recording, RecordingUiState::Recording | RecordingUiState::Starting)
}

pub fn primary_button_label(recording: RecordingUiState) -> &'static str {
    let s = crate::i18n::strings();
    match recording {
        RecordingUiState::Recording | RecordingUiState::Starting => s.btn_stop,
        RecordingUiState::Saving => s.btn_saving,
        RecordingUiState::RestartRequired => s.btn_restart,
        _ => s.btn_record,
    }
}

pub fn export_toggle_label(enabled: bool) -> &'static str {
    let s = crate::i18n::strings();
    if enabled {
        s.toggle_export_on
    } else {
        s.toggle_export_off
    }
}

pub fn sleep_pause_toggle_label(enabled: bool) -> &'static str {
    let s = crate::i18n::strings();
    if enabled {
        s.toggle_sleep_on
    } else {
        s.toggle_sleep_off
    }
}

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_AUTHOR: &str = "Yulimfish";
pub const WORKS_WITH_CANOPUS: &str = "Works with Canopus";
pub const BUILD_TIME: &str = match option_env!("DAILY_RECORD_BUILD_TIME") {
    Some(v) => v,
    None => "2026-12-18",
};

pub fn quality_label(quality: crate::config::RecordingQuality) -> &'static str {
    let s = crate::i18n::strings();
    match quality {
        crate::config::RecordingQuality::High16k => s.quality_high,
        crate::config::RecordingQuality::Standard8k => s.quality_std,
        crate::config::RecordingQuality::Long8k => s.quality_long,
        crate::config::RecordingQuality::Long16k => s.quality_long16,
    }
}

pub fn remaining_record_secs(
    quality: crate::config::RecordingQuality,
    net_avail_bytes: u64,
) -> u64 {
    if net_avail_bytes < crate::fs_space::STOP_THRESHOLD_BYTES {
        return 0;
    }
    let bytes_per_sec = quality.bytes_per_sec();
    if bytes_per_sec == 0 {
        return 0;
    }
    net_avail_bytes / bytes_per_sec
}

pub fn format_quality_sub<'a>(
    quality: crate::config::RecordingQuality,
    report: Option<crate::fs_space::SpaceReport>,
    buf: &'a mut [u8; 64],
) -> &'a str {
    let s = crate::i18n::strings();
    let label = quality_label(quality);
    let mut w = BufWriter::new(buf);
    match report {
        Some(rep) => {
            let net = rep.net_available(crate::current_reserve_bytes(Some(rep)), 0);
            let secs = remaining_record_secs(quality, net);
            if secs == 0 {
                let _ = write!(w, "{}\n{}0{}", label, s.quality_left_prefix, s.dur_min_unit);
            } else if secs < 60 {
                let _ = write!(
                    w,
                    "{}\n{}{}{}",
                    label, s.quality_left_prefix, secs, s.dur_sec_unit
                );
            } else if secs < 3600 {
                let mins = secs / 60;
                let _ = write!(
                    w,
                    "{}\n{}{}{}",
                    label, s.quality_left_prefix, mins, s.dur_min_unit
                );
            } else {
                let hours = secs / 3600;
                let mins = (secs % 3600) / 60;
                let _ = write!(w, "{}\n{}{}h{}m", label, s.quality_left_prefix, hours, mins);
            }
        }
        None => {
            let _ = write!(w, "{}\n{}--", label, s.quality_left_prefix);
        }
    }
    w.finish_cstr()
}

pub fn format_ota_reserve_sub<'a>(reserve_bytes: u64, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let mb_tenths = (reserve_bytes * 10) / (1024 * 1024);
    let whole = mb_tenths / 10;
    let frac = mb_tenths % 10;
    let _ = write!(
        w,
        "{}{}.{} MB",
        crate::i18n::strings().ota_reserve_prefix,
        whole,
        frac
    );
    w.finish_cstr()
}

pub fn auto_free_toggle_label(enabled: bool) -> &'static str {
    let s = crate::i18n::strings();
    if enabled {
        s.toggle_autofree_on
    } else {
        s.toggle_autofree_off
    }
}

#[cfg(feature = "device")]
mod device_ui {
    use super::*;
    use aeris_ui::device::{
        assets, cards, checkbox, dialog,
        lv::{self, Font, Obj},
        page, round_button,
        router::firmware_back,
    };
    use aeris_ui::geometry::Rect;
    use aeris_ui::header::ShrinkingTitleLayout;
    use aeris_ui::theme::Color;
    use canopus_abi::{AppEntryV1, CanopusContext, ContextV1};
    use canopus_runtime::launcher;
    use canopus_target_private::{
        firmware_page_descriptor, lvx_event_add, lvx_image_create, lvx_image_set_src,
        lvx_label_set_long_mode, lvx_label_set_text, lvx_label_set_text_align_center,
        lvx_object_add_flag, lvx_object_align, lvx_object_clear_flag, lvx_object_delete,
        lvx_object_remove_style_all, lvx_object_scroll_y, lvx_object_set_size, lvx_set_hidden,
        lvx_timer_create, lvx_timer_delete, LvxEventCallback,
    };
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    const DISPLAY_NAME_EN: &[u8] = b"Daily Record\0";
    const DISPLAY_NAME_ZH_HANS: &[u8] = "全天候记\0".as_bytes();
    const DISPLAY_NAME_ZH_HANT: &[u8] = "全天候記\0".as_bytes();
    const PAGE_SYNC: usize = 1;
    const PAGE_ADVANCED: usize = 2;
    const PAGE_ABOUT: usize = 3;
    const PAGE_SEGMENTS: usize = 4;
    const MAX_SEG_ITEMS: usize = 16;
    const PAGE_NAME: &[u8] = b"daily_record_main\0";
    const REFRESH_PERIOD_MS: u32 = 100;

    static CONTEXT: AtomicPtr<ContextV1> = AtomicPtr::new(core::ptr::null_mut());
    static APP_ID: AtomicU32 = AtomicU32::new(0);
    static APP_PUBLISHED: AtomicBool = AtomicBool::new(false);
    static ASSETS_READY: AtomicBool = AtomicBool::new(false);
    static PENDING_NAV_PAGE: AtomicU32 = AtomicU32::new(0);
    // 0 = none, 1 = open dialog, 2 = cancel dialog (keep selection), 3 = confirm delete
    static PENDING_DIALOG_ACTION: AtomicU32 = AtomicU32::new(0);
    static mut SEG_ITEMS: [crate::storage::SegmentItem; MAX_SEG_ITEMS] =
        [crate::storage::SegmentItem::empty(); MAX_SEG_ITEMS];
    static mut SEG_COUNT: usize = 0;
    static mut SEG_SELECTED: [bool; MAX_SEG_ITEMS] = [false; MAX_SEG_ITEMS];
    static mut SEG_CHECKS: [Option<checkbox::Checkbox>; MAX_SEG_ITEMS] =
        [const { None }; MAX_SEG_ITEMS];

    static mut PAGE_DESCRIPTOR: core::mem::MaybeUninit<firmware_page_descriptor> =
        core::mem::MaybeUninit::uninit();

    const HEADER_HEIGHT: i32 = 82;
    const FOOTER_HEIGHT: i32 = 86;
    const FOOTER_BTN_W: i32 = 150;
    const FOOTER_BTN_H: i32 = 78;
    const ROUND_BOTTOM_GLASS_ACCENT_NAME: &str = "round-bottom-glass-accent-v2.bin";
    const ROUND_BOTTOM_GLASS_RED_NAME: &str = "round-bottom-glass-red-v2.bin";
    const ROUND_BOTTOM_GLASS_NEUTRAL_NAME: &str = "round-bottom-glass-neutral-v2.bin";
    const ROUND_BOTTOM_GLASS_ACCENT_PACKED: &[u8] =
        include_bytes!("assets/round-bottom-glass-accent.bin.lz4");
    const REQUIRED_ASSETS: &[(&str, &[u8])] = &[
        (ROUND_BOTTOM_GLASS_ACCENT_NAME, ROUND_BOTTOM_GLASS_ACCENT_PACKED),
        (
            ROUND_BOTTOM_GLASS_NEUTRAL_NAME,
            include_bytes!("assets/round-bottom-glass-neutral.bin.lz4"),
        ),
        (
            "band11-caret-right.bin",
            include_bytes!("assets/band11-caret-right.bin.lz4"),
        ),
        (
            "band11-caret-up-down.bin",
            include_bytes!("assets/band11-caret-up-down.bin.lz4"),
        ),
        (
            "band11-switch-off.bin",
            include_bytes!("assets/band11-switch-off.bin.lz4"),
        ),
        (
            "band11-switch-on.bin",
            include_bytes!("assets/band11-switch-on.bin.lz4"),
        ),
        (
            "band11-switch-thumb.bin",
            include_bytes!("assets/band11-switch-thumb.bin.lz4"),
        ),
        (
            "checkbox-minus.bin",
            include_bytes!("assets/checkbox-minus.bin.lz4"),
        ),
        (
            "checkbox-check.bin",
            include_bytes!("assets/checkbox-check.bin.lz4"),
        ),
        (
            "round-back-edge.bin",
            include_bytes!("assets/round-back-edge.bin.lz4"),
        ),
        (
            "round-top-glass-neutral-v2.bin",
            include_bytes!("assets/round-top-glass-neutral.bin.lz4"),
        ),
    ];
    const DISABLED_BTN_COLOR: u32 = 0x2C2C2E;

    fn clock_bytes_with_fallback() -> [u8; 6] {
        // Compute HH:MM directly from clock_gettime(CLOCK_REALTIME) without calling
        // aeris_ui::device::page::clock_bytes() (whose Band 11 localtime wrapper passes
        // tv_sec by value instead of pointer).
        let mut ts = canopus_target_private::stock_timespec_t {
            tv_sec: -1,
            tv_nsec: 0,
        };
        if unsafe { canopus_target_private::canopus_fw_clock_gettime(0, &mut ts) } != 0
            || ts.tv_sec < 0
        {
            return *b"--:--\0";
        }
        let secs = (ts.tv_sec as u64).wrapping_add(8 * 3600);
        let day_secs = (secs % 86_400) as u32;
        let hour = (day_secs / 3600) as u8;
        let minute = ((day_secs % 3600) / 60) as u8;
        [
            b'0' + (hour / 10),
            b'0' + (hour % 10),
            b':',
            b'0' + (minute / 10),
            b'0' + (minute % 10),
            0,
        ]
    }

    struct CompactHeader {
        title_label: Obj,
        shrinking: ShrinkingTitleLayout,
    }

    impl CompactHeader {
        fn update_scroll(&self, scroll_y: i32) {
            if self.title_label.is_null() {
                return;
            }
            let scale = self.shrinking.scale(scroll_y, 24).min(256);
            lv::style(self.title_label, lv::TRANSFORM_SCALE_X, scale);
            lv::style(self.title_label, lv::TRANSFORM_SCALE_Y, scale);
        }
    }

    struct UiHandles {
        active: bool,
        interactive: bool,
        timer: *mut c_void,
        screen: Obj,
        footer: Obj,
        subpage_layer: Obj,
        stale_subpage: Obj,
        active_subpage: u8,
        scroll: Obj,
        header: Option<CompactHeader>,
        pending_wavs: u32,
        pending_ticks: u8,
        banner_dot: Obj,
        banner_title_label: Obj,
        recovery_label: Obj,
        recovery_code: u32,
        state_label: Obj,
        stats_label: Obj,
        space_label: Obj,
        hooks_label: Obj,
        action_btn: Obj,
        action_face: Obj,
        action_face_kind: u8,
        rec_outer: Obj,
        rec_cut: Obj,
        stop_sq: Obj,
        // Sync sub-page handles
        sync_scroll: Obj,
        sync_header: Option<CompactHeader>,
        export_switch: Option<cards::Choice>,
        autofree_switch: Option<cards::Choice>,
        // Advanced sub-page handles
        adv_scroll: Obj,
        adv_header: Option<CompactHeader>,
        sleep_switch: Option<cards::Choice>,
        quality_sub_label: Obj,
        ota_switch: Option<cards::Choice>,
        // About sub-page handles
        about_scroll: Obj,
        about_header: Option<CompactHeader>,
        // Segments sub-page handles
        seg_scroll: Obj,
        seg_header: Option<CompactHeader>,
        seg_footer: Obj,
        seg_dialog: Obj,
    }

    static mut UI: UiHandles = UiHandles {
        active: false,
        interactive: false,
        timer: core::ptr::null_mut(),
        screen: core::ptr::null_mut(),
        footer: core::ptr::null_mut(),
        subpage_layer: core::ptr::null_mut(),
        stale_subpage: core::ptr::null_mut(),
        active_subpage: 0,
        scroll: core::ptr::null_mut(),
        header: None,
        pending_wavs: 0,
        pending_ticks: 0,
        banner_dot: core::ptr::null_mut(),
        banner_title_label: core::ptr::null_mut(),
        recovery_label: core::ptr::null_mut(),
        recovery_code: 0,
        state_label: core::ptr::null_mut(),
        stats_label: core::ptr::null_mut(),
        space_label: core::ptr::null_mut(),
        hooks_label: core::ptr::null_mut(),
        action_btn: core::ptr::null_mut(),
        action_face: core::ptr::null_mut(),
        action_face_kind: 255,
        rec_outer: core::ptr::null_mut(),
        rec_cut: core::ptr::null_mut(),
        stop_sq: core::ptr::null_mut(),
        sync_scroll: core::ptr::null_mut(),
        sync_header: None,
        export_switch: None,
        autofree_switch: None,
        adv_scroll: core::ptr::null_mut(),
        adv_header: None,
        sleep_switch: None,
        quality_sub_label: core::ptr::null_mut(),
        ota_switch: None,
        about_scroll: core::ptr::null_mut(),
        about_header: None,
        seg_scroll: core::ptr::null_mut(),
        seg_header: None,
        seg_footer: core::ptr::null_mut(),
        seg_dialog: core::ptr::null_mut(),
    };

    pub fn set_context(ctx: *const ContextV1) {
        CONTEXT.store(ctx.cast_mut(), Ordering::Release);
    }

    fn page_descriptor_ptr() -> *mut firmware_page_descriptor {
        core::ptr::addr_of_mut!(PAGE_DESCRIPTOR).cast::<firmware_page_descriptor>()
    }

    pub unsafe fn install_stage(ctx: *const ContextV1, stage: u32) -> Result<(), i32> {
        set_context(ctx);
        match stage {
            1 => {
                if APP_ID.load(Ordering::Acquire) != 0 {
                    return Ok(());
                }
                let descriptor = page_descriptor_ptr();
                unsafe {
                    core::ptr::write_bytes(
                        descriptor.cast::<u8>(),
                        0,
                        core::mem::size_of::<firmware_page_descriptor>(),
                    );
                    (*descriptor).page_name = PAGE_NAME.as_ptr() as *mut c_void;
                    (*descriptor).page_id = 0;
                    (*descriptor).on_signal = page_on_signal as *const () as *mut c_void;
                    (*descriptor).on_create = page_on_create as *const () as *mut c_void;
                    (*descriptor).on_resume = page_on_resume as *const () as *mut c_void;
                    (*descriptor).on_pause = page_on_pause as *const () as *mut c_void;
                    (*descriptor).on_ui_destroy = page_on_destroy as *const () as *mut c_void;
                    firmware_back::install(descriptor, page_on_back);
                }
                crate::i18n::sync_system_language(ctx.cast());
                let display_name = match crate::i18n::current_language() {
                    crate::i18n::Language::En => DISPLAY_NAME_EN,
                    crate::i18n::Language::ZhHans => DISPLAY_NAME_ZH_HANS,
                    crate::i18n::Language::ZhHant => DISPLAY_NAME_ZH_HANT,
                };
                let pages: [*mut c_void; 1] = [descriptor.cast()];
                let entry = AppEntryV1 {
                    struct_size: core::mem::size_of::<AppEntryV1>() as u32,
                    label: display_name.as_ptr().cast(),
                    icon: core::ptr::null(),
                    pages: pages.as_ptr(),
                    page_count: 1,
                };
                let app_id = unsafe { launcher::register_app(ctx.cast(), &entry) }?;
                APP_ID.store(u32::from(app_id), Ordering::Release);
                unsafe { aeris_ui::device::set_context(ctx.cast()) };
                if ensure_all_assets() {
                    ASSETS_READY.store(true, Ordering::Release);
                }
                Ok(())
            }
            2 => {
                if APP_ID.load(Ordering::Acquire) == 0 {
                    return Err(-1);
                }
                APP_PUBLISHED.store(true, Ordering::Release);
                Ok(())
            }
            _ => Err(-22),
        }
    }

    fn update_label(label: Obj, text: &str) {
        if label.is_null() {
            return;
        }
        let mut cbuf = [0u8; 96];
        let mut n = text.len().min(cbuf.len() - 1);
        while n > 0 && !text.is_char_boundary(n) {
            n -= 1;
        }
        cbuf[..n].copy_from_slice(&text.as_bytes()[..n]);
        cbuf[n] = 0;
        unsafe { lvx_label_set_text(label, cbuf.as_ptr()) };
    }

    fn primary_btn_color(recording: RecordingUiState) -> u32 {
        if recording == RecordingUiState::RestartRequired || recording == RecordingUiState::Saving {
            DISABLED_BTN_COLOR
        } else if is_primary_button_active(recording) {
            Color::Error.resolve()
        } else {
            Color::Accent.resolve()
        }
    }

    fn recovery_text(code: u32) -> &'static str {
        let s = crate::i18n::strings();
        match code {
            1 => s.recovery_tail,
            2 => s.recovery_closed,
            3 => s.recovery_error,
            _ => s.recovery_default,
        }
    }

    fn banner_dot_color(snap: &UiSnapshot) -> u32 {
        match snap.recording {
            RecordingUiState::Error | RecordingUiState::RestartRequired => Color::Error.resolve(),
            RecordingUiState::InterruptedRecovery => Color::Warning.resolve(),
            RecordingUiState::Recording if snap.sleep_pause == SleepPauseState::PausedForSleep => {
                Color::Warning.resolve()
            }
            RecordingUiState::Recording | RecordingUiState::Starting => Color::Error.resolve(),
            _ => Color::Success.resolve(),
        }
    }

    fn primary_dot_style(obj: Obj, color: u32) {
        if !obj.is_null() {
            lv::style(obj, 28, color);
        }
    }

    unsafe fn ensure_all_assets() -> bool {
        let base_ok = assets::ensure_files(REQUIRED_ASSETS);
        let red_ok = assets::ensure_tinted_glass_asset(
            ROUND_BOTTOM_GLASS_RED_NAME,
            ROUND_BOTTOM_GLASS_ACCENT_PACKED,
            Color::Error.default_rgb(),
        );
        base_ok && red_ok
    }

    fn primary_btn_asset(recording: RecordingUiState) -> (u8, &'static str) {
        if recording == RecordingUiState::RestartRequired || recording == RecordingUiState::Saving {
            (2, ROUND_BOTTOM_GLASS_NEUTRAL_NAME)
        } else if is_primary_button_active(recording) {
            (1, ROUND_BOTTOM_GLASS_RED_NAME)
        } else {
            (0, ROUND_BOTTOM_GLASS_ACCENT_NAME)
        }
    }

    fn update_footer_button(ui: &mut UiHandles, recording: RecordingUiState) {
        let color = primary_btn_color(recording);
        let (kind, asset_name) = primary_btn_asset(recording);
        if !ui.action_face.is_null() {
            if ui.action_face_kind != kind {
                let mut path_buf = [0u8; 96];
                if unsafe { build_asset_path(asset_name, &mut path_buf) } {
                    unsafe { lvx_image_set_src(ui.action_face, path_buf.as_ptr().cast()) };
                    ui.action_face_kind = kind;
                }
            }
        } else if !ui.action_btn.is_null() {
            lv::style(ui.action_btn, 28, color);
        }
        if !ui.rec_cut.is_null() {
            lv::style(ui.rec_cut, 28, color);
        }
        let active = is_primary_button_active(recording);
        if !ui.rec_outer.is_null() {
            unsafe { lvx_set_hidden(ui.rec_outer, u32::from(active)) };
        }
        if !ui.stop_sq.is_null() {
            unsafe { lvx_set_hidden(ui.stop_sq, u32::from(!active)) };
        }
    }

    fn refresh_ui_inner(refresh_pending: bool) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.active {
            return;
        }
        if refresh_pending {
            let ctx = CONTEXT.load(Ordering::Acquire);
            ui.pending_wavs = crate::pending_wav_count(ctx);
            ui.pending_ticks = 0;
        }
        let snap = snapshot();
        let mut b1 = [0u8; 48];
        let mut b2 = [0u8; 48];
        let mut b3 = [0u8; 48];
        let mut b4 = [0u8; 48];

        primary_dot_style(ui.banner_dot, banner_dot_color(&snap));
        if ui.recovery_code != snap.startup_recovery {
            update_label(ui.recovery_label, recovery_text(snap.startup_recovery));
            ui.recovery_code = snap.startup_recovery;
        }
        update_label(ui.state_label, format_state_line(&snap, &mut b1));
        update_label(ui.stats_label, format_stats_line(&snap, &mut b2));
        update_label(ui.space_label, format_space_line(&snap, &mut b3));
        update_label(
            ui.hooks_label,
            format_hooks_pending_line(&snap, ui.pending_wavs, &mut b4),
        );

        update_footer_button(ui, snap.recording);

        if let Some(ref mut sw) = ui.export_switch {
            sw.set_selected(crate::is_export_enabled());
        }
        if let Some(ref mut sw) = ui.sleep_switch {
            sw.set_selected(crate::is_sleep_pause_enabled());
        }
        if let Some(ref mut sw) = ui.autofree_switch {
            sw.set_selected(crate::is_auto_free_enabled());
        }
        if let Some(ref mut sw) = ui.ota_switch {
            sw.set_selected(crate::is_ota_reserve_enabled());
        }
        if !ui.quality_sub_label.is_null() {
            let report = crate::fs_space::SpaceQuery::query_data_space(
                &crate::fs_space::Q66cn179SpaceQuery::new(),
            );
            let mut q_buf = [0u8; 64];
            let q_sub = format_quality_sub(crate::recording_quality(), report, &mut q_buf);
            update_label(ui.quality_sub_label, q_sub);
        }
    }

    fn refresh_ui() {
        refresh_ui_inner(true);
    }

    fn clear_subpage_handles(ui: &mut UiHandles) {
        ui.sync_scroll = core::ptr::null_mut();
        ui.sync_header = None;
        ui.export_switch = None;
        ui.autofree_switch = None;
        ui.adv_scroll = core::ptr::null_mut();
        ui.adv_header = None;
        ui.sleep_switch = None;
        ui.quality_sub_label = core::ptr::null_mut();
        ui.ota_switch = None;
        ui.about_scroll = core::ptr::null_mut();
        ui.about_header = None;
        ui.seg_scroll = core::ptr::null_mut();
        ui.seg_header = None;
        ui.seg_footer = core::ptr::null_mut();
        ui.seg_dialog = core::ptr::null_mut();
        unsafe {
            for slot in (*core::ptr::addr_of_mut!(SEG_CHECKS)).iter_mut() {
                *slot = None;
            }
        }
    }

    fn clear_segment_selection() {
        unsafe {
            SEG_COUNT = 0;
            *core::ptr::addr_of_mut!(SEG_SELECTED) = [false; MAX_SEG_ITEMS];
            for slot in (*core::ptr::addr_of_mut!(SEG_CHECKS)).iter_mut() {
                *slot = None;
            }
        }
    }

    fn selected_segment_count() -> usize {
        unsafe {
            let count = SEG_COUNT.min(MAX_SEG_ITEMS);
            SEG_SELECTED[..count].iter().filter(|&&v| v).count()
        }
    }

    unsafe fn update_seg_footer(ui: &UiHandles) {
        if !ui.seg_footer.is_null() {
            let has_sel = selected_segment_count() > 0;
            lvx_set_hidden(ui.seg_footer, u32::from(!has_sel));
        }
    }

    extern "C" fn refresh_timer(_timer: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.stale_subpage.is_null() {
            let stale = ui.stale_subpage;
            ui.stale_subpage = core::ptr::null_mut();
            unsafe {
                aeris_ui::device::anim::stop();
                lvx_object_delete(stale);
            }
        }
        let dlg_action = PENDING_DIALOG_ACTION.swap(0, Ordering::AcqRel);
        if dlg_action != 0 && ui.active && ui.active_subpage == PAGE_SEGMENTS as u8 {
            unsafe {
                match dlg_action {
                    1 => open_seg_delete_dialog(),
                    2 => close_seg_delete_dialog(), // Keep selection intact!
                    3 => confirm_seg_delete_and_refresh(),
                    _ => {}
                }
            }
            return;
        }
        let nav = PENDING_NAV_PAGE.swap(0, Ordering::AcqRel);
        if nav != 0 {
            unsafe { open_subpage(nav as usize) };
            return;
        }
        if ui.active && ui.interactive && ui.active_subpage == 0 {
            ui.pending_ticks = ui.pending_ticks.wrapping_add(1);
            let rescan = ui.pending_ticks >= 10;
            refresh_ui_inner(rescan);
        }
    }

    #[inline(never)]
    unsafe fn open_subpage(page_id: usize) {
        PENDING_NAV_PAGE.store(0, Ordering::Release);
        let ui = &mut *core::ptr::addr_of_mut!(UI);
        if !ui.active || ui.screen.is_null() || ui.active_subpage != 0 {
            return;
        }
        aeris_ui::device::anim::settle();
        if !ui.stale_subpage.is_null() {
            let stale = ui.stale_subpage;
            ui.stale_subpage = core::ptr::null_mut();
            lvx_object_delete(stale);
        }
        let viewport = aeris_ui::device::display_profile().viewport;
        let bounds = viewport.bounds();
        let layer = lv::background(ui.screen, bounds.w, bounds.h, Color::Background.resolve(), 0);
        if layer.is_null() {
            return;
        }
        style_box(layer, bounds.w, bounds.h, Color::Background.resolve(), 255, 0);
        lvx_object_align(layer, 1, 0, 0);
        lvx_object_clear_flag(layer, lv::SCROLLABLE);

        let rc = match page_id {
            PAGE_SYNC => create_sync_page(layer),
            PAGE_ADVANCED => create_advanced_page(layer),
            PAGE_ABOUT => create_about_page(layer),
            PAGE_SEGMENTS => create_segments_page(layer),
            _ => -1,
        };
        if rc != 0 {
            lvx_object_delete(layer);
            clear_subpage_handles(ui);
            return;
        }
        if !ui.scroll.is_null() {
            lvx_set_hidden(ui.scroll, 1);
        }
        if !ui.footer.is_null() {
            lvx_set_hidden(ui.footer, 1);
        }
        ui.subpage_layer = layer;
        ui.active_subpage = page_id as u8;
    }

    extern "C" fn on_open_sync(_event: *mut c_void) {
        PENDING_NAV_PAGE.store(PAGE_SYNC as u32, Ordering::Release);
    }

    extern "C" fn on_open_advanced(_event: *mut c_void) {
        PENDING_NAV_PAGE.store(PAGE_ADVANCED as u32, Ordering::Release);
    }

    extern "C" fn on_open_about(_event: *mut c_void) {
        PENDING_NAV_PAGE.store(PAGE_ABOUT as u32, Ordering::Release);
    }

    extern "C" fn on_open_segments(_event: *mut c_void) {
        PENDING_NAV_PAGE.store(PAGE_SEGMENTS as u32, Ordering::Release);
    }

    extern "C" fn page_on_back(
        _page: *mut firmware_page_descriptor,
        payload: *const u8,
    ) -> i32 {
        if !unsafe { firmware_back::completed(payload) } {
            return 0;
        }
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if ui.active && ui.active_subpage == PAGE_SEGMENTS as u8 && !ui.seg_dialog.is_null() {
            // Back inside delete confirmation dialog: close dialog ONLY, keep selections!
            PENDING_DIALOG_ACTION.store(0, Ordering::Release);
            unsafe { close_seg_delete_dialog() };
            return 1;
        }
        if ui.active && ui.active_subpage != 0 {
            PENDING_NAV_PAGE.store(0, Ordering::Release);
            PENDING_DIALOG_ACTION.store(0, Ordering::Release);
            unsafe { aeris_ui::device::anim::settle() };
            let was_segments = ui.active_subpage == PAGE_SEGMENTS as u8;
            let layer = ui.subpage_layer;
            ui.subpage_layer = core::ptr::null_mut();
            ui.active_subpage = 0;
            clear_subpage_handles(ui);
            if was_segments {
                clear_segment_selection();
            }
            if !layer.is_null() {
                unsafe { lvx_set_hidden(layer, 1) };
                ui.stale_subpage = layer;
            }
            if !ui.scroll.is_null() {
                unsafe { lvx_set_hidden(ui.scroll, 0) };
            }
            if !ui.footer.is_null() {
                unsafe { lvx_set_hidden(ui.footer, 0) };
            }
            refresh_ui_inner(false);
            // Return 1 so Band 11 firmware consumes the back gesture locally
            // (popping the sub-page back to Home without closing the app).
            return 1;
        }
        // On Home: return 0 so Band 11 firmware plays the stock slide-out
        // transition and exits Daily Record back to the Watch Launcher.
        0
    }

    extern "C" fn on_toggle_click(_event: *mut c_void) {
        if crate::mic::release_unconfirmed() {
            refresh_ui_inner(false);
            return;
        }
        let ctx = CONTEXT.load(Ordering::Acquire);
        if crate::has_active_recording() {
            set_ui_phase(3);
            refresh_ui_inner(false);
            match crate::stop_recording() {
                Ok(()) => set_ui_phase(0),
                Err(_) => set_ui_phase(4),
            }
        } else {
            set_ui_phase(1);
            refresh_ui_inner(false);
            let session_id = crate::next_session_id(ctx);
            match crate::start_recording(ctx, session_id) {
                Ok(()) => set_ui_phase(0),
                Err(crate::capture_pipeline::PipelineError::OutOfSpace) => set_ui_phase(5),
                Err(_) => set_ui_phase(4),
            }
        }
        refresh_ui();
    }

    extern "C" fn on_export_toggle_click(_event: *mut c_void) {
        let next = !crate::is_export_enabled();
        crate::set_export_enabled(next);
        refresh_ui_inner(false);
    }

    extern "C" fn on_sleep_toggle_click(_event: *mut c_void) {
        let ctx = CONTEXT.load(Ordering::Acquire);
        let next = !crate::is_sleep_pause_enabled();
        crate::set_sleep_pause_enabled(ctx, next);
        refresh_ui_inner(false);
    }

    extern "C" fn on_autofree_toggle_click(_event: *mut c_void) {
        let ctx = CONTEXT.load(Ordering::Acquire);
        let next = !crate::is_auto_free_enabled();
        crate::set_auto_free_enabled(ctx, next);
        refresh_ui_inner(false);
    }

    extern "C" fn on_quality_click(_event: *mut c_void) {
        let ctx = CONTEXT.load(Ordering::Acquire);
        let next = crate::recording_quality().toggle();
        crate::set_recording_quality(ctx, next);
        refresh_ui_inner(false);
    }

    extern "C" fn on_ota_reserve_toggle_click(_event: *mut c_void) {
        let ctx = CONTEXT.load(Ordering::Acquire);
        let next = !crate::is_ota_reserve_enabled();
        crate::set_ota_reserve_enabled(ctx, next);
        refresh_ui_inner(false);
    }

    unsafe fn create_compact_header(
        screen: Obj,
        viewport: aeris_ui::geometry::Viewport,
        title: &str,
    ) -> Option<CompactHeader> {
        let bounds = viewport.bounds();
        let root = lv::background(screen, bounds.w, HEADER_HEIGHT, Color::Background.resolve(), 0);
        if root.is_null() {
            return None;
        }
        unsafe {
            style_box(root, bounds.w, HEADER_HEIGHT, Color::Background.resolve(), 248, 0);
            lvx_object_align(root, 1, 0, 0);
            lvx_object_clear_flag(root, lv::CLICKABLE | lv::SCROLLABLE);
        }
        // Band 11 curved ArcClock matching AerisUI.ArcClock geometry.
        let face = lv::background(root, 90, 36, 0, 0);
        let time = clock_bytes_with_fallback();
        if !face.is_null() {
            unsafe {
                style_box(face, 90, 36, 0, 0, 0);
                lvx_object_align(face, 1, (bounds.w - 90) / 2, 2);
                lvx_object_clear_flag(face, lv::CLICKABLE | lv::SCROLLABLE);
            }
            for (digit, x, y, angle) in [
                (time[0], 6, 6, -150i32),
                (time[1], 22, 3, -70),
                (time[2], 36, 2, 0),
                (time[3], 48, 3, 70),
                (time[4], 64, 6, 150),
            ] {
                let glyph = unsafe {
                    lv::label(
                        face,
                        &[digit, 0],
                        x,
                        y,
                        22,
                        28,
                        Color::PrimaryText.resolve(),
                        Font::Small24,
                    )
                };
                if !glyph.is_null() {
                    lv::style(glyph, lv::TRANSFORM_PIVOT_X, 11);
                    lv::style(glyph, lv::TRANSFORM_PIVOT_Y, 14);
                    lv::style(glyph, 110, angle as u32); // LV_STYLE_TRANSFORM_ROTATION = 110
                }
            }
        }
        let shrinking = ShrinkingTitleLayout::new(viewport);
        let title_w = bounds.w - 8;
        let title_label = unsafe {
            cards::text_font(
                root,
                title,
                4,
                36,
                title_w,
                34,
                Color::PrimaryText.resolve(),
                Font::Medium24,
                24,
            )
        };
        if !title_label.is_null() {
            unsafe {
                lvx_label_set_text_align_center(title_label);
                lvx_label_set_long_mode(title_label, 1);
            }
            lv::style(title_label, lv::TRANSFORM_PIVOT_X, (title_w / 2) as u32);
            lv::style(title_label, lv::TRANSFORM_PIVOT_Y, 0);
        }
        Some(CompactHeader {
            title_label,
            shrinking,
        })
    }

    unsafe fn aeris_card_in(parent: Obj, area: Rect, viewport: aeris_ui::geometry::Viewport) -> Obj {
        let radius = aeris_ui::card::CardSpacing::for_viewport(viewport).radius;
        let card = unsafe { lv::background(parent, area.w, area.h, 0x1C1C1E, radius) };
        if !card.is_null() {
            unsafe {
                style_box(card, area.w, area.h, 0x1C1C1E, 255, radius);
                lvx_object_align(card, 1, area.x, area.y);
                lvx_object_clear_flag(card, lv::SCROLLABLE);
            }
        }
        card
    }

    unsafe fn build_asset_path(name: &str, out: &mut [u8; 96]) -> bool {
        let ctx = CONTEXT.load(Ordering::Acquire);
        let module_id: &[u8] = if !ctx.is_null() {
            let raw_mid = unsafe { (*ctx.cast::<CanopusContext>()).module_id };
            if !raw_mid.is_null() {
                unsafe { core::ffi::CStr::from_ptr(raw_mid).to_bytes() }
            } else {
                b"daily_record"
            }
        } else {
            b"daily_record"
        };
        const MODULE_DATA_PREFIX: &[u8] = b"/data/canopus/m.";
        let mid_end = MODULE_DATA_PREFIX.len() + module_id.len();
        let path_len = mid_end + 1 + name.len();
        if path_len >= out.len() {
            return false;
        }
        out[..MODULE_DATA_PREFIX.len()].copy_from_slice(MODULE_DATA_PREFIX);
        out[MODULE_DATA_PREFIX.len()..mid_end].copy_from_slice(module_id);
        out[mid_end] = b'/';
        out[mid_end + 1..path_len].copy_from_slice(name.as_bytes());
        out[path_len] = 0;
        true
    }

    /// Official AerisUI Band 11 Jump Card (`cards::jump_card_in`).
    unsafe fn create_jump_card(
        parent: Obj,
        x: i32,
        y: i32,
        width: i32,
        title: &str,
        subtitle: &str,
        indicator: cards::JumpIndicator,
        cb: LvxEventCallback,
    ) -> (i32, Obj) {
        let options = cards::JumpCardOptions {
            card: cards::CardOptions::default(),
            indicator,
        };
        let height = cards::jump_card_height(width, title, subtitle, options);
        let (card, detail) = unsafe {
            cards::jump_card_in(parent, Rect::new(x, y, width, height), title, subtitle, options)
        };
        if !card.is_null() {
            unsafe { lvx_object_add_flag(card, lv::CLICKABLE) };
            lv::bind(card, cb, 0);
        }
        (height, detail)
    }

    unsafe fn create_info_card(
        parent: Obj,
        x: i32,
        y: i32,
        width: i32,
        viewport: aeris_ui::geometry::Viewport,
        title: &str,
        subtitle: &str,
    ) -> i32 {
        unsafe { create_info_card_font(parent, x, y, width, viewport, title, subtitle, 22) }
    }

    unsafe fn create_info_card_font(
        parent: Obj,
        x: i32,
        y: i32,
        width: i32,
        viewport: aeris_ui::geometry::Viewport,
        title: &str,
        subtitle: &str,
        title_px: i32,
    ) -> i32 {
        let height = 88;
        let card = unsafe { aeris_card_in(parent, Rect::new(x, y, width, height), viewport) };
        if !card.is_null() {
            unsafe { lvx_object_clear_flag(card, lv::CLICKABLE) };
            let (title_y, sub_y) = if title_px <= 18 { (17, 46) } else { (16, 46) };
            let title_lbl = unsafe {
                cards::text_font(
                    card,
                    title,
                    8,
                    title_y,
                    width - 16,
                    26,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    title_px,
                )
            };
            if !title_lbl.is_null() {
                unsafe { lvx_label_set_text_align_center(title_lbl) };
            }
            let sub_lbl = unsafe {
                cards::text_font(
                    card,
                    subtitle,
                    8,
                    sub_y,
                    width - 16,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    18,
                )
            };
            if !sub_lbl.is_null() {
                unsafe { lvx_label_set_text_align_center(sub_lbl) };
            }
        }
        height
    }

    /// Official AerisUI Band 11 Toggle Card (`lv::card_in` + `cards::Choice::toggle_in`).
    unsafe fn create_switch_card(
        parent: Obj,
        x: i32,
        y: i32,
        width: i32,
        title: &str,
        subtitle: &str,
        enabled: bool,
        cb: LvxEventCallback,
    ) -> (i32, Option<cards::Choice>) {
        let options = cards::CardOptions::default();
        let height = cards::toggle_height(width, title, subtitle, options);
        let card = unsafe { lv::card_in(parent, Rect::new(x, y, width, height)) };
        if card.is_null() {
            return (height, None);
        }
        unsafe { lvx_object_add_flag(card, lv::CLICKABLE) };
        lv::bind(card, cb, 0);
        let choice = unsafe { cards::Choice::toggle_in(card, width, title, subtitle, enabled, options) };
        (height, Some(choice))
    }

    extern "C" fn page_on_signal(
        _page: *mut firmware_page_descriptor,
        _event: u32,
        _payload: *mut c_void,
    ) -> i32 {
        0
    }

    unsafe fn style_box(obj: Obj, w: i32, h: i32, color: u32, opa: u32, radius: u32) {
        unsafe {
            lvx_object_remove_style_all(obj);
            lvx_object_set_size(obj, w, h);
        }
        lv::style(obj, 28, color); // LV_STYLE_BG_COLOR = 28
        lv::style(obj, lv::BG_OPA, opa);
        lv::style(obj, 12, radius); // LVGL v9 LV_STYLE_RADIUS = 12
    }

    extern "C" fn on_scroll(_event: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if let (Some(header), false) = (&ui.header, ui.scroll.is_null()) {
            let scroll_y = unsafe { lvx_object_scroll_y(ui.scroll) };
            header.update_scroll(scroll_y);
        }
    }

    extern "C" fn on_scroll_sync(_event: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if let (Some(header), false) = (&ui.sync_header, ui.sync_scroll.is_null()) {
            let scroll_y = unsafe { lvx_object_scroll_y(ui.sync_scroll) };
            header.update_scroll(scroll_y);
        }
    }

    extern "C" fn on_scroll_adv(_event: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if let (Some(header), false) = (&ui.adv_header, ui.adv_scroll.is_null()) {
            let scroll_y = unsafe { lvx_object_scroll_y(ui.adv_scroll) };
            header.update_scroll(scroll_y);
        }
    }

    extern "C" fn on_scroll_about(_event: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if let (Some(header), false) = (&ui.about_header, ui.about_scroll.is_null()) {
            let scroll_y = unsafe { lvx_object_scroll_y(ui.about_scroll) };
            header.update_scroll(scroll_y);
        }
    }

    extern "C" fn on_scroll_segments(_event: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if let (Some(header), false) = (&ui.seg_header, ui.seg_scroll.is_null()) {
            let scroll_y = unsafe { lvx_object_scroll_y(ui.seg_scroll) };
            header.update_scroll(scroll_y);
        }
    }

    extern "C" fn on_seg_checkbox_click(event: *mut c_void) {
        if event.is_null() {
            return;
        }
        let idx = unsafe { canopus_target_private::lvx_event_get_user_data(event) as usize };
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.active || ui.active_subpage != PAGE_SEGMENTS as u8 || !ui.seg_dialog.is_null() {
            return;
        }
        unsafe {
            if idx >= SEG_COUNT.min(MAX_SEG_ITEMS) {
                return;
            }
            let next = !SEG_SELECTED[idx];
            SEG_SELECTED[idx] = next;
            if let Some(ref mut cb) = SEG_CHECKS[idx] {
                cb.set_state(if next {
                    checkbox::State::Checked
                } else {
                    checkbox::State::Unchecked
                });
            }
            update_seg_footer(ui);
        }
    }

    extern "C" fn on_seg_delete_btn_click(_event: *mut c_void) {
        if selected_segment_count() > 0 {
            PENDING_DIALOG_ACTION.store(1, Ordering::Release);
        }
    }

    extern "C" fn on_seg_dialog_cancel(_event: *mut c_void) {
        PENDING_DIALOG_ACTION.store(2, Ordering::Release);
    }

    extern "C" fn on_seg_dialog_confirm(_event: *mut c_void) {
        PENDING_DIALOG_ACTION.store(3, Ordering::Release);
    }

    unsafe fn format_segment_card_text<'a>(
        item: &crate::storage::SegmentItem,
        title_buf: &'a mut [u8; 40],
        sub_buf: &'a mut [u8; 40],
    ) -> (&'a str, &'a str) {
        let mut tw = BufWriter::new(title_buf);
        if item.start_ms >= 1_577_836_800_000 {
            let secs = (item.start_ms / 1000).wrapping_add(8 * 3600);
            let day_secs = (secs % 86_400) as u32;
            let h = day_secs / 3600;
            let m = (day_secs % 3600) / 60;
            let s = day_secs % 60;
            let _ = write!(tw, "#{} {:02}:{:02}:{:02}", item.seg_ordinal, h, m, s);
        } else if item.start_ms > 0 {
            let total_s = (item.start_ms / 1000) as u32;
            let m = total_s / 60;
            let s = total_s % 60;
            let _ = write!(tw, "#{} +{:02}:{:02}", item.seg_ordinal, m, s);
        } else if item.archive_slot > 0 {
            let _ = write!(tw, "A{}-#{}", item.archive_slot, item.seg_ordinal);
        } else {
            let _ = write!(tw, "#{}", item.seg_ordinal);
        }
        let title = tw.finish_cstr();

        let mut sw = BufWriter::new(sub_buf);
        let dur_s = (item.duration_ms + 500) / 1000;
        let kb = (item.bytes + 512) / 1024;
        if dur_s >= 60 {
            let _ = write!(sw, "{}m{:02}s | {}KB", dur_s / 60, dur_s % 60, kb);
        } else {
            let _ = write!(sw, "{}s | {}KB", dur_s, kb);
        }
        let sub = sw.finish_cstr();
        (title, sub)
    }

    /// Creates a floating Band 11 Bottom red Delete button matching Home's Start/Stop style.
    unsafe fn create_bottom_trash_button(
        parent: Obj,
        bounds_w: i32,
        bounds_h: i32,
        cb: LvxEventCallback,
    ) -> Obj {
        let mut face_path_buf = [0u8; 96];
        let face_path_ready = build_asset_path(ROUND_BOTTOM_GLASS_RED_NAME, &mut face_path_buf);
        let red = Color::Error.resolve();

        let footer = lv::background(parent, bounds_w, FOOTER_HEIGHT, Color::Background.resolve(), 0);
        if footer.is_null() {
            return core::ptr::null_mut();
        }
        style_box(footer, bounds_w, FOOTER_HEIGHT, 0, 0, 0);
        lvx_object_align(footer, 1, 0, bounds_h - FOOTER_HEIGHT);
        lvx_object_clear_flag(footer, lv::CLICKABLE | lv::SCROLLABLE);

        let btn = lv::background(footer, FOOTER_BTN_W, FOOTER_BTN_H, 0, 0);
        if !btn.is_null() {
            let mut btn_face = core::ptr::null_mut();
            if face_path_ready {
                btn_face = lvx_image_create(btn);
                if !btn_face.is_null() {
                    lvx_image_set_src(btn_face, face_path_buf.as_ptr().cast());
                    lvx_object_align(btn_face, 1, 0, 0);
                    lvx_object_clear_flag(btn_face, lv::CLICKABLE | lv::SCROLLABLE);
                }
            }
            if btn_face.is_null() {
                style_box(btn, FOOTER_BTN_W, FOOTER_BTN_H, red, 255, 39);
            } else {
                style_box(btn, FOOTER_BTN_W, FOOTER_BTN_H, 0, 0, 0);
            }
            lvx_object_align(btn, 1, (bounds_w - FOOTER_BTN_W) / 2, 4);
            lvx_object_clear_flag(btn, lv::SCROLLABLE);
            lvx_object_add_flag(btn, lv::CLICKABLE);
            lv::bind(btn, cb, 0);

            // Crisp white trash-can icon centered on the red bottom pill.
            let cx = FOOTER_BTN_W / 2;
            let cy = FOOTER_BTN_H / 2 - 2;
            let handle = lv::background(btn, 10, 4, 0xFFFFFF, 2);
            if !handle.is_null() {
                style_box(handle, 10, 4, 0xFFFFFF, 255, 2);
                lvx_object_align(handle, 1, cx - 5, cy - 14);
                lvx_object_clear_flag(handle, lv::CLICKABLE | lv::SCROLLABLE);
            }
            let lid = lv::background(btn, 26, 4, 0xFFFFFF, 2);
            if !lid.is_null() {
                style_box(lid, 26, 4, 0xFFFFFF, 255, 2);
                lvx_object_align(lid, 1, cx - 13, cy - 10);
                lvx_object_clear_flag(lid, lv::CLICKABLE | lv::SCROLLABLE);
            }
            let body = lv::background(btn, 22, 19, 0xFFFFFF, 4);
            if !body.is_null() {
                style_box(body, 22, 19, 0xFFFFFF, 255, 4);
                lvx_object_align(body, 1, cx - 11, cy - 4);
                lvx_object_clear_flag(body, lv::CLICKABLE | lv::SCROLLABLE);
                for sx in [5, 14] {
                    let slot = lv::background(body, 3, 11, red, 1);
                    if !slot.is_null() {
                        style_box(slot, 3, 11, red, 255, 1);
                        lvx_object_align(slot, 1, sx, 4);
                        lvx_object_clear_flag(slot, lv::CLICKABLE | lv::SCROLLABLE);
                    }
                }
            }
        }
        footer
    }

    unsafe fn close_seg_delete_dialog() {
        let ui = &mut *core::ptr::addr_of_mut!(UI);
        if !ui.seg_dialog.is_null() {
            let dlg = ui.seg_dialog;
            ui.seg_dialog = core::ptr::null_mut();
            aeris_ui::device::anim::settle();
            lvx_set_hidden(dlg, 1);
            lvx_object_delete(dlg);
        }
    }

    unsafe fn open_seg_delete_dialog() {
        let ui = &mut *core::ptr::addr_of_mut!(UI);
        if ui.subpage_layer.is_null() || !ui.seg_dialog.is_null() {
            return;
        }
        let count = selected_segment_count();
        if count == 0 {
            return;
        }
        let viewport = aeris_ui::device::display_profile().viewport;
        let bounds = viewport.bounds();
        let Some(layers) = dialog::layers(ui.subpage_layer, bounds.w, bounds.h) else {
            return;
        };
        style_box(layers.surface, bounds.w, bounds.h, 0x000000, 250, (bounds.w / 2) as u32);
        lvx_object_align(layers.surface, 1, 0, 0);

        let content = layers.content;
        // Official AerisUI top Back round button matching dialog::confirmation.
        let _back = round_button::create(
            content,
            Rect::new(0, 4, bounds.w, 78),
            round_button::Icon::Back,
            round_button::Options {
                position: round_button::Position::Top,
                status: round_button::Status::Neutral,
                ..Default::default()
            },
            Some(on_seg_dialog_cancel),
            0,
        );

        let strings = crate::i18n::strings();
        let title_lbl = cards::text_font(
            content,
            strings.del_dialog_title,
            24,
            174,
            bounds.w - 48,
            30,
            Color::Error.resolve(),
            Font::Medium24,
            24,
        );
        if !title_lbl.is_null() {
            lvx_label_set_text_align_center(title_lbl);
        }

        let mut msg_buf = [0u8; 80];
        let mut mw = BufWriter::new(&mut msg_buf);
        let _ = write!(
            mw,
            "{}{}{}",
            strings.del_dialog_msg_prefix, count, strings.del_dialog_msg_suffix
        );
        let msg = mw.finish_cstr();
        let msg_lbl = cards::text_font(
            content,
            msg,
            22,
            218,
            bounds.w - 44,
            84,
            Color::PrimaryText.resolve(),
            Font::Small24,
            20,
        );
        if !msg_lbl.is_null() {
            lvx_label_set_long_mode(msg_lbl, 0);
            lvx_label_set_text_align_center(msg_lbl);
        }

        // Red Delete Bottom button matching Home's Start/Stop button style.
        let _del_footer = create_bottom_trash_button(
            content,
            bounds.w,
            bounds.h,
            on_seg_dialog_confirm,
        );

        lvx_set_hidden(layers.surface, 0);
        ui.seg_dialog = layers.surface;
    }

    unsafe fn confirm_seg_delete_and_refresh() {
        close_seg_delete_dialog();
        let ctx = CONTEXT.load(Ordering::Acquire);
        let mut to_delete = [crate::storage::SegmentItem::empty(); MAX_SEG_ITEMS];
        let mut n = 0usize;
        let count = SEG_COUNT.min(MAX_SEG_ITEMS);
        for i in 0..count {
            if SEG_SELECTED[i] {
                to_delete[n] = SEG_ITEMS[i];
                n += 1;
            }
        }
        if n > 0 {
            crate::delete_sealed_segments(ctx, &to_delete[..n]);
        }
        clear_segment_selection();
        let ui = &mut *core::ptr::addr_of_mut!(UI);
        if ui.active && ui.active_subpage == PAGE_SEGMENTS as u8 && !ui.subpage_layer.is_null() {
            let layer = ui.subpage_layer;
            ui.subpage_layer = core::ptr::null_mut();
            ui.active_subpage = 0;
            clear_subpage_handles(ui);
            lvx_set_hidden(layer, 1);
            ui.stale_subpage = layer;
            // Re-open refreshed Segments list right away.
            open_subpage(PAGE_SEGMENTS);
        }
    }

    #[inline(never)]
    unsafe fn create_segments_page(root: Obj) -> i32 {
        let strings = crate::i18n::strings();
        let Some((scroll, viewport, header, inset, card_width)) =
            create_subpage_shell(root, strings.jump_segments_title, on_scroll_segments)
        else {
            return -1;
        };
        let bounds = viewport.bounds();
        let ctx = CONTEXT.load(Ordering::Acquire);
        clear_segment_selection();
        let count = crate::list_sealed_segments(ctx, &mut *core::ptr::addr_of_mut!(SEG_ITEMS));
        SEG_COUNT = count;

        let mut y = 4;
        if count == 0 {
            let h = create_info_card_font(
                scroll,
                inset,
                y,
                card_width,
                viewport,
                strings.segments_empty,
                "",
                20,
            );
            y += h + 8;
        } else {
            let options = cards::CardOptions {
                show_subtitle: true,
                dimmed: false,
            };
            for i in 0..count {
                let mut tb = [0u8; 40];
                let mut sb = [0u8; 40];
                let (title, sub) = format_segment_card_text(&SEG_ITEMS[i], &mut tb, &mut sb);
                let cb_h = cards::toggle_height(card_width, title, sub, options);
                let cb = checkbox::Checkbox::create_with_options(
                    scroll,
                    Rect::new(inset, y, card_width, cb_h),
                    title,
                    sub,
                    checkbox::State::Unchecked,
                    options,
                );
                if let Some(c) = cb {
                    let cb_root = c.root();
                    lvx_object_add_flag(cb_root, lv::CLICKABLE);
                    lv::bind(cb_root, on_seg_checkbox_click, i);
                    SEG_CHECKS[i] = Some(c);
                    y += cb_h + 8;
                }
            }
        }
        create_bottom_spacer(scroll, inset, y, card_width, FOOTER_HEIGHT + 12);

        let seg_footer = create_bottom_trash_button(root, bounds.w, bounds.h, on_seg_delete_btn_click);
        if !seg_footer.is_null() {
            lvx_set_hidden(seg_footer, 1); // Hidden until at least 1 segment is selected.
        }

        let ui = &mut *core::ptr::addr_of_mut!(UI);
        ui.seg_scroll = scroll;
        ui.seg_header = header;
        ui.seg_footer = seg_footer;
        ui.seg_dialog = core::ptr::null_mut();
        0
    }

    #[inline(never)]
    unsafe fn create_subpage_shell(
        layer: Obj,
        title: &str,
        scroll_cb: LvxEventCallback,
    ) -> Option<(Obj, aeris_ui::geometry::Viewport, Option<CompactHeader>, i32, i32)> {
        let viewport = aeris_ui::device::display_profile().viewport;
        let bounds = viewport.bounds();
        let header = create_compact_header(layer, viewport, title);
        let scroll = page::scroll_in(
            layer,
            Rect::new(0, HEADER_HEIGHT, bounds.w, bounds.h - HEADER_HEIGHT),
        );
        if scroll.is_null() {
            return None;
        }
        style_box(scroll, bounds.w, bounds.h - HEADER_HEIGHT, 0, 0, 0);
        lvx_object_align(scroll, 1, 0, HEADER_HEIGHT);
        if let Some(ref h) = header {
            h.update_scroll(lvx_object_scroll_y(scroll));
        }
        lvx_event_add(scroll, scroll_cb, 11, core::ptr::null_mut());
        lvx_event_add(scroll, scroll_cb, 12, core::ptr::null_mut());
        let inset = 4i32;
        let card_width = bounds.w - 2 * inset;
        Some((scroll, viewport, header, inset, card_width))
    }

    unsafe fn create_bottom_spacer(scroll: Obj, inset: i32, y: i32, width: i32, height: i32) {
        let spacer = lv::background(scroll, width, height, 0, 0);
        if !spacer.is_null() {
            style_box(spacer, width, height, 0, 0, 0);
            lvx_object_align(spacer, 1, inset, y);
            lvx_object_clear_flag(spacer, lv::CLICKABLE | lv::SCROLLABLE);
        }
    }

    #[inline(never)]
    unsafe fn create_sync_page(root: Obj) -> i32 {
        let strings = crate::i18n::strings();
        let Some((scroll, _viewport, header, inset, card_width)) =
            create_subpage_shell(root, strings.jump_sync_title, on_scroll_sync)
        else {
            return -1;
        };
        let mut y = 4;
        let (export_h, export_switch) = create_switch_card(
            scroll,
            inset,
            y,
            card_width,
            strings.switch_export_title,
            strings.switch_export_sub,
            crate::is_export_enabled(),
            on_export_toggle_click,
        );
        y += export_h + 8;

        let (autofree_h, autofree_switch) = create_switch_card(
            scroll,
            inset,
            y,
            card_width,
            strings.switch_autofree_title,
            strings.switch_autofree_sub,
            crate::is_auto_free_enabled(),
            on_autofree_toggle_click,
        );
        y += autofree_h + 8;

        create_bottom_spacer(scroll, inset, y, card_width, 48);

        let ui = &mut *core::ptr::addr_of_mut!(UI);
        ui.sync_scroll = scroll;
        ui.sync_header = header;
        ui.export_switch = export_switch;
        ui.autofree_switch = autofree_switch;
        0
    }

    #[inline(never)]
    unsafe fn create_advanced_page(root: Obj) -> i32 {
        let strings = crate::i18n::strings();
        let Some((scroll, _viewport, header, inset, card_width)) =
            create_subpage_shell(root, strings.jump_advanced_title, on_scroll_adv)
        else {
            return -1;
        };
        let mut y = 4;
        let (sleep_h, sleep_switch) = create_switch_card(
            scroll,
            inset,
            y,
            card_width,
            strings.switch_sleep_title,
            strings.switch_sleep_sub,
            crate::is_sleep_pause_enabled(),
            on_sleep_toggle_click,
        );
        y += sleep_h + 8;

        let report = crate::fs_space::SpaceQuery::query_data_space(
            &crate::fs_space::Q66cn179SpaceQuery::new(),
        );
        let mut q_buf = [0u8; 64];
        let quality_sub = format_quality_sub(crate::recording_quality(), report, &mut q_buf);
        let (qual_h, quality_sub_label) = create_jump_card(
            scroll,
            inset,
            y,
            card_width,
            strings.quality_title,
            quality_sub,
            cards::JumpIndicator::UpDown,
            on_quality_click,
        );
        y += qual_h + 8;

        let reserve = crate::fs_space::effective_reserve_bytes(true, report);
        let mut ota_buf = [0u8; 48];
        let ota_sub = format_ota_reserve_sub(reserve, &mut ota_buf);
        let (ota_h, ota_switch) = create_switch_card(
            scroll,
            inset,
            y,
            card_width,
            strings.ota_reserve_title,
            ota_sub,
            crate::is_ota_reserve_enabled(),
            on_ota_reserve_toggle_click,
        );
        y += ota_h + 8;

        create_bottom_spacer(scroll, inset, y, card_width, 48);

        let ui = &mut *core::ptr::addr_of_mut!(UI);
        ui.adv_scroll = scroll;
        ui.adv_header = header;
        ui.sleep_switch = sleep_switch;
        ui.quality_sub_label = quality_sub_label;
        ui.ota_switch = ota_switch;
        0
    }

    #[inline(never)]
    unsafe fn create_about_page(root: Obj) -> i32 {
        let strings = crate::i18n::strings();
        let Some((scroll, viewport, header, inset, card_width)) =
            create_subpage_shell(root, strings.jump_about_title, on_scroll_about)
        else {
            return -1;
        };
        let mut y = 4;
        let h1 = create_info_card(
            scroll,
            inset,
            y,
            card_width,
            viewport,
            strings.about_version_title,
            APP_VERSION,
        );
        y += h1 + 8;

        let h2 = create_info_card(
            scroll,
            inset,
            y,
            card_width,
            viewport,
            strings.about_author_title,
            APP_AUTHOR,
        );
        y += h2 + 8;

        let h3 = create_info_card_font(
            scroll,
            inset,
            y,
            card_width,
            viewport,
            WORKS_WITH_CANOPUS,
            strings.about_canopus_sub,
            17,
        );
        y += h3 + 8;

        let h4 = create_info_card(
            scroll,
            inset,
            y,
            card_width,
            viewport,
            strings.about_build_title,
            BUILD_TIME,
        );
        y += h4 + 8;

        create_bottom_spacer(scroll, inset, y, card_width, 48);

        let ui = &mut *core::ptr::addr_of_mut!(UI);
        ui.about_scroll = scroll;
        ui.about_header = header;
        0
    }

    fn apply_app_theme() {
        aeris_ui::theme::apply_palette(
            aeris_ui::theme::ButtonTheme::Glass,
            [
                None,
                None,
                None,
                None,
                Some(aeris_ui::theme::Rgb::from_u32(Color::Accent.default_rgb())),
                None,
                None,
                None,
                None,
            ],
        );
    }

    extern "C" fn page_on_create(
        _page: *mut firmware_page_descriptor,
        root: *mut c_void,
        _start_data: *mut c_void,
    ) -> i32 {
        if root.is_null() {
            return -1;
        }
        apply_app_theme();
        let ctx = CONTEXT.load(Ordering::Acquire);
        if !ctx.is_null() {
            unsafe { aeris_ui::device::set_context(ctx.cast()) };
            crate::i18n::sync_system_language(ctx.cast());
        }
        unsafe { create_home_page(ctx, root) }
    }

    #[inline(never)]
    unsafe fn create_home_page(ctx: *const ContextV1, root: Obj) -> i32 {
        let strings = crate::i18n::strings();

        let snap = snapshot();
        let pending_wavs = crate::pending_wav_count(ctx);
        let mut b1 = [0u8; 48];
        let mut b2 = [0u8; 48];
        let mut b3 = [0u8; 48];
        let mut b4 = [0u8; 48];

        unsafe {
            let screen = page::screen(root);
            if screen.is_null() {
                return -1;
            }
            let viewport = aeris_ui::device::display_profile().viewport;
            let bounds = viewport.bounds();
            style_box(screen, bounds.w, bounds.h, Color::Background.resolve(), 255, 0);
            lvx_object_align(screen, 1, 0, 0);

            let header = create_compact_header(screen, viewport, strings.app_title);

            let scroll = page::scroll_in(
                screen,
                Rect::new(0, HEADER_HEIGHT, bounds.w, bounds.h - HEADER_HEIGHT),
            );
            if scroll.is_null() {
                return -1;
            }
            style_box(scroll, bounds.w, bounds.h - HEADER_HEIGHT, 0, 0, 0);
            lvx_object_align(scroll, 1, 0, HEADER_HEIGHT);

            if let Some(ref h) = header {
                h.update_scroll(lvx_object_scroll_y(scroll));
            }
            lvx_event_add(scroll, on_scroll, 11, core::ptr::null_mut());
            lvx_event_add(scroll, on_scroll, 12, core::ptr::null_mut());

            let inset = 4;
            let card_width = viewport.bounds().w - 2 * inset;
            let mut y = 4;

            // Status summary banner using standard AerisUI.Card container.
            let banner_color = banner_dot_color(&snap);
            let banner = aeris_card_in(scroll, Rect::new(inset, y, card_width, 96), viewport);
            let mut banner_dot = core::ptr::null_mut();
            let mut banner_title_label = core::ptr::null_mut();
            let mut recovery_label = core::ptr::null_mut();
            if !banner.is_null() {
                lvx_object_clear_flag(banner, lv::CLICKABLE);
                let (title_w, title_px, title_y) = match crate::i18n::current_language() {
                    crate::i18n::Language::En => (144, 20, 18),
                    _ => (120, 24, 17),
                };
                let dot_size = 12;
                let dot_gap = 6;
                let group_w = dot_size + dot_gap + title_w;
                let dot_x = (card_width - group_w) / 2;
                let title_x = dot_x + dot_size + dot_gap;
                let dot = lv::background(banner, dot_size, dot_size, banner_color, 6);
                if !dot.is_null() {
                    style_box(dot, dot_size, dot_size, banner_color, 255, 6);
                    lvx_object_align(dot, 1, dot_x, 27);
                    lvx_object_clear_flag(dot, lv::CLICKABLE | lv::SCROLLABLE);
                    banner_dot = dot;
                }
                banner_title_label = cards::text_font(
                    banner,
                    strings.banner_title,
                    title_x,
                    title_y,
                    card_width - title_x - 8,
                    28,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    title_px,
                );
                recovery_label = cards::text_font(
                    banner,
                    recovery_text(snap.startup_recovery),
                    12,
                    52,
                    card_width - 24,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    20,
                );
                if !recovery_label.is_null() {
                    lvx_label_set_text_align_center(recovery_label);
                }
            }
            y += 96 + 8;

            // Live metrics & status card using standard AerisUI.Card container.
            let card = aeris_card_in(scroll, Rect::new(inset, y, card_width, 122), viewport);
            let mut state_label = core::ptr::null_mut();
            let mut stats_label = core::ptr::null_mut();
            let mut space_label = core::ptr::null_mut();
            let mut hooks_label = core::ptr::null_mut();
            if !card.is_null() {
                lvx_object_clear_flag(card, lv::CLICKABLE);
                state_label = cards::text_font(
                    card,
                    format_state_line(&snap, &mut b1),
                    12,
                    13,
                    card_width - 24,
                    24,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    20,
                );
                if !state_label.is_null() {
                    lvx_label_set_long_mode(state_label, 1);
                    lvx_label_set_text_align_center(state_label);
                }
                stats_label = cards::text_font(
                    card,
                    format_stats_line(&snap, &mut b2),
                    12,
                    38,
                    card_width - 24,
                    24,
                    Color::PrimaryText.resolve(),
                    Font::Small24,
                    20,
                );
                if !stats_label.is_null() {
                    lvx_label_set_long_mode(stats_label, 1);
                    lvx_label_set_text_align_center(stats_label);
                }
                space_label = cards::text_font(
                    card,
                    format_space_line(&snap, &mut b3),
                    12,
                    62,
                    card_width - 24,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    20,
                );
                if !space_label.is_null() {
                    lvx_label_set_text_align_center(space_label);
                }
                hooks_label = cards::text_font(
                    card,
                    format_hooks_pending_line(&snap, pending_wavs, &mut b4),
                    12,
                    88,
                    card_width - 24,
                    22,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    16,
                );
                if !hooks_label.is_null() {
                    lvx_label_set_long_mode(hooks_label, 1);
                    lvx_label_set_text_align_center(hooks_label);
                }
            }
            y += 122 + 8;

            // Official AerisUI Band 11 Jump Cards to the 3 sub-pages.
            if !ASSETS_READY.load(Ordering::Acquire) {
                if ensure_all_assets() {
                    ASSETS_READY.store(true, Ordering::Release);
                }
            }

            let (sync_h, _) = create_jump_card(
                scroll,
                inset,
                y,
                card_width,
                strings.jump_sync_title,
                strings.jump_sync_sub,
                cards::JumpIndicator::Chevron,
                on_open_sync,
            );
            y += sync_h + 8;

            let (seg_h, _) = create_jump_card(
                scroll,
                inset,
                y,
                card_width,
                strings.jump_segments_title,
                strings.jump_segments_sub,
                cards::JumpIndicator::Chevron,
                on_open_segments,
            );
            y += seg_h + 8;

            let (adv_h, _) = create_jump_card(
                scroll,
                inset,
                y,
                card_width,
                strings.jump_advanced_title,
                strings.jump_advanced_sub,
                cards::JumpIndicator::Chevron,
                on_open_advanced,
            );
            y += adv_h + 8;

            let (about_h, _) = create_jump_card(
                scroll,
                inset,
                y,
                card_width,
                strings.jump_about_title,
                strings.jump_about_sub,
                cards::JumpIndicator::Chevron,
                on_open_about,
            );
            y += about_h + 8;

            // Bottom scroll breathing room so the last Jump Card scrolls cleanly above the floating footer button.
            create_bottom_spacer(scroll, inset, y, card_width, FOOTER_HEIGHT + 12);

            // Floating Band 11 Bottom Glass button (AerisUI HeaderStyle::Bottom: 150x78).
            let (initial_face_kind, initial_face_asset) = primary_btn_asset(snap.recording);
            let mut face_path_buf = [0u8; 96];
            let face_path_ready = build_asset_path(initial_face_asset, &mut face_path_buf);

            let footer = lv::background(screen, bounds.w, FOOTER_HEIGHT, Color::Background.resolve(), 0);
            let mut action_btn = core::ptr::null_mut();
            let mut action_face = core::ptr::null_mut();
            let mut rec_outer = core::ptr::null_mut();
            let mut rec_cut = core::ptr::null_mut();
            let mut stop_sq = core::ptr::null_mut();
            if !footer.is_null() {
                style_box(footer, bounds.w, FOOTER_HEIGHT, 0, 0, 0);
                lvx_object_align(footer, 1, 0, bounds.h - FOOTER_HEIGHT);
                lvx_object_clear_flag(footer, lv::CLICKABLE | lv::SCROLLABLE);

                let initial_btn_color = primary_btn_color(snap.recording);
                action_btn = lv::background(footer, FOOTER_BTN_W, FOOTER_BTN_H, 0, 0);
                if !action_btn.is_null() {
                    if face_path_ready {
                        action_face = lvx_image_create(action_btn);
                        if !action_face.is_null() {
                            lvx_image_set_src(action_face, face_path_buf.as_ptr().cast());
                            lvx_object_align(action_face, 1, 0, 0);
                            lvx_object_clear_flag(action_face, lv::CLICKABLE | lv::SCROLLABLE);
                        }
                    }
                    if action_face.is_null() {
                        style_box(action_btn, FOOTER_BTN_W, FOOTER_BTN_H, initial_btn_color, 255, 39);
                    } else {
                        style_box(action_btn, FOOTER_BTN_W, FOOTER_BTN_H, 0, 0, 0);
                    }
                    lvx_object_align(action_btn, 1, (bounds.w - FOOTER_BTN_W) / 2, 4);
                    lvx_object_clear_flag(action_btn, lv::SCROLLABLE);
                    lvx_object_add_flag(action_btn, lv::CLICKABLE);
                    lv::bind(action_btn, on_toggle_click, 0);

                    // Record icon: outer white ring (34x34) + inner color cutout (26x26) + center white dot (14x14).
                    rec_outer = lv::background(action_btn, 34, 34, 0xFFFFFF, 17);
                    if !rec_outer.is_null() {
                        style_box(rec_outer, 34, 34, 0xFFFFFF, 255, 17);
                        lvx_object_align(rec_outer, 1, (FOOTER_BTN_W - 34) / 2, (FOOTER_BTN_H - 34) / 2 - 2);
                        lvx_object_clear_flag(rec_outer, lv::CLICKABLE | lv::SCROLLABLE);

                        rec_cut = lv::background(rec_outer, 26, 26, initial_btn_color, 13);
                        if !rec_cut.is_null() {
                            style_box(rec_cut, 26, 26, initial_btn_color, 255, 13);
                            lvx_object_align(rec_cut, 1, 4, 4);
                            lvx_object_clear_flag(rec_cut, lv::CLICKABLE | lv::SCROLLABLE);

                            let rec_dot = lv::background(rec_cut, 14, 14, 0xFFFFFF, 7);
                            if !rec_dot.is_null() {
                                style_box(rec_dot, 14, 14, 0xFFFFFF, 255, 7);
                                lvx_object_align(rec_dot, 1, 6, 6);
                                lvx_object_clear_flag(rec_dot, lv::CLICKABLE | lv::SCROLLABLE);
                            }
                        }
                    }

                    // Stop icon: crisp 24x24 rounded white square.
                    stop_sq = lv::background(action_btn, 24, 24, 0xFFFFFF, 6);
                    if !stop_sq.is_null() {
                        style_box(stop_sq, 24, 24, 0xFFFFFF, 255, 6);
                        lvx_object_align(stop_sq, 1, (FOOTER_BTN_W - 24) / 2, (FOOTER_BTN_H - 24) / 2 - 2);
                        lvx_object_clear_flag(stop_sq, lv::CLICKABLE | lv::SCROLLABLE);
                    }
                }
            }

            let ui = &mut *core::ptr::addr_of_mut!(UI);
            ui.active = true;
            ui.interactive = true;
            ui.screen = screen;
            ui.footer = footer;
            ui.subpage_layer = core::ptr::null_mut();
            ui.stale_subpage = core::ptr::null_mut();
            ui.active_subpage = 0;
            clear_subpage_handles(ui);
            ui.scroll = scroll;
            ui.header = header;
            ui.pending_wavs = pending_wavs;
            ui.pending_ticks = 0;
            ui.banner_dot = banner_dot;
            ui.banner_title_label = banner_title_label;
            ui.recovery_label = recovery_label;
            ui.recovery_code = snap.startup_recovery;
            ui.state_label = state_label;
            ui.stats_label = stats_label;
            ui.space_label = space_label;
            ui.hooks_label = hooks_label;
            ui.action_btn = action_btn;
            ui.action_face = action_face;
            ui.action_face_kind = if action_face.is_null() { 255 } else { initial_face_kind };
            ui.rec_outer = rec_outer;
            ui.rec_cut = rec_cut;
            ui.stop_sq = stop_sq;
            update_footer_button(ui, snap.recording);
            ui.timer = lvx_timer_create(refresh_timer, REFRESH_PERIOD_MS, core::ptr::null_mut());
        }
        0
    }

    extern "C" fn page_on_resume(_page: *mut firmware_page_descriptor) -> i32 {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.active {
            return -1;
        }
        let ctx = CONTEXT.load(Ordering::Acquire);
        if !ctx.is_null() && crate::i18n::sync_system_language(ctx.cast()) {
            let s = crate::i18n::strings();
            update_label(ui.banner_title_label, s.banner_title);
            update_label(ui.recovery_label, recovery_text(ui.recovery_code));
        }
        ui.interactive = true;
        refresh_ui();
        0
    }

    extern "C" fn page_on_pause(_page: *mut firmware_page_descriptor) -> i32 {
        PENDING_NAV_PAGE.store(0, Ordering::Release);
        PENDING_DIALOG_ACTION.store(0, Ordering::Release);
        unsafe { aeris_ui::device::anim::stop() };
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        ui.interactive = false;
        0
    }

    extern "C" fn page_on_destroy(_page: *mut firmware_page_descriptor) -> i32 {
        PENDING_NAV_PAGE.store(0, Ordering::Release);
        PENDING_DIALOG_ACTION.store(0, Ordering::Release);
        unsafe { aeris_ui::device::anim::stop() };
        clear_segment_selection();
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.timer.is_null() {
            unsafe { lvx_timer_delete(ui.timer) };
            ui.timer = core::ptr::null_mut();
        }
        ui.active = false;
        ui.interactive = false;
        ui.screen = core::ptr::null_mut();
        ui.footer = core::ptr::null_mut();
        ui.subpage_layer = core::ptr::null_mut();
        ui.stale_subpage = core::ptr::null_mut();
        ui.active_subpage = 0;
        clear_subpage_handles(ui);
        ui.scroll = core::ptr::null_mut();
        ui.header = None;
        ui.pending_wavs = 0;
        ui.pending_ticks = 0;
        ui.banner_dot = core::ptr::null_mut();
        ui.banner_title_label = core::ptr::null_mut();
        ui.recovery_label = core::ptr::null_mut();
        ui.state_label = core::ptr::null_mut();
        ui.stats_label = core::ptr::null_mut();
        ui.space_label = core::ptr::null_mut();
        ui.hooks_label = core::ptr::null_mut();
        ui.action_btn = core::ptr::null_mut();
        ui.action_face = core::ptr::null_mut();
        ui.action_face_kind = 255;
        ui.rec_outer = core::ptr::null_mut();
        ui.rec_cut = core::ptr::null_mut();
        ui.stop_sq = core::ptr::null_mut();
        0
    }
}

#[cfg(feature = "device")]
pub use device_ui::{install_stage, set_context};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_state_derivation_and_formatting() {
        assert_eq!(derive_recording_state(false, 0, 0), RecordingUiState::Idle);
        assert_eq!(derive_recording_state(true, 0, 0), RecordingUiState::Recording);
        assert_eq!(derive_recording_state(false, 1, 0), RecordingUiState::InterruptedRecovery);
        assert_eq!(derive_recording_state(false, 3, 0), RecordingUiState::Error);
        assert_eq!(derive_recording_state(false, 0, 1), RecordingUiState::Starting);
        assert_eq!(derive_recording_state(true, 0, 3), RecordingUiState::Saving);
        assert_eq!(derive_recording_state(false, 0, 4), RecordingUiState::Error);

        let snap = UiSnapshot {
            recording: RecordingUiState::Recording,
            sleep_pause: SleepPauseState::PausedForSleep,
            export: ExportUiState::AwaitingConsent,
            duration_secs: 125,
            segment_count: 2,
            free_kb: Some(127_590),
            low_space: false,
            time_missing: false,
            startup_recovery: 0,
        };
        let mut b1 = [0u8; 48];
        let mut b2 = [0u8; 48];
        let mut b3 = [0u8; 48];
        let mut b4 = [0u8; 48];
        assert_eq!(format_state_line(&snap, &mut b1), "State: Recording");
        assert_eq!(format_stats_line(&snap, &mut b2), "02:05  |  2 seg");
        assert_eq!(format_space_line(&snap, &mut b3), "Free: 124.5 MB");
        assert_eq!(format_hooks_line(&snap, &mut b4), "SleepPause | Consent?");
    }

    #[test]
    fn all_day_duration_formatting_hh_mm_ss_and_boundaries() {
        let mut snap = UiSnapshot {
            recording: RecordingUiState::Recording,
            sleep_pause: SleepPauseState::Awake,
            export: ExportUiState::Idle,
            duration_secs: 0,
            segment_count: 0,
            free_kb: None,
            low_space: false,
            time_missing: false,
            startup_recovery: 0,
        };
        let mut buf = [0u8; 48];
        assert_eq!(format_stats_line(&snap, &mut buf), "00:00  |  0 seg");

        snap.duration_secs = 3599;
        snap.segment_count = 439;
        assert_eq!(format_stats_line(&snap, &mut buf), "59:59  |  439 seg");

        snap.duration_secs = 3600;
        snap.segment_count = 440;
        assert_eq!(format_stats_line(&snap, &mut buf), "01:00:00 | 440 seg");

        snap.duration_secs = 3661;
        snap.segment_count = 447;
        assert_eq!(format_stats_line(&snap, &mut buf), "01:01:01 | 447 seg");

        snap.duration_secs = 8 * 3600;
        snap.segment_count = 3517;
        assert_eq!(format_stats_line(&snap, &mut buf), "08:00:00 | 3517 seg");

        snap.duration_secs = 24 * 3600;
        snap.segment_count = 10549;
        assert_eq!(format_stats_line(&snap, &mut buf), "24:00:00 | 10549 seg");

        // Extreme boundary: does not overflow or panic
        snap.duration_secs = 100 * 3600;
        snap.segment_count = 43952;
        assert_eq!(format_stats_line(&snap, &mut buf), "100:00:00 | 43952 seg");
    }

    #[test]
    fn toggle_and_primary_button_labels_match_spec() {
        assert_eq!(primary_button_label(RecordingUiState::Idle), "Record");
        assert_eq!(primary_button_label(RecordingUiState::InterruptedRecovery), "Record");
        assert_eq!(primary_button_label(RecordingUiState::Error), "Record");
        assert_eq!(primary_button_label(RecordingUiState::Starting), "Stop");
        assert_eq!(primary_button_label(RecordingUiState::Recording), "Stop");
        assert_eq!(primary_button_label(RecordingUiState::Saving), "Saving...");

        assert!(!is_primary_button_active(RecordingUiState::Idle));
        assert!(!is_primary_button_active(RecordingUiState::Saving));
        assert!(!is_primary_button_active(RecordingUiState::Error));
        assert!(is_primary_button_active(RecordingUiState::Starting));
        assert!(is_primary_button_active(RecordingUiState::Recording));

        assert_eq!(export_toggle_label(false), "Export: OFF");
        assert_eq!(export_toggle_label(true), "Export: ON");
        assert_eq!(sleep_pause_toggle_label(false), "Sleep[Exp]: OFF");
        assert_eq!(sleep_pause_toggle_label(true), "Sleep[Exp]: ON");
        assert_eq!(auto_free_toggle_label(false), "AutoFree: OFF");
        assert_eq!(auto_free_toggle_label(true), "AutoFree: ON");

        let snap = UiSnapshot {
            recording: RecordingUiState::Idle,
            sleep_pause: SleepPauseState::Awake,
            export: ExportUiState::AwaitingConsent,
            duration_secs: 0,
            segment_count: 0,
            free_kb: None,
            low_space: false,
            time_missing: false,
            startup_recovery: 0,
        };
        let mut buf = [0u8; 48];
        assert_eq!(format_hooks_pending_line(&snap, 0, &mut buf), "Awake | Consent?");
        assert_eq!(format_hooks_pending_line(&snap, 7, &mut buf), "Awake | Consent? (7w)");
    }

    #[test]
    fn snapshot_reports_recording_and_sleep_pause_when_paused_for_sleep() {
        let _guard = crate::GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::canopus_mod_prepare(core::ptr::null());

        // Initially idle
        let idle = snapshot();
        assert_eq!(idle.recording, RecordingUiState::Idle);
        assert_eq!(idle.sleep_pause, SleepPauseState::Awake);
        assert_eq!(primary_button_label(idle.recording), "Record");

        // Simulate sleep-paused active session (pipeline not running, PAUSED_FOR_SLEEP = true)
        crate::set_paused_for_sleep_for_test(true);
        set_sleep_paused(true);
        assert!(crate::has_active_recording());

        let paused = snapshot();
        assert_eq!(paused.recording, RecordingUiState::Recording);
        assert_eq!(paused.sleep_pause, SleepPauseState::PausedForSleep);
        assert_eq!(primary_button_label(paused.recording), "Stop");

        // Stopping clears sleep pause and returns to Idle
        crate::stop_recording().unwrap();
        let after = snapshot();
        assert_eq!(after.recording, RecordingUiState::Idle);
        assert_eq!(after.sleep_pause, SleepPauseState::Awake);
    }

    #[test]
    fn i18n_formats_en_zh_hans_and_zh_hant() {
        let _guard = crate::GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let snap = UiSnapshot {
            recording: RecordingUiState::Recording,
            sleep_pause: SleepPauseState::PausedForSleep,
            export: ExportUiState::AwaitingConsent,
            duration_secs: 65,
            segment_count: 3,
            free_kb: Some(127_590),
            low_space: false,
            time_missing: false,
            startup_recovery: 0,
        };
        let mut b1 = [0u8; 48];
        let mut b2 = [0u8; 48];
        let mut b3 = [0u8; 48];
        let mut b4 = [0u8; 48];

        crate::i18n::set_language(crate::i18n::Language::ZhHans);
        assert_eq!(crate::i18n::strings().banner_title, "全天候录音");
        assert_eq!(format_state_line(&snap, &mut b1), "状态: 录音中");
        assert_eq!(format_stats_line(&snap, &mut b2), "01:05  |  3 段");
        assert_eq!(format_space_line(&snap, &mut b3), "可用: 124.5 MB");
        assert_eq!(format_hooks_pending_line(&snap, 2, &mut b4), "睡眠暂停 | 待授权 (2待传)");
        assert_eq!(primary_button_label(RecordingUiState::Idle), "开始录音");
        assert_eq!(export_toggle_label(false), "导出: 关");

        crate::i18n::set_language(crate::i18n::Language::ZhHant);
        assert_eq!(crate::i18n::strings().banner_title, "全天候錄音");
        assert_eq!(format_state_line(&snap, &mut b1), "狀態: 錄音中");
        assert_eq!(format_stats_line(&snap, &mut b2), "01:05  |  3 段");
        assert_eq!(format_space_line(&snap, &mut b3), "可用: 124.5 MB");
        assert_eq!(format_hooks_pending_line(&snap, 2, &mut b4), "睡眠暫停 | 待授權 (2待傳)");
        assert_eq!(primary_button_label(RecordingUiState::Idle), "開始錄音");
        assert_eq!(export_toggle_label(false), "匯出: 關");

        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(crate::i18n::strings().banner_title, "All-Day Record");
        assert_eq!(quality_label(crate::config::RecordingQuality::High16k), "High 16kHz");
        assert_eq!(quality_label(crate::config::RecordingQuality::Standard8k), "Standard 8kHz");
        let mut ota_buf = [0u8; 48];
        assert_eq!(format_ota_reserve_sub(crate::fs_space::DEFAULT_RESERVE_BYTES, &mut ota_buf), "Keep 8.0 MB");
        assert_eq!(APP_VERSION, "0.1.0");
        assert_eq!(APP_AUTHOR, "Yulimfish");
        assert_eq!(WORKS_WITH_CANOPUS, "Works with Canopus");
        assert!(!BUILD_TIME.is_empty());

        let report = crate::fs_space::SpaceReport {
            block_size: 131_072,
            total_bytes: 128 * 1024 * 1024,
            free_bytes: 80 * 1024 * 1024,
            avail_bytes: 80 * 1024 * 1024,
        };
        let mut q_buf = [0u8; 64];
        assert_eq!(
            format_quality_sub(crate::config::RecordingQuality::High16k, None, &mut q_buf),
            "High 16kHz\nEst. --"
        );
        let high_en = format_quality_sub(
            crate::config::RecordingQuality::High16k,
            Some(report),
            &mut q_buf,
        );
        assert!(high_en.starts_with("High 16kHz\nEst. "));
        let std_en = format_quality_sub(
            crate::config::RecordingQuality::Standard8k,
            Some(report),
            &mut q_buf,
        );
        assert!(std_en.starts_with("Standard 8kHz\nEst. "));

        crate::i18n::set_language(crate::i18n::Language::ZhHans);
        assert_eq!(
            remaining_record_secs(crate::config::RecordingQuality::High16k, 32_000 * 120),
            120
        );
        assert_eq!(
            remaining_record_secs(crate::config::RecordingQuality::Standard8k, 32_000 * 120),
            240
        );
        assert_eq!(
            remaining_record_secs(crate::config::RecordingQuality::High16k, 100_000),
            0
        );
        assert!(
            remaining_record_secs(crate::config::RecordingQuality::Long8k, 60 * 1024 * 1024)
                >= 8 * 3600
        );
        assert_eq!(
            derive_recording_state(false, 0, 5),
            RecordingUiState::SpaceFull
        );
        assert_eq!(RecordingUiState::SpaceFull.as_str(), "存储已满");
        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(RecordingUiState::SpaceFull.as_str(), "Storage full");
    }
}
