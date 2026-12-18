use serde::Deserialize;

use crate::astrobox::psys_host_v4::ui;
use crate::persist;
use crate::sync;
use crate::view::{Kind, On, View};

const EV_REFRESH: &str = "action:devices.refresh";
const EV_DEVICE: &str = "input:device";
const EV_SYNC: &str = "action:sync.start";
const EV_AUTO_SYNC: &str = "action:sync.auto_toggle";
const EV_EXPORT_ALL: &str = "action:export.all";
const EV_EXPORT_SEG_PREFIX: &str = "action:export.seg.";

#[derive(Default, Deserialize)]
struct UiPayload {
    #[serde(default)]
    value: Option<String>,
}

pub fn render_main_ui(root: &str) {
    sync::with_state(|s| s.root = Some(root.to_string()));
    rerender();
}

pub fn rerender() {
    let root = sync::with_state(|s| s.root.clone());
    if let Some(root) = root {
        let view = build_page();
        ui::render(&root, view.into_element());
    }
}

pub async fn on_event(event_id: &str, payload: &str) {
    let parsed = serde_json::from_str::<UiPayload>(payload).unwrap_or_default();
    match event_id {
        EV_REFRESH => {
            sync::refresh_devices().await;
            rerender();
        }
        EV_DEVICE => {
            if let Some(addr) = parsed.value {
                sync::select_device(addr);
                rerender();
            }
        }
        EV_SYNC => {
            sync::start_sync().await;
            rerender();
        }
        EV_AUTO_SYNC => {
            sync::toggle_auto_sync();
            rerender();
        }
        EV_EXPORT_ALL => {
            sync::export_stitched_wav().await;
            rerender();
        }
        _ => {
            if let Some(hex) = event_id.strip_prefix(EV_EXPORT_SEG_PREFIX) {
                if let Some(id) = persist::decode_hex_16(hex) {
                    sync::export_single_wav(id).await;
                    rerender();
                }
            }
        }
    }
}

