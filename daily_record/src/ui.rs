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
}

impl RecordingUiState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Starting => "Starting",
            Self::Recording => "Recording",
            Self::Saving => "Saving",
            Self::Error => "Error",
            Self::InterruptedRecovery => "Recovered",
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Awake => "Awake",
            Self::PausedForSleep => "SleepPause",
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::AwaitingConsent => "Consent?",
            Self::Transferring => "Sending",
            Self::Verified => "Verified",
            Self::Denied => "Denied",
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
    pub startup_recovery: u32,
}

// UI-visible transition phase: 0 = none, 1 = Starting, 3 = Saving, 4 = Error.
static UI_PHASE: AtomicU8 = AtomicU8::new(0);
static SLEEP_PAUSED: AtomicU8 = AtomicU8::new(0);
static EXPORT_STATE: AtomicU8 = AtomicU8::new(0);
#[cfg(feature = "device")]
static SESSION_SEQ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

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

#[cfg(feature = "device")]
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
        _ if startup_recovery != 0 => RecordingUiState::InterruptedRecovery,
        _ => RecordingUiState::Idle,
    }
}

/// Collects a thread-safe snapshot of recording, storage, sleep, and export status.
pub fn snapshot() -> UiSnapshot {
    let st = crate::pipeline_status();
    let rec_code = crate::startup_recovery_code();
    let phase = UI_PHASE.load(Ordering::Acquire);
    let recording = derive_recording_state(st.running, rec_code, phase);

    let frames = if st.persisted_frames > 0 {
        st.persisted_frames
    } else {
        st.written_frames
    };
    let duration_secs = (frames / u64::from(crate::mic::SAMPLE_RATE_HZ)) as u32;
    let segment_count = if frames > 0 {
        ((frames + 131_049) / 131_050) as u32
    } else if st.running {
        1
    } else {
        0
    };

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
        let n = bytes.len().min(avail);
        self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
        self.pos += n;
        Ok(())
    }
}

pub fn format_state_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let _ = write!(w, "State: {}", snap.recording.as_str());
    w.finish_cstr()
}

pub fn format_stats_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mins = snap.duration_secs / 60;
    let secs = snap.duration_secs % 60;
    let mut w = BufWriter::new(buf);
    let _ = write!(w, "{:02}:{:02}  |  {} seg", mins, secs, snap.segment_count);
    w.finish_cstr()
}

pub fn format_space_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    match snap.free_kb {
        Some(kb) => {
            let mb_tenths = (kb * 10) / 1024;
            let whole = mb_tenths / 10;
            let frac = mb_tenths % 10;
            if snap.low_space {
                let _ = write!(w, "Low: {}.{} MB", whole, frac);
            } else {
                let _ = write!(w, "Free: {}.{} MB", whole, frac);
            }
        }
        None => {
            let _ = write!(w, "Free: --");
        }
    }
    w.finish_cstr()
}

