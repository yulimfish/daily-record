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

// UI-visible transition phase: 0 = none, 1 = Starting, 3 = Saving, 4 = Error.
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
    let duration_secs = (frames / u64::from(crate::mic::SAMPLE_RATE_HZ)) as u32;
    let segment_count = st.segment_count;

    let space = crate::fs_space::SpaceQuery::query_data_space(&crate::fs_space::Q66cn179SpaceQuery::new());
    let (free_kb, low_space) = match space {
        Some(rep) => (
            Some(rep.avail_bytes / 1024),
            rep.is_low_space(crate::fs_space::DEFAULT_RESERVE_BYTES, 0),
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
        cards,
        lv::{self, Font, Obj},
        page,
        router::firmware_back,
    };
    use aeris_ui::geometry::Rect;
    use aeris_ui::header::ShrinkingTitleLayout;
    use aeris_ui::theme::Color;
    use canopus_abi::{AppEntryV1, ContextV1};
    use canopus_runtime::launcher;
    use canopus_target_private::{
        activity_finish, firmware_page_descriptor, lvx_event_add, lvx_label_set_long_mode,
        lvx_label_set_text, lvx_label_set_text_align_center, lvx_object_add_flag,
        lvx_object_align, lvx_object_clear_flag, lvx_object_remove_style_all,
        lvx_object_scroll_y, lvx_object_set_size, lvx_timer_create, lvx_timer_delete,
        LvxEventCallback,
    };
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    const DISPLAY_NAME_EN: &[u8] = b"Daily Record\0";
    const DISPLAY_NAME_ZH_HANS: &[u8] = "全天候记\0".as_bytes();
    const DISPLAY_NAME_ZH_HANT: &[u8] = "全天候記\0".as_bytes();
    const PAGE_NAME: &[u8] = b"daily_record_main\0";
    const REFRESH_PERIOD_MS: u32 = 250;

    static CONTEXT: AtomicPtr<ContextV1> = AtomicPtr::new(core::ptr::null_mut());
    static APP_ID: AtomicU32 = AtomicU32::new(0);
    static APP_PUBLISHED: AtomicBool = AtomicBool::new(false);

    static mut PAGE_DESCRIPTOR: core::mem::MaybeUninit<firmware_page_descriptor> =
        core::mem::MaybeUninit::uninit();

    const HEADER_HEIGHT: i32 = 82;
    const SWITCH_OFF_COLOR: u32 = 0x3A3A3C;
    const DISABLED_BTN_COLOR: u32 = 0x2C2C2E;

    fn clock_bytes_with_fallback() -> [u8; 6] {
        let bytes = page::clock_bytes();
        if bytes != *b"--:--\0" {
            return bytes;
        }
        let mut ts = canopus_target_private::stock_timespec_t {
            tv_sec: -1,
            tv_nsec: 0,
        };
        if unsafe { canopus_target_private::canopus_fw_clock_gettime(0, &mut ts) } != 0
            || ts.tv_sec < 0
        {
            return bytes;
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

    struct SwitchWidget {
        track: Obj,
        thumb: Obj,
    }

    impl SwitchWidget {
        fn set_selected(&self, selected: bool) {
            if self.track.is_null() || self.thumb.is_null() {
                return;
            }
            let color = if selected {
                Color::Switch.resolve()
            } else {
                SWITCH_OFF_COLOR
            };
            lv::style(self.track, 28, color);
            unsafe { lvx_object_align(self.thumb, 1, if selected { 36 } else { 4 }, 4) };
        }
    }

    struct UiHandles {
        active: bool,
        interactive: bool,
        timer: *mut c_void,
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
        action_label: Obj,
        export_switch: Option<SwitchWidget>,
        sleep_switch: Option<SwitchWidget>,
        autofree_switch: Option<SwitchWidget>,
    }

    static mut UI: UiHandles = UiHandles {
        active: false,
        interactive: false,
        timer: core::ptr::null_mut(),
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
        action_label: core::ptr::null_mut(),
        export_switch: None,
        sleep_switch: None,
        autofree_switch: None,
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

        if !ui.action_btn.is_null() {
            lv::style(ui.action_btn, 28, primary_btn_color(snap.recording));
        }
        update_label(ui.action_label, primary_button_label(snap.recording));

        if let Some(ref sw) = ui.export_switch {
            sw.set_selected(crate::is_export_enabled());
        }
        if let Some(ref sw) = ui.sleep_switch {
            sw.set_selected(crate::is_sleep_pause_enabled());
        }
        if let Some(ref sw) = ui.autofree_switch {
            sw.set_selected(crate::is_auto_free_enabled());
        }
    }

    fn refresh_ui() {
        refresh_ui_inner(true);
    }

    extern "C" fn refresh_timer(_timer: *mut c_void) {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if ui.active && ui.interactive {
            ui.pending_ticks = ui.pending_ticks.wrapping_add(1);
            let rescan = ui.pending_ticks >= 4;
            refresh_ui_inner(rescan);
        }
    }

    extern "C" fn on_back_click(_event: *mut c_void) {
        let app_id = APP_ID.load(Ordering::Acquire);
        if app_id != 0 {
            let key = (app_id << 16) as usize as *mut firmware_page_descriptor;
            unsafe { activity_finish(key) };
        }
    }

    extern "C" fn page_on_back(
        _page: *mut firmware_page_descriptor,
        payload: *const u8,
    ) -> i32 {
        if unsafe { firmware_back::completed(payload) } {
            on_back_click(core::ptr::null_mut());
        }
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

    unsafe fn create_switch_card(
        parent: Obj,
        x: i32,
        y: i32,
        width: i32,
        viewport: aeris_ui::geometry::Viewport,
        title: &str,
        subtitle: &str,
        enabled: bool,
        cb: LvxEventCallback,
    ) -> (i32, Option<SwitchWidget>) {
        let height = 104;
        let card = unsafe { aeris_card_in(parent, Rect::new(x, y, width, height), viewport) };
        let widget = if !card.is_null() {
            unsafe { lvx_object_add_flag(card, lv::CLICKABLE) };
            lv::bind(card, cb, 0);
            let track_color = if enabled {
                Color::Switch.resolve()
            } else {
                SWITCH_OFF_COLOR
            };
            let track = unsafe { lv::background(card, 64, 32, track_color, 16) };
            let mut thumb = core::ptr::null_mut();
            if !track.is_null() {
                unsafe {
                    style_box(track, 64, 32, track_color, 255, 16);
                    lvx_object_align(track, 1, (width - 64) / 2, 10);
                    lvx_object_clear_flag(track, lv::CLICKABLE | lv::SCROLLABLE);
                }
                thumb = unsafe { lv::background(track, 24, 24, 0xFFFFFF, 12) };
                if !thumb.is_null() {
                    unsafe {
                        style_box(thumb, 24, 24, 0xFFFFFF, 255, 12);
                        lvx_object_align(thumb, 1, if enabled { 36 } else { 4 }, 4);
                        lvx_object_clear_flag(thumb, lv::CLICKABLE | lv::SCROLLABLE);
                    }
                }
            }
            let title_lbl = unsafe {
                cards::text_font(
                    card,
                    title,
                    12,
                    48,
                    width - 24,
                    24,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    20,
                )
            };
            if !title_lbl.is_null() {
                unsafe { lvx_label_set_text_align_center(title_lbl) };
            }
            let sub_lbl = unsafe {
                cards::text_font(
                    card,
                    subtitle,
                    12,
                    76,
                    width - 24,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    16,
                )
            };
            if !sub_lbl.is_null() {
                unsafe { lvx_label_set_text_align_center(sub_lbl) };
            }
            Some(SwitchWidget { track, thumb })
        } else {
            None
        };
        (height, widget)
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

    extern "C" fn page_on_create(
        _page: *mut firmware_page_descriptor,
        root: *mut c_void,
        _start_data: *mut c_void,
    ) -> i32 {
        if root.is_null() {
            return -1;
        }
        let ctx = CONTEXT.load(Ordering::Acquire);
        if !ctx.is_null() {
            unsafe { aeris_ui::device::set_context(ctx.cast()) };
            crate::i18n::sync_system_language(ctx.cast());
        }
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
                let title_w = match crate::i18n::current_language() {
                    crate::i18n::Language::En => 98,
                    _ => 72,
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
                    17,
                    card_width - title_x - 8,
                    28,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    24,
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

            // Primary recording capsule button (AerisUI pill geometry).
            let btn_h = 65;
            let initial_btn_color = primary_btn_color(snap.recording);
            let action_btn = lv::background(scroll, card_width, btn_h, initial_btn_color, 32);
            let mut action_label = core::ptr::null_mut();
            if !action_btn.is_null() {
                style_box(action_btn, card_width, btn_h, initial_btn_color, 255, 32);
                lvx_object_align(action_btn, 1, inset, y);
                lvx_object_clear_flag(action_btn, lv::SCROLLABLE);
                lvx_object_add_flag(action_btn, lv::CLICKABLE);
                lv::bind(action_btn, on_toggle_click, 0);
                action_label = cards::text_font(
                    action_btn,
                    primary_button_label(snap.recording),
                    12,
                    17,
                    card_width - 24,
                    28,
                    0xFFFFFF,
                    Font::Medium24,
                    24,
                );
                if !action_label.is_null() {
                    lvx_label_set_text_align_center(action_label);
                }
            }
            y += btn_h + 8;

            // Standard AerisUI Switch cards.
            let (export_h, export_switch) = create_switch_card(
                scroll,
                inset,
                y,
                card_width,
                viewport,
                strings.switch_export_title,
                strings.switch_export_sub,
                crate::is_export_enabled(),
                on_export_toggle_click,
            );
            y += export_h + 8;

            let (sleep_h, sleep_switch) = create_switch_card(
                scroll,
                inset,
                y,
                card_width,
                viewport,
                strings.switch_sleep_title,
                strings.switch_sleep_sub,
                crate::is_sleep_pause_enabled(),
                on_sleep_toggle_click,
            );
            y += sleep_h + 8;

            let (autofree_h, autofree_switch) = create_switch_card(
                scroll,
                inset,
                y,
                card_width,
                viewport,
                strings.switch_autofree_title,
                strings.switch_autofree_sub,
                crate::is_auto_free_enabled(),
                on_autofree_toggle_click,
            );
            y += autofree_h + 8;

            // Bottom scroll breathing room for rounded Band 11 display.
            let spacer = lv::background(scroll, card_width, 24, 0, 0);
            if !spacer.is_null() {
                style_box(spacer, card_width, 24, 0, 0, 0);
                lvx_object_align(spacer, 1, inset, y);
                lvx_object_clear_flag(spacer, lv::CLICKABLE | lv::SCROLLABLE);
            }

            let ui = &mut *core::ptr::addr_of_mut!(UI);
            ui.active = true;
            ui.interactive = true;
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
            ui.action_label = action_label;
            ui.export_switch = export_switch;
            ui.sleep_switch = sleep_switch;
            ui.autofree_switch = autofree_switch;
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
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        ui.interactive = false;
        0
    }

    extern "C" fn page_on_destroy(_page: *mut firmware_page_descriptor) -> i32 {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.timer.is_null() {
            unsafe { lvx_timer_delete(ui.timer) };
            ui.timer = core::ptr::null_mut();
        }
        ui.active = false;
        ui.interactive = false;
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
        ui.action_label = core::ptr::null_mut();
        ui.export_switch = None;
        ui.sleep_switch = None;
        ui.autofree_switch = None;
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
        assert_eq!(format_state_line(&snap, &mut b1), "状态: 录音中");
        assert_eq!(format_stats_line(&snap, &mut b2), "01:05  |  3 段");
        assert_eq!(format_space_line(&snap, &mut b3), "可用: 124.5 MB");
        assert_eq!(format_hooks_pending_line(&snap, 2, &mut b4), "睡眠暂停 | 待授权 (2待传)");
        assert_eq!(primary_button_label(RecordingUiState::Idle), "开始录音");
        assert_eq!(export_toggle_label(false), "导出: 关");

        crate::i18n::set_language(crate::i18n::Language::ZhHant);
        assert_eq!(format_state_line(&snap, &mut b1), "狀態: 錄音中");
        assert_eq!(format_stats_line(&snap, &mut b2), "01:05  |  3 段");
        assert_eq!(format_space_line(&snap, &mut b3), "可用: 124.5 MB");
        assert_eq!(format_hooks_pending_line(&snap, 2, &mut b4), "睡眠暫停 | 待授權 (2待傳)");
        assert_eq!(primary_button_label(RecordingUiState::Idle), "開始錄音");
        assert_eq!(export_toggle_label(false), "匯出: 關");

        crate::i18n::set_language(crate::i18n::Language::En);
    }
}
