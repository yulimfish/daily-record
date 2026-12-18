//! AstroBox API level 4 plugin for Daily Record sync and WAV export.
use crate::astrobox::psys_host_v4::canopusconnect::Payload;
use crate::exports::astrobox::psys_plugin_v4::{canopusconnect, event, event::EventType, lifecycle};

pub mod adapter;
pub mod adpcm2;
mod control;
pub mod i18n;
mod manifest;
pub mod persist;
mod receiver;
mod storage;
pub mod sync;
mod transfer;
pub mod ui;
mod view;
mod wire;

wit_bindgen::generate!({ path: "../astrobox-wit", world: "psys-world-v4-canopusconnect", generate_all });

struct DailyRecord;

impl event::Guest for DailyRecord {
    async fn on_event(event_type: EventType, event_payload: String) -> String {
        match event_type {
            EventType::DeviceAction => {
                sync::refresh_devices().await;
                ui::rerender();
            }
            EventType::Timer => {
                if sync::on_timer_event(&event_payload).await {
                    ui::rerender();
                }
            }
            EventType::InterconnectMessage
            | EventType::PluginMessage
            | EventType::ProviderAction
            | EventType::DeeplinkAction
            | EventType::TransportPacket => {}
        }
        String::new()
    }

    async fn on_ui_event(event_id: String, _event: event::UiEvent, event_payload: String) -> String {
        ui::on_event(&event_id, &event_payload).await;
        String::new()
    }

    async fn on_ui_render(element_id: String) {
        i18n::refresh_language().await;
        ui::render_main_ui(&element_id);
    }

    async fn on_card_render(_card_id: String) {}
}

impl canopusconnect::Guest for DailyRecord {
    async fn on_message(address: String, module: String, payload: Payload) {
        adapter::receive(&address, &module, payload.clone());
        sync::on_message(&address, &module, payload).await;
        ui::rerender();
    }
}

impl lifecycle::Guest for DailyRecord {
    async fn on_load() {
        i18n::refresh_language().await;
        sync::refresh_devices().await;
    }
}

export!(DailyRecord);