fn hex_16(id: &[u8; 16]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn format_segment_line(seq: u64, start_ms: u64, duration_ms: u64, bytes: u64) -> String {
    let ts = persist::format_epoch_ms(start_ms);
    format!("#{seq}  {ts}  {:.1}s  {bytes} B", duration_ms as f64 / 1000.0)
}

fn build_page() -> View {
    let tr = crate::i18n::strings();
    let downloaded = sync::downloaded_segments();
    let (
        devices,
        selected_addr,
        watch_entries,
        status,
        last_error,
        syncing,
        auto_sync,
        current_seq,
        done_bytes,
        total_bytes,
    ) = sync::with_state(|s| {
        (
            s.devices.clone(),
            s.selected_addr.clone(),
            s.watch_entries.clone(),
            s.status.clone(),
            s.last_error.clone(),
            s.syncing,
            s.auto_sync,
            s.current_seq,
            s.current_bytes_done,
            s.current_bytes_total,
        )
    });

    let mut device_select = View::new(Kind::Select, None)
        .prop("value", selected_addr.clone())
        .on(On::Change, EV_DEVICE);
    if devices.is_empty() {
        device_select = device_select
            .child(View::new(Kind::Option, Some(tr.no_connected_watch)).prop("value", ""));
    } else {
        for d in &devices {
            device_select = device_select.child(
                View::new(Kind::Option, Some(&format!("{} ({})", d.name, d.addr)))
                    .prop("value", d.addr.clone()),
            );
        }
    }

    let sync_btn = if syncing {
        View::button(tr.syncing, EV_SYNC).disabled()
    } else if selected_addr.is_empty() {
        View::button(tr.sync_from_watch, EV_SYNC).disabled()
    } else {
        View::button(tr.sync_from_watch, EV_SYNC)
    };

    let auto_sync_btn = View::button(
        if auto_sync { tr.auto_sync_on } else { tr.auto_sync_off },
        EV_AUTO_SYNC,
    );

    let export_all_btn = if downloaded.is_empty() {
        View::button(tr.export_stitched_wav, EV_EXPORT_ALL).disabled()
    } else {
        View::button(
            format!("{} ({} {})", tr.export_stitched_wav, downloaded.len(), tr.segs_unit),
            EV_EXPORT_ALL,
        )
    };

    let display_status = if status == "Ready" {
        tr.status_ready.to_string()
    } else {
        status
    };

    let mut root = View::col()
        .padding(16)
        .gap(12)
        .width_full()
        .child(
            View::row()
                .align_center()
                .gap(8)
                .child(View::p(tr.app_title).font_size(20))
                .child(View::badge(display_status)),
        )
        .child(
            View::card().padding(12).child(
                View::col()
                    .gap(8)
                    .child(View::p(tr.connected_watch).font_size(14))
                    .child(
                        View::row()
                            .gap(8)
                            .align_center()
                            .child(device_select)
                            .child(View::button(tr.refresh, EV_REFRESH)),
                    )
                    .child(
                        View::row()
                            .gap(8)
                            .child(sync_btn)
                            .child(auto_sync_btn)
                            .child(export_all_btn),
                    ),
            ),
        );

    if let Some(err) = last_error {
        root = root.child(
            View::p(format!("{}{err}", tr.error_prefix))
                .color("#ef4444")
                .font_size(13),
        );
    }

    if syncing && total_bytes > 0 {
        let pct = ((u64::from(done_bytes) * 100) / u64::from(total_bytes.max(1))).min(100);
        let label = current_seq.map_or_else(
            || format!("{done_bytes} / {total_bytes} B"),
            |seq| format!("{}{seq}: {done_bytes} / {total_bytes} B ({pct}%)", tr.segment_prefix),
        );
        root = root.child(
            View::col()
                .gap(4)
                .child(View::p(label).font_size(13))
                .child(View::new(Kind::Progress, None).prop("value", pct.to_string())),
        );
    }

    root = root.child(View::separator());

    let unsynced_watch: Vec<_> = watch_entries
        .iter()
        .filter(|e| !sync::has_downloaded(&e.id))
        .collect();

    if unsynced_watch.is_empty() && downloaded.is_empty() {
        root = root.child(View::p(tr.no_recordings).font_size(13));
    } else {
        if !unsynced_watch.is_empty() {
            root = root.child(
                View::p(format!("{} ({})", tr.on_watch, unsynced_watch.len())).font_size(15),
            );
            for e in &unsynced_watch {
                root = root.child(
                    View::row()
                        .align_center()
                        .gap(8)
                        .padding_y(4)
                        .child(View::span(format_segment_line(
                            e.seq,
                            e.start_ms,
                            e.duration_ms,
                            e.bytes,
                        )))
                        .child(View::badge(tr.on_watch)),
                );
            }
        }
        if !downloaded.is_empty() {
            root = root.child(
                View::p(format!("{} ({})", tr.downloaded_segments, downloaded.len())).font_size(15),
            );
            for s in &downloaded {
                root = root.child(
                    View::row()
                        .align_center()
                        .gap(8)
                        .padding_y(4)
                        .child(View::span(format_segment_line(
                            s.seq,
                            s.start_ms,
                            s.duration_ms,
                            s.wav_len as u64,
                        )))
                        .child(View::badge(tr.downloaded_badge))
                        .child(View::button(
                            tr.export_wav,
                            format!("{EV_EXPORT_SEG_PREFIX}{}", hex_16(&s.id)),
                        )),
                );
            }
        }
    }

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_segment_line_displays_utc_and_relative_timestamps() {
        let dec_2026 = (20_803u64 * 86_400 + 20 * 3_600 + 15 * 60 + 30) * 1_000;
        assert_eq!(
            format_segment_line(1, dec_2026, 8_190, 262_144),
            "#1  2026-12-16 20:15:30  8.2s  262144 B"
        );
        assert_eq!(
            format_segment_line(2, 8_190, 8_190, 262_144),
            "#2  +00:08  8.2s  262144 B"
        );
    }
}