pub fn format_hooks_line<'a>(snap: &UiSnapshot, buf: &'a mut [u8; 48]) -> &'a str {
    let mut w = BufWriter::new(buf);
    let _ = write!(w, "{} | {}", snap.sleep_pause.as_str(), snap.export.as_str());
    w.finish_cstr()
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
    use aeris_ui::theme::Color;
    use canopus_abi::{AppEntryV1, ContextV1};
    use canopus_runtime::launcher;
    use canopus_target_private::{
        activity_finish, firmware_page_descriptor, lvx_label_set_text,
        lvx_label_set_text_align_center, lvx_object_add_flag, lvx_object_align,
        lvx_object_clear_flag, lvx_object_remove_style_all, lvx_object_set_size,
        lvx_timer_create, lvx_timer_delete,
    };
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    const DISPLAY_NAME: &[u8] = b"Daily Record\0";
    const PAGE_NAME: &[u8] = b"daily_record_main\0";
    const REFRESH_PERIOD_MS: u32 = 250;

    static CONTEXT: AtomicPtr<ContextV1> = AtomicPtr::new(core::ptr::null_mut());
    static APP_ID: AtomicU32 = AtomicU32::new(0);
    static APP_PUBLISHED: AtomicBool = AtomicBool::new(false);

    static mut PAGE_DESCRIPTOR: core::mem::MaybeUninit<firmware_page_descriptor> =
        core::mem::MaybeUninit::uninit();

    struct UiHandles {
        active: bool,
        interactive: bool,
        timer: *mut c_void,
        state_label: Obj,
        stats_label: Obj,
        space_label: Obj,
        hooks_label: Obj,
        action_btn: Obj,
        action_label: Obj,
    }

    static mut UI: UiHandles = UiHandles {
        active: false,
        interactive: false,
        timer: core::ptr::null_mut(),
        state_label: core::ptr::null_mut(),
        stats_label: core::ptr::null_mut(),
        space_label: core::ptr::null_mut(),
        hooks_label: core::ptr::null_mut(),
        action_btn: core::ptr::null_mut(),
        action_label: core::ptr::null_mut(),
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
                let pages: [*mut c_void; 1] = [descriptor.cast()];
                let entry = AppEntryV1 {
                    struct_size: core::mem::size_of::<AppEntryV1>() as u32,
                    label: DISPLAY_NAME.as_ptr().cast(),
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
        let mut cbuf = [0u8; 64];
        let n = text.len().min(cbuf.len() - 1);
        cbuf[..n].copy_from_slice(&text.as_bytes()[..n]);
        cbuf[n] = 0;
        unsafe { lvx_label_set_text(label, cbuf.as_ptr()) };
    }

    fn refresh_ui() {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.active {
            return;
        }
        let snap = snapshot();
        let mut b1 = [0u8; 48];
        let mut b2 = [0u8; 48];
        let mut b3 = [0u8; 48];
        let mut b4 = [0u8; 48];

        update_label(ui.state_label, format_state_line(&snap, &mut b1));
        update_label(ui.stats_label, format_stats_line(&snap, &mut b2));
        update_label(ui.space_label, format_space_line(&snap, &mut b3));
        update_label(ui.hooks_label, format_hooks_line(&snap, &mut b4));

        let btn_text = match snap.recording {
            RecordingUiState::Recording | RecordingUiState::Starting => "Stop\0",
            RecordingUiState::Saving => "Saving...\0",
            _ => "Record\0",
        };
        if !ui.action_label.is_null() {
            unsafe { lvx_label_set_text(ui.action_label, btn_text.as_ptr()) };
        }
    }

    extern "C" fn refresh_timer(_timer: *mut c_void) {
        let ui = unsafe { &*core::ptr::addr_of!(UI) };
        if ui.active && ui.interactive {
            refresh_ui();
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
        let ctx = CONTEXT.load(Ordering::Acquire);
        let st = crate::pipeline_status();
        if st.running {
            set_ui_phase(3);
            refresh_ui();
            match crate::stop_recording() {
                Ok(()) => set_ui_phase(0),
                Err(_) => set_ui_phase(4),
            }
        } else {
            set_ui_phase(1);
            refresh_ui();
            let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut session_id = [0u8; 16];
            session_id[..4].copy_from_slice(&seq.to_le_bytes());
            session_id[4..8].copy_from_slice(b"DREC");
            match crate::start_recording(ctx, session_id) {
                Ok(()) => set_ui_phase(0),
                Err(_) => set_ui_phase(4),
            }
        }
        refresh_ui();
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
        }

        let snap = snapshot();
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

            // Top title bar (212 x 68)
            let top_bar = lv::background(screen, bounds.w, 68, Color::Background.resolve(), 0);
            if !top_bar.is_null() {
                style_box(top_bar, bounds.w, 68, Color::Background.resolve(), 255, 0);
                lvx_object_align(top_bar, 1, 0, 0);
                lvx_object_clear_flag(top_bar, lv::CLICKABLE | lv::SCROLLABLE);
                let _title = cards::text_font(
                    top_bar,
                    "Daily Record",
                    16,
                    22,
                    bounds.w - 32,
                    32,
                    Color::PrimaryText.resolve(),
                    Font::Medium28,
                    26,
                );
            }

            let scroll = page::scroll_in(screen, Rect::new(0, 68, bounds.w, bounds.h - 68));
            if scroll.is_null() {
                return -1;
            }
            style_box(scroll, bounds.w, bounds.h - 68, 0, 0, 0);
            lvx_object_align(scroll, 1, 0, 68);

            // Status summary banner at top of scroll container (204 x 96 on 212 px Q66).
            let banner_color = match snap.recording {
                RecordingUiState::Error => Color::Error.resolve(),
                RecordingUiState::InterruptedRecovery => Color::Warning.resolve(),
                RecordingUiState::Recording => Color::Accent.resolve(),
                _ => Color::Success.resolve(),
            };
            let banner = lv::background(scroll, 204, 96, 0x1C1C1E, 26);
            if !banner.is_null() {
                style_box(banner, 204, 96, 0x1C1C1E, 255, 26);
                lvx_object_align(banner, 1, 4, 4);
                lvx_object_clear_flag(banner, lv::CLICKABLE | lv::SCROLLABLE);
                let dot = lv::background(banner, 14, 14, banner_color, 7);
                if !dot.is_null() {
                    style_box(dot, 14, 14, banner_color, 255, 7);
                    lvx_object_align(dot, 1, 14, 18);
                    lvx_object_clear_flag(dot, lv::CLICKABLE | lv::SCROLLABLE);
                }
                let _banner_title = cards::text_font(
                    banner,
                    "Recorder",
                    36,
                    12,
                    154,
                    28,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    24,
                );
                let _banner_sub = cards::text_font(
                    banner,
                    if snap.startup_recovery != 0 {
                        "Recovered tail"
                    } else {
                        "Q66CN 16kHz"
                    },
                    14,
                    50,
                    176,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    20,
                );
            }

            // Live metrics & status card (204 x 124, single-column).
            let card = lv::background(scroll, 204, 124, 0x1C1C1E, 26);
            let mut state_label = core::ptr::null_mut();
            let mut stats_label = core::ptr::null_mut();
            let mut space_label = core::ptr::null_mut();
            let mut hooks_label = core::ptr::null_mut();
            if !card.is_null() {
                style_box(card, 204, 124, 0x1C1C1E, 255, 26);
                lvx_object_align(card, 1, 4, 108);
                lvx_object_clear_flag(card, lv::CLICKABLE | lv::SCROLLABLE);
                state_label = cards::text_font(
                    card,
                    format_state_line(&snap, &mut b1),
                    14,
                    10,
                    176,
                    26,
                    Color::PrimaryText.resolve(),
                    Font::Medium24,
                    22,
                );
                stats_label = cards::text_font(
                    card,
                    format_stats_line(&snap, &mut b2),
                    14,
                    38,
                    176,
                    26,
                    Color::PrimaryText.resolve(),
                    Font::Small24,
                    22,
                );
                space_label = cards::text_font(
                    card,
                    format_space_line(&snap, &mut b3),
                    14,
                    66,
                    176,
                    24,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    20,
                );
                hooks_label = cards::text_font(
                    card,
                    format_hooks_line(&snap, &mut b4),
                    14,
                    92,
                    176,
                    22,
                    Color::SecondaryText.resolve_or(0xAAAAAA),
                    Font::Small24,
                    18,
                );
            }

            let initial_btn_text = if snap.recording == RecordingUiState::Recording {
                "Stop"
            } else {
                "Record"
            };
            let action_btn = lv::background(scroll, 204, 72, Color::Accent.resolve(), 36);
            let mut action_label = core::ptr::null_mut();
            if !action_btn.is_null() {
                style_box(action_btn, 204, 72, Color::Accent.resolve(), 255, 36);
                lvx_object_align(action_btn, 1, 4, 242);
                lvx_object_add_flag(action_btn, lv::CLICKABLE);
                lv::bind(action_btn, on_toggle_click, 0);
                action_label = cards::text_font(
                    action_btn,
                    initial_btn_text,
                    12,
                    20,
                    180,
                    32,
                    0xFFFFFF,
                    Font::Medium24,
                    24,
                );
                if !action_label.is_null() {
                    lvx_label_set_text_align_center(action_label);
                }
            }
            let ui = &mut *core::ptr::addr_of_mut!(UI);
            ui.active = true;
            ui.interactive = true;
            ui.state_label = state_label;
            ui.stats_label = stats_label;
            ui.space_label = space_label;
            ui.hooks_label = hooks_label;
            ui.action_btn = action_btn;
            ui.action_label = action_label;
            ui.timer = lvx_timer_create(refresh_timer, REFRESH_PERIOD_MS, core::ptr::null_mut());
        }
        0
    }

    extern "C" fn page_on_resume(_page: *mut firmware_page_descriptor) -> i32 {
        let ui = unsafe { &mut *core::ptr::addr_of_mut!(UI) };
        if !ui.active {
            return -1;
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
        ui.state_label = core::ptr::null_mut();
        ui.stats_label = core::ptr::null_mut();
        ui.space_label = core::ptr::null_mut();
        ui.hooks_label = core::ptr::null_mut();
        ui.action_btn = core::ptr::null_mut();
        ui.action_label = core::ptr::null_mut();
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
}
